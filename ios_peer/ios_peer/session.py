"""One client connection, speaking the side of RustDesk's protocol that a controlled device speaks."""

import asyncio
import contextlib
import hashlib
import hmac
import logging
import secrets
import time
from collections import deque
from collections.abc import AsyncIterator, Awaitable, Callable
from typing import NamedTuple, Protocol

from backports import zstd
from google.protobuf.message import DecodeError

from . import framing, keys
from .geometry import to_native, upright_size
from .gestures import TYPE_MOVE, Contact, Gestures
from .message_pb2 import (
    AudioFrame,
    Clipboard,
    ClipboardFormat,
    KeyboardMode,
    LoginRequest,
    Message,
    OptionMessage,
)

logger = logging.getLogger(__name__)

# The client version this speaks for; it decides which features the client offers.
PROTOCOL_VERSION = "1.5.5"
# Not "Android": for that the client drops the keyboard mode that sends physical keys.
PLATFORM = "iOS"
LOGIN_TIMEOUT_S = 60
MAX_LOGIN_ATTEMPTS = 5
MAX_CLIPBOARD = 16 * 1024 * 1024


class VideoFrame(NamedTuple):
    data: bytes
    key: bool


class Device(Protocol):
    name: str

    def native_size(self) -> tuple[int, int]: ...
    def rotation(self) -> int: ...
    def video(self) -> AsyncIterator[VideoFrame]: ...
    def audio(self) -> AsyncIterator[bytes]:
        """Interleaved 16 bit 48 kHz stereo, 10 ms at a time."""
        ...

    def copied_text(self) -> AsyncIterator[str]: ...
    def request_key_frame(self) -> None: ...
    async def touch(self, contacts: list[Contact]) -> None: ...
    async def press_keys(self, usages: list[int]) -> None:
        """All keyboard usages that are down now."""
        ...

    async def button(self, name: str) -> None: ...
    async def set_clipboard(self, text: str) -> None: ...


class LoginFailed(Exception):
    pass


def password_proof(password: str, salt: str, challenge: str) -> bytes:
    salted = hashlib.sha256((password + salt).encode()).digest()
    return hashlib.sha256(salted + challenge.encode()).digest()


class Session:
    def __init__(
        self, device: Device, password: str, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        self._device = device
        self._password = password
        self._reader = reader
        self._writer = writer
        self._input: deque[tuple[bool, Callable[[], Awaitable[None]]]] = deque()
        self._input_ready = asyncio.Event()
        self._keys_down: dict[int, None] = {}
        self._gestures = Gestures(self._touch, device.button, self._picture_size)
        self._announced: tuple[int, int, int] | None = None
        self._audio_enabled = True
        self._clipboard_enabled = True
        self._delay_ms = 0

    async def run(self) -> None:
        request = await asyncio.wait_for(self._login(), LOGIN_TIMEOUT_S)
        self._apply_options(request.option)
        tasks = [
            asyncio.create_task(t)
            for t in (
                self._receive(),
                self._send_video(),
                self._send_audio(),
                self._send_clipboard(),
                self._probe_delay(),
                self._handle_input(),
            )
        ]
        try:
            done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                task.result()
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            with contextlib.suppress(Exception):
                await self._gestures.release_all()
                await self._device.press_keys([])

    # ----- login

    async def _login(self) -> LoginRequest:
        salt, challenge = secrets.token_hex(8), secrets.token_hex(8)
        hello = Message()
        hello.hash.salt = salt
        hello.hash.challenge = challenge
        await self._send(hello)
        expected = password_proof(self._password, salt, challenge)
        for _ in range(MAX_LOGIN_ATTEMPTS):
            request = await self._next_login_request()
            if not hmac.compare_digest(request.password, expected):
                await self._login_error("Wrong Password")
                continue
            if request.WhichOneof("union") is not None:
                await self._login_error("Only screen control is available for this device")
                raise LoginFailed("unsupported connection type")
            if not request.option.supported_decoding.ability_h265:
                await self._login_error("This device needs H.265 decoding. Enable hardware codec in the settings.")
                raise LoginFailed("client cannot decode H.265")
            await self._send_peer_info()
            return request
        raise LoginFailed("too many wrong passwords")

    async def _next_login_request(self) -> LoginRequest:
        while True:
            message = Message.FromString(await framing.read(self._reader, framing.MAX_LOGIN_PACKET))
            if message.WhichOneof("union") == "login_request":
                return message.login_request

    async def _login_error(self, text: str) -> None:
        response = Message()
        response.login_response.error = text
        await self._send(response)

    async def _send_peer_info(self) -> None:
        response = Message()
        info = response.login_response.peer_info
        info.username = info.hostname = self._device.name
        info.platform = PLATFORM
        info.version = PROTOCOL_VERSION
        info.encoding.h265 = True
        info.features.SetInParent()
        width, height = self._picture_size()
        display = info.displays.add(width=width, height=height, name=self._device.name, online=True, scale=1.0)
        display.original_resolution.width, display.original_resolution.height = width, height
        display.rotation = self._device.rotation() % 360
        self._announced = (width, height, display.rotation)
        await self._send(response)

    # ----- device to client

    async def _send(self, message: Message) -> None:
        self._writer.write(framing.encode(message.SerializeToString()))
        await self._writer.drain()

    async def _send_video(self) -> None:
        async for frame in self._device.video():
            await self._announce_display()
            message = Message()
            message.video_frame.h265s.frames.add(data=frame.data, key=frame.key, pts=int(time.monotonic() * 1000))
            await self._send(message)

    async def _announce_display(self) -> None:
        width, height = self._picture_size()
        current = (width, height, self._device.rotation() % 360)
        if current == self._announced:
            return
        self._announced = current
        message = Message()
        display = message.misc.switch_display
        display.width, display.height, display.rotation = current
        display.original_resolution.width, display.original_resolution.height = width, height
        await self._send(message)

    async def _send_audio(self) -> None:
        import av

        encoder = av.CodecContext.create("libopus", "w")
        encoder.sample_rate, encoder.layout, encoder.format = 48000, "stereo", "s16"
        encoder.options = {"application": "lowdelay", "frame_duration": "10"}
        encoder.open()
        announced = False
        async for pcm in self._device.audio():
            if not self._audio_enabled or not any(pcm):
                continue
            if not announced:
                announced = True
                message = Message()
                message.misc.audio_format.sample_rate = 48000
                message.misc.audio_format.channels = 2
                await self._send(message)
            frame = av.AudioFrame(format="s16", layout="stereo", samples=len(pcm) // 4)
            frame.sample_rate = 48000
            frame.planes[0].update(pcm)
            for packet in encoder.encode(frame):
                await self._send(Message(audio_frame=AudioFrame(data=bytes(packet))))

    async def _send_clipboard(self) -> None:
        async for text in self._device.copied_text():
            if self._clipboard_enabled:
                message = Message()
                message.multi_clipboards.clipboards.add(content=text.encode(), format=ClipboardFormat.Text)
                await self._send(message)

    async def _probe_delay(self) -> None:
        while True:
            message = Message()
            message.test_delay.time = time.monotonic_ns() // 1_000_000
            message.test_delay.last_delay = self._delay_ms
            await self._send(message)
            await asyncio.sleep(1)

    # ----- client to device

    async def _receive(self) -> None:
        while True:
            try:
                packet = await framing.read(self._reader)
            except (asyncio.IncompleteReadError, ConnectionError):
                return
            try:
                message = Message.FromString(packet)
            except DecodeError:
                logger.warning("dropped an undecodable packet of %d bytes", len(packet))
                continue
            match message.WhichOneof("union"):
                case "mouse_event":
                    event = message.mouse_event
                    self._queue_input(
                        lambda e=event: self._gestures.mouse(e.mask, e.x, e.y),
                        replaceable=event.mask & 7 == TYPE_MOVE,
                    )
                case "key_event":
                    self._queue_input(lambda e=message.key_event: self._key(e))
                case "clipboard":
                    self._receive_clipboard([message.clipboard])
                case "multi_clipboards":
                    self._receive_clipboard(message.multi_clipboards.clipboards)
                case "test_delay" if not message.test_delay.from_client:
                    self._delay_ms = max(0, time.monotonic_ns() // 1_000_000 - message.test_delay.time)
                case "misc":
                    match message.misc.WhichOneof("union"):
                        case "option":
                            self._apply_options(message.misc.option)
                        case "refresh_video" | "refresh_video_display":
                            self._device.request_key_frame()
                        case "close_reason":
                            return

    def _apply_options(self, option: OptionMessage) -> None:
        if option.disable_audio != OptionMessage.NotSet:
            self._audio_enabled = option.disable_audio != OptionMessage.Yes
        if option.disable_clipboard != OptionMessage.NotSet:
            self._clipboard_enabled = option.disable_clipboard != OptionMessage.Yes

    def _receive_clipboard(self, clipboards) -> None:
        text = next((c for c in clipboards if c.format == ClipboardFormat.Text), None)
        if text is None or not self._clipboard_enabled:
            return
        content = clipboard_bytes(text)
        if content is not None:
            value = content.decode("utf-8", "replace")
            self._queue_input(lambda: self._device.set_clipboard(value))

    def _queue_input(self, action: Callable[[], Awaitable[None]], replaceable: bool = False) -> None:
        # A move that still waits is outdated by the next one.
        if replaceable and self._input and self._input[-1][0]:
            self._input.pop()
        self._input.append((replaceable, action))
        self._input_ready.set()

    async def _handle_input(self) -> None:
        while True:
            await self._input_ready.wait()
            self._input_ready.clear()
            while self._input:
                _, action = self._input.popleft()
                try:
                    await action()
                except Exception:
                    # One lost input event must not end the session, e.g. while the stream restarts.
                    logger.warning("input event failed", exc_info=True)

    def _picture_size(self) -> tuple[int, int]:
        return upright_size(*self._device.native_size(), self._device.rotation())

    async def _touch(self, contacts: list[Contact]) -> None:
        rotation = self._device.rotation()
        native = []
        for contact in contacts:
            x, y = to_native(contact.x, contact.y, rotation)
            native.append(contact._replace(x=x, y=y))
        await self._device.touch(native)

    async def _key(self, event) -> None:
        kind = event.WhichOneof("union")
        if kind in ("seq", "unicode"):
            if kind == "seq" or event.down or event.press:
                await self._type(event.seq if kind == "seq" else chr(event.unicode))
            return
        if kind == "control_key":
            usage = keys.CONTROL_KEY_TO_HID.get(event.control_key)
        elif kind == "chr" and event.mode == KeyboardMode.Map:
            usage = keys.X11_TO_HID.get(event.chr)
        elif kind == "chr":
            if event.down or event.press:
                await self._type(chr(event.chr), [keys.CONTROL_KEY_TO_HID.get(m) for m in event.modifiers])
            return
        else:
            return
        if usage is None:
            return
        if event.down or event.press:
            self._keys_down[usage] = None
            await self._device.press_keys(list(self._keys_down))
        if not event.down or event.press:
            self._keys_down.pop(usage, None)
            await self._device.press_keys(list(self._keys_down))

    async def _type(self, text: str, modifiers: list[int | None] = ()) -> None:
        held = [m for m in modifiers if m is not None]
        if all(c in keys.CHAR_TO_HID for c in text):
            for c in text:
                usage, shift = keys.CHAR_TO_HID[c]
                await self._stroke([*held, *([keys.SHIFT] if shift else []), usage])
            return
        # No key produces these on every layout, so paste them.
        await self._device.set_clipboard(text)
        await self._stroke([keys.GUI, keys.KEY_V])

    async def _stroke(self, usages: list[int]) -> None:
        await self._device.press_keys(usages)
        await self._device.press_keys(list(self._keys_down))


def clipboard_bytes(clipboard: Clipboard) -> bytes | None:
    """The content, or ``None`` if it is broken or unreasonably large."""
    content = clipboard.content
    if clipboard.compress:
        try:
            content = zstd.ZstdDecompressor().decompress(content, MAX_CLIPBOARD + 1)
        except zstd.ZstdError:
            return None
    return content if len(content) <= MAX_CLIPBOARD else None
