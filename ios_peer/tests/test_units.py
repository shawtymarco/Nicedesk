import asyncio

import pytest

from ios_peer import framing
from ios_peer.geometry import to_native, upright_size
from ios_peer.gestures import Gestures
from ios_peer.hevc import picture_size, to_annex_b


@pytest.mark.parametrize("size", [0, 1, 0x3F, 0x40, 0x3FFF, 0x4000, 0x3FFFFF, 0x400000])
def test_framing_round_trip(size):
    async def go():
        reader = asyncio.StreamReader(limit=2**24)
        reader.feed_data(framing.encode(b"x" * size) + framing.encode(b"next"))
        assert len(await framing.read(reader)) == size
        assert await framing.read(reader) == b"next"

    asyncio.run(go())


def test_framing_matches_the_rust_codec():
    assert framing.encode(b"a")[:1] == bytes([1 << 2])
    assert framing.encode(b"a" * 0x40)[:2] == (0x40 << 2 | 1).to_bytes(2, "little")


def test_framing_refuses_oversized_packets():
    async def go():
        reader = asyncio.StreamReader()
        reader.feed_data(framing.encode(b"x" * 100))
        with pytest.raises(ValueError):
            await framing.read(reader, limit=99)

    asyncio.run(go())


@pytest.mark.parametrize(
    "rotation,native",
    # Where the top left corner of the upright picture is in the native one.
    [(0, (0, 0)), (90, (0, 1)), (180, (1, 1)), (-90, (1, 0)), (270, (1, 0))],
)
def test_rotation_of_the_top_left_corner(rotation, native):
    assert to_native(0, 0, rotation) == native


def test_sideways_display_swaps_its_size():
    assert upright_size(834, 1194, 90) == (1194, 834)
    assert upright_size(834, 1194, 180) == (834, 1194)


def test_annex_b_adds_missing_parameter_sets_once():
    def unit(*nals):
        return b"".join(len(n).to_bytes(4, "big") + n for n in nals)

    sps, idr = bytes([33 << 1, 1, 7]), bytes([19 << 1, 1, 9])
    start = b"\0\0\0\1"
    assert to_annex_b(unit(idr), [sps]) == start + sps + start + idr
    assert to_annex_b(unit(sps, idr), [sps]) == start + sps + start + idr


@pytest.mark.parametrize("size", [(320, 480), (834, 1194), (1668, 2388), (1170, 2532)])
def test_picture_size_matches_the_decoder(size):
    from fractions import Fraction

    import av

    encoder = av.CodecContext.create("libx265", "w")
    encoder.width, encoder.height, encoder.pix_fmt = *size, "yuv420p"
    encoder.time_base = Fraction(1, 30)
    encoder.options = {"preset": "ultrafast", "x265-params": "log-level=error"}
    data = b"".join(bytes(p) for p in [*encoder.encode(av.VideoFrame(*size, "yuv420p")), *encoder.encode(None)])
    sps = next(n for n in data.replace(b"\0\0\0\1", b"\0\0\1").split(b"\0\0\1") if n and n[0] >> 1 == 33)
    assert picture_size(sps) == size


class Recorder:
    def __init__(self):
        self.touches, self.buttons = [], []
        self.gestures = Gestures(self.touch, self.button, lambda: (1000, 2000))

    async def touch(self, contacts):
        self.touches += contacts

    async def button(self, name):
        self.buttons.append(name)


def test_drag_is_one_contact():
    async def go():
        r = Recorder()
        await r.gestures.mouse(0, 100, 100)
        await r.gestures.mouse(1 | 1 << 3, 0, 0)
        await r.gestures.mouse(0, 500, 1000)
        await r.gestures.mouse(2 | 1 << 3, 0, 0)
        assert [(t.x, t.y, t.touching) for t in r.touches] == [(0.1, 0.05, True), (0.5, 0.5, True), (0.5, 0.5, False)]

    asyncio.run(go())


def test_wheel_moves_the_page_and_lifts_the_finger():
    async def go():
        r = Recorder()
        await r.gestures.mouse(0, 500, 1000)
        for _ in range(3):
            await r.gestures.mouse(3, 0, -1)
        await asyncio.sleep(0.6)
        assert not r.touches[-1].touching
        assert r.touches[0].y - r.touches[-1].y == pytest.approx(3 * 90 / 2000, abs=0.001)

    asyncio.run(go())


def test_long_scroll_stays_on_screen():
    async def go():
        r = Recorder()
        for _ in range(60):
            await r.gestures.mouse(3, 0, 1)
        await asyncio.sleep(1.5)
        assert all(0 <= t.y <= 1 for t in r.touches)
        assert sum(not t.touching for t in r.touches) > 1

    asyncio.run(go())


def test_touch_during_a_scroll_lifts_the_scrolling_finger_first():
    async def go():
        r = Recorder()
        await r.gestures.mouse(3, 0, 5)
        await asyncio.sleep(0.03)
        await r.gestures.mouse(1 | 1 << 3, 0, 0)
        down = [t.touching for t in r.touches]
        assert down[-2:] == [False, True]
        await r.gestures.release_all()
        assert not r.touches[-1].touching

    asyncio.run(go())


def test_middle_button_is_home():
    async def go():
        r = Recorder()
        await r.gestures.mouse(2 | 4 << 3, 0, 0)
        assert r.buttons == ["home"]

    asyncio.run(go())
