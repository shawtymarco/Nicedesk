"""A device made of a test pattern, for running the whole path without an iPad."""

import asyncio
import fractions

import av

from ios_peer.session import VideoFrame


class FakeDevice:
    """Flips between dark and bright on every touch, so input to picture latency can be measured."""

    def __init__(self, width=834, height=1194, rotation=0, fps=60):
        self.name = "Fake iPad"
        self.size, self.turn, self.fps = (width, height), rotation, fps
        self.touches, self.key_reports, self.buttons, self.clipboard = [], [], [], []
        self.copied: asyncio.Queue[str] = asyncio.Queue()
        self.bright = False
        self.want_key = True

    def native_size(self):
        return self.size

    def rotation(self):
        return self.turn

    def request_key_frame(self):
        self.want_key = True

    async def video(self):
        width, height = self.size
        encoder = av.CodecContext.create("libx265", "w")
        encoder.width, encoder.height, encoder.pix_fmt = width, height, "yuv420p"
        encoder.time_base = fractions.Fraction(1, self.fps)
        encoder.options = {
            "preset": "ultrafast",
            "tune": "zerolatency",
            "x265-params": "log-level=error:bframes=0:repeat-headers=1:keyint=600",
        }
        n = 0
        while True:
            frame = av.VideoFrame(width, height, "yuv420p")
            luma = 200 if self.bright else 40
            line = frame.planes[0].line_size
            rows = bytearray(bytes([luma]) * (line * height))
            # A moving bar on top, and a white corner that shows which way is up.
            bar = n * 8 % (width - 40)
            for y in range(40):
                rows[y * line + bar : y * line + bar + 40] = b"\xeb" * 40
            for y in range(60, 160):
                rows[y * line : y * line + 100] = b"\xeb" * 100
            frame.planes[0].update(bytes(rows))
            for plane in list(frame.planes)[1:]:
                plane.update(b"\x80" * (plane.line_size * plane.height))
            frame.pts = n
            if self.want_key:
                frame.pict_type = av.video.frame.PictureType.I
                self.want_key = False
            n += 1
            for packet in encoder.encode(frame):
                yield VideoFrame(bytes(packet), packet.is_keyframe)
            await asyncio.sleep(1 / self.fps)

    async def audio(self):
        while True:
            yield b"\x10\x00\xf0\xff" * 480
            await asyncio.sleep(0.01)

    async def copied_text(self):
        while True:
            yield await self.copied.get()

    async def touch(self, contacts):
        if not self.touches or not self.touches[-1][0].touching:
            self.bright = not self.bright
        self.touches.append(contacts)

    async def press_keys(self, usages):
        self.key_reports.append(usages)

    async def button(self, name):
        self.buttons.append(name)

    async def set_clipboard(self, text):
        self.clipboard.append(text)
