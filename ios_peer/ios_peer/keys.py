"""Key codes the client sends, as USB HID keyboard usages (page 0x07)."""

from .message_pb2 import ControlKey

SHIFT, GUI = 0xE1, 0xE3
KEY_V = 0x19


def _run(first_code: int, usages: str) -> dict[int, int]:
    return {first_code + i: int(u, 16) for i, u in enumerate(usages.split())}


# Map mode. For a peer that is not Windows, macOS or Android the client sends X11 key codes, which
# name a physical key. So the iPad applies its own layout, and Korean is composed on the device.
X11_TO_HID: dict[int, int] = {
    **_run(9, "29 1E 1F 20 21 22 23 24 25 26 27 2D 2E 2A 2B"),  # Esc 1..0 - = Backspace Tab
    **_run(24, "14 1A 08 15 17 1C 18 0C 12 13 2F 30 28 E0"),  # q..p [ ] Enter LeftCtrl
    **_run(38, "04 16 07 09 0A 0B 0D 0E 0F 33 34 35 E1 31"),  # a..l ; ' ` LeftShift backslash
    **_run(52, "1D 1B 06 19 05 11 10 36 37 38 E5 55 E2 2C 39"),  # z../ RightShift KP* LeftAlt Space Caps
    **_run(67, "3A 3B 3C 3D 3E 3F 40 41 42 43 53 47"),  # F1..F10 NumLock ScrollLock
    **_run(79, "5F 60 61 56 5C 5D 5E 57 59 5A 5B 62 63"),  # keypad 7 8 9 - 4 5 6 + 1 2 3 0 .
    **_run(94, "64 44 45 87"),  # ISO key, F11, F12, Ro
    **_run(104, "58 E4 54 46 E6"),  # KP Enter, RightCtrl, KP/, PrintScreen, RightAlt
    **_run(110, "4A 52 4B 50 4F 4D 51 4E 49 4C"),  # Home Up PgUp Left Right End Down PgDn Ins Del
    **_run(121, "7F 81 80"),  # mute, volume down, volume up
    127: 0x48,  # Pause
    **_run(130, "90 91 89 E3 E7 65"),  # Hangul, Hanja, Yen, LeftGUI, RightGUI, Menu
}

CONTROL_KEY_TO_HID: dict[int, int] = {
    ControlKey.Alt: 0xE2,
    ControlKey.Backspace: 0x2A,
    ControlKey.CapsLock: 0x39,
    ControlKey.Control: 0xE0,
    ControlKey.Delete: 0x4C,
    ControlKey.DownArrow: 0x51,
    ControlKey.End: 0x4D,
    ControlKey.Escape: 0x29,
    **{getattr(ControlKey, f"F{i}"): 0x39 + i for i in range(1, 13)},
    ControlKey.Home: 0x4A,
    ControlKey.LeftArrow: 0x50,
    ControlKey.Meta: GUI,
    ControlKey.PageDown: 0x4E,
    ControlKey.PageUp: 0x4B,
    ControlKey.Return: 0x28,
    ControlKey.RightArrow: 0x4F,
    ControlKey.Shift: SHIFT,
    ControlKey.Space: 0x2C,
    ControlKey.Tab: 0x2B,
    ControlKey.UpArrow: 0x52,
    ControlKey.RShift: 0xE5,
    ControlKey.RControl: 0xE4,
    ControlKey.RAlt: 0xE6,
    ControlKey.NumpadEnter: 0x58,
    ControlKey.Insert: 0x49,
}

_PLAIN = "abcdefghijklmnopqrstuvwxyz1234567890\n\x1b\b\t -=[]\\\0;'`,./"
_SHIFTED = "ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()\0\0\0\0\0_+{}|\0:\"~<>?"
CHAR_TO_HID: dict[str, tuple[int, bool]] = {
    **{c: (4 + i, False) for i, c in enumerate(_PLAIN) if c != "\0"},
    **{c: (4 + i, True) for i, c in enumerate(_SHIFTED) if c != "\0"},
    "\r": (0x28, False),
}
