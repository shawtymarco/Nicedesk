import asyncio
import contextlib

import av
import pytest
from fake_device import FakeDevice

from ios_peer import framing
from ios_peer.message_pb2 import KeyboardMode, Message, OptionMessage
from ios_peer.session import Session, password_proof

PASSWORD = "correct horse battery"


class Client:
    def __init__(self, reader, writer):
        self.reader, self.writer = reader, writer

    async def send(self, message):
        self.writer.write(framing.encode(message.SerializeToString()))
        await self.writer.drain()

    async def receive(self, kind):
        while True:
            message = Message.FromString(await asyncio.wait_for(framing.read(self.reader), 10))
            if message.WhichOneof("union") == kind:
                return message

    async def login(self, password=PASSWORD, h265=1):
        if not hasattr(self, "hash"):
            self.hash = (await self.receive("hash")).hash
        message = Message()
        request = message.login_request
        request.password = password_proof(password, self.hash.salt, self.hash.challenge)
        request.option.supported_decoding.ability_h265 = h265
        await self.send(message)
        return (await self.receive("login_response")).login_response


@contextlib.asynccontextmanager
async def connect(device):
    async def serve(reader, writer):
        with contextlib.suppress(Exception):
            await Session(device, PASSWORD, reader, writer).run()
        writer.close()

    server = await asyncio.start_server(serve, "127.0.0.1", 0)
    client = Client(*await asyncio.open_connection(*server.sockets[0].getsockname(), limit=2**22))
    try:
        yield client
    finally:
        client.writer.close()
        server.close()


def run(test, device=None):
    async def go():
        d = device or FakeDevice(width=320, height=480, fps=30)
        async with connect(d) as client:
            await test(d, client)

    asyncio.run(go())


def test_wrong_password_shows_nothing():
    async def go(device, client):
        assert (await client.login("wrong")).error == "Wrong Password"
        assert (await client.login()).peer_info.displays[0].width == 320

    run(go)


def test_gives_up_after_too_many_wrong_passwords():
    async def go(device, client):
        for _ in range(5):
            await client.login("wrong")
        with pytest.raises((asyncio.IncompleteReadError, ConnectionError)):
            await client.login()

    run(go)


def test_client_without_h265_is_told_why():
    async def go(device, client):
        assert "H.265" in (await client.login(h265=0)).error

    run(go)


def test_video_decodes():
    async def go(device, client):
        await client.login()
        decoder = av.CodecContext.create("hevc", "r")
        frames = []
        first = True
        while len(frames) < 5:
            frame = (await client.receive("video_frame")).video_frame.h265s.frames[0]
            assert frame.key or not first
            first = False
            frames += decoder.decode(av.Packet(frame.data))
        assert (frames[0].width, frames[0].height) == (320, 480)

    run(go)


def test_sideways_display_is_announced_and_touches_are_turned_back():
    async def go(device, client):
        display = (await client.login()).peer_info.displays[0]
        assert (display.width, display.height, display.rotation) == (480, 320, 90)
        for mask in (0, 1 | 1 << 3):
            message = Message()
            message.mouse_event.mask = mask
            await client.send(message)
        await asyncio.sleep(0.2)
        assert (device.touches[0][0].x, device.touches[0][0].y) == (0, 1)
        device.turn = 0
        switch = None
        while switch is None:
            misc = (await client.receive("misc")).misc
            if misc.WhichOneof("union") == "switch_display":
                switch = misc.switch_display
        assert (switch.width, switch.height, switch.rotation) == (320, 480, 0)

    run(go, FakeDevice(width=320, height=480, rotation=90, fps=30))


def test_physical_keys_and_text():
    async def go(device, client):
        await client.login()
        for code, down in ((50, True), (38, True), (38, False), (50, False)):  # Shift+A
            message = Message()
            message.key_event.mode = KeyboardMode.Map
            message.key_event.chr = code
            message.key_event.down = down
            await client.send(message)
        message = Message()
        message.key_event.seq = "한글"
        await client.send(message)
        await asyncio.sleep(0.3)
        assert device.key_reports[:4] == [[0xE1], [0xE1, 0x04], [0xE1], []]
        assert device.clipboard == ["한글"]
        assert device.key_reports[4:6] == [[0xE3, 0x19], []]

    run(go)


def test_waiting_moves_are_merged_but_clicks_are_not():
    async def go(device, client):
        await client.login()
        for mask, x in ((9, 0), *((0, i) for i in range(200)), (10, 199)):
            message = Message()
            message.mouse_event.mask, message.mouse_event.x = mask, x
            client.writer.write(framing.encode(message.SerializeToString()))
        await client.writer.drain()
        await asyncio.sleep(0.5)
        touches = [t[0] for t in device.touches]
        assert touches[0].touching and not touches[-1].touching
        assert touches[-1].x == pytest.approx(199 / 320)
        assert len(touches) < 200

    run(go)


def test_clipboard_both_ways_and_switch():
    async def go(device, client):
        await client.login()
        message = Message()
        message.multi_clipboards.clipboards.add(content="안녕".encode())
        await client.send(message)
        await device.copied.put("from iPad")
        received = await client.receive("multi_clipboards")
        assert received.multi_clipboards.clipboards[0].content == b"from iPad"
        option = Message()
        option.misc.option.disable_clipboard = OptionMessage.Yes
        await client.send(option)
        await client.send(message)
        await asyncio.sleep(0.2)
        assert device.clipboard == ["안녕"]

    run(go)


def test_audio_is_opus():
    async def go(device, client):
        await client.login()
        data = (await client.receive("audio_frame")).audio_frame.data
        decoder = av.CodecContext.create("libopus", "r")
        decoder.sample_rate, decoder.layout = 48000, "stereo"
        assert sum(f.samples for f in decoder.decode(av.Packet(data))) == 480

    run(go)


def test_disconnect_lifts_finger_and_keys():
    async def go():
        device = FakeDevice(width=320, height=480, fps=30)
        async with connect(device) as client:
            await client.login()
            message = Message()
            message.mouse_event.mask = 9
            await client.send(message)
            await asyncio.sleep(0.2)
            client.writer.close()
            await asyncio.sleep(0.3)
        assert not device.touches[-1][0].touching
        assert device.key_reports[-1] == []

    asyncio.run(go())
