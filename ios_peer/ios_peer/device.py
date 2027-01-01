"""The iPad itself, through pymobiledevice3's screen stream server.

That server already receives the video, recovers from packet loss, restarts stalled streams, keeps
the device awake and shuts everything down. Its HTTP side is replaced with RustDesk sessions.
"""

import asyncio
import contextlib
import json
import logging
from collections.abc import AsyncIterator

from pymobiledevice3.remote.core_device.hid_service import TouchscreenContact
from pymobiledevice3.remote.core_device.pasteboard_service import PasteboardContent, PasteboardMonitor
from pymobiledevice3.remote.core_device.screen_stream import ScreenStreamServer, _SubState
from pymobiledevice3.remote.remote_service_discovery import RemoteServiceDiscoveryService

from .gestures import Contact
from .hevc import picture_size, to_annex_b
from .session import LoginFailed, Session, VideoFrame

logger = logging.getLogger(__name__)

# Message types of the server's stream.
_KEY, _DELTA, _KEY_AFTER_RESET = 0, 1, 2
# About a quarter second; the server then drops the backlog and asks for a key frame.
_VIDEO_QUEUE = 16
_AUDIO_QUEUE = 16
_FIRST_FRAME_TIMEOUT_S = 15
_KEY_FRAME_RETRY_S = 1


class IPad(ScreenStreamServer):
    def __init__(self, rsd: RemoteServiceDiscoveryService, name: str, port: int, password: str) -> None:
        super().__init__(rsd, bind="127.0.0.1", http_port=port)
        self.name = name
        self._session_password = password
        self._busy = False
        self._measured: tuple[bytes, tuple[int, int]] | None = None

    async def _serve_connection(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        if self._busy:
            logger.info("refused a second client")
            return
        self._busy = True
        try:
            await Session(self, self._session_password, reader, writer).run()
        except (LoginFailed, TimeoutError, ValueError, ConnectionError, asyncio.IncompleteReadError) as e:
            logger.info("session ended: %s", e or type(e).__name__)
        finally:
            self._busy = False

    @property
    def listening(self) -> bool:
        # serve() starts this right after it opened the port.
        return self._display_monitor_task is not None

    # ----- Device

    def native_size(self) -> tuple[int, int]:
        """Size of the decoded picture. The encoder may pad it beyond the display's own size."""
        sps = self._sps_nal
        if sps is None:
            return self._display_size or (1, 1)
        if self._measured is None or self._measured[0] != sps:
            self._measured = sps, picture_size(sps)
        return self._measured[1]

    def rotation(self) -> int:
        return self._display_rotation

    def request_key_frame(self) -> None:
        self._request_recovery_idr(reason="client")

    async def video(self) -> AsyncIterator[VideoFrame]:
        await self._ensure_fresh_stream()
        await asyncio.wait_for(self._stream_ready.wait(), _FIRST_FRAME_TIMEOUT_S)
        queue: asyncio.Queue[bytes] = asyncio.Queue(maxsize=_VIDEO_QUEUE)
        state = _SubState()
        state.mark_needs_key(asyncio.get_running_loop().time())
        self._subscribers[queue] = state
        self.request_key_frame()
        try:
            while True:
                try:
                    message = await asyncio.wait_for(queue.get(), _KEY_FRAME_RETRY_S)
                except TimeoutError:
                    # Normal on a still screen, unless the key frame itself never came.
                    if state.needs_key:
                        self.request_key_frame()
                    continue
                kind, body = message[4], message[5:]
                if kind in (_KEY, _KEY_AFTER_RESET):
                    sets = [nal for nal in (self._vps_nal, self._sps_nal, self._pps_nal) if nal]
                    yield VideoFrame(to_annex_b(body, sets), True)
                elif kind == _DELTA:
                    yield VideoFrame(to_annex_b(body, []), False)
        finally:
            self._subscribers.pop(queue, None)

    async def audio(self) -> AsyncIterator[bytes]:
        await self._ensure_audio_stream()
        queue: asyncio.Queue[bytes] = asyncio.Queue(maxsize=_AUDIO_QUEUE)
        self._audio_subscribers[queue] = None
        try:
            while True:
                yield (await queue.get())[4:]
        finally:
            self._audio_subscribers.pop(queue, None)

    async def copied_text(self) -> AsyncIterator[str]:
        queue: asyncio.Queue[str] = asyncio.Queue()

        def on_change(content: PasteboardContent) -> None:
            if content.text:
                queue.put_nowait(content.text)

        monitor = self._clipboard_monitor = PasteboardMonitor(self._rsd, on_change)
        await monitor.start()
        try:
            while True:
                yield await queue.get()
        finally:
            self._clipboard_monitor = None
            with contextlib.suppress(Exception):
                await monitor.stop()

    async def set_clipboard(self, text: str) -> None:
        await self._clipboard_set(text=text)

    async def touch(self, contacts: list[Contact]) -> None:
        await self._ensure_hid()
        uhs, service_id = self._uhs, self._touch_service_id
        if uhs is None or service_id is None:
            return
        picture = self.native_size()
        display = self._display_size or picture

        def scaled(fraction: float, axis: int) -> int:
            return round(min(fraction * picture[axis] / display[axis], 1) * 0xFFFF)

        await uhs.send_multitouch(
            [TouchscreenContact(c.id, scaled(c.x, 0), scaled(c.y, 1), c.touching) for c in contacts],
            service_id=service_id,
        )

    async def press_keys(self, usages: list[int]) -> None:
        await self._handle_key(json.dumps({"usages": usages}).encode())

    async def button(self, name: str) -> None:
        await self._handle_button(json.dumps({"name": name}).encode())
