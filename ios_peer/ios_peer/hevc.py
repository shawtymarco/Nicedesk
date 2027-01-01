"""From the length-prefixed NAL units of the stream server to the Annex B the client decodes."""

_START_CODE = b"\0\0\0\1"
NAL_VPS, NAL_SPS, NAL_PPS = 32, 33, 34


def picture_size(sps: bytes) -> tuple[int, int]:
    """Width and height a decoder outputs for a stream with this SPS NAL unit."""
    rbsp = sps[2:].replace(b"\0\0\3", b"\0\0")
    bits = int.from_bytes(rbsp, "big")
    left = len(rbsp) * 8

    def u(n: int) -> int:
        nonlocal left
        left -= n
        if left < 0:
            raise ValueError("SPS is cut short")
        return bits >> left & (1 << n) - 1

    def ue() -> int:
        zeros = 0
        while not u(1):
            zeros += 1
        return (1 << zeros) - 1 + u(zeros)

    u(4)
    sub_layers = u(3)
    u(1)
    u(88)  # general profile and constraint flags
    u(8)  # general level
    present = [(u(1), u(1)) for _ in range(sub_layers)]
    if sub_layers:
        u(2 * (8 - sub_layers))
    for profile, level in present:
        u(88 * profile + 8 * level)
    ue()
    chroma = ue()
    if chroma == 3:
        u(1)
    width, height = ue(), ue()
    if u(1):
        sub_width, sub_height = (2 if chroma in (1, 2) else 1), (2 if chroma == 1 else 1)
        left_crop, right_crop, top_crop, bottom_crop = ue(), ue(), ue(), ue()
        width -= sub_width * (left_crop + right_crop)
        height -= sub_height * (top_crop + bottom_crop)
    return width, height


def to_annex_b(access_unit: bytes, parameter_sets: list[bytes]) -> bytes:
    """``parameter_sets`` are put in front if the access unit has no SPS of its own."""
    out = []
    has_sps = False
    i = 0
    while i + 4 <= len(access_unit):
        size = int.from_bytes(access_unit[i : i + 4], "big")
        nal = access_unit[i + 4 : i + 4 + size]
        i += 4 + size
        if not nal:
            continue
        has_sps |= (nal[0] >> 1) & 0x3F == NAL_SPS
        out += (_START_CODE, nal)
    if parameter_sets and not has_sps:
        out = [part for nal in parameter_sets for part in (_START_CODE, nal)] + out
    return b"".join(out)
