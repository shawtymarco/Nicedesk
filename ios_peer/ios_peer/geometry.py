"""The stream shows the display in its native orientation; the client turns it upright."""


def to_native(x: float, y: float, rotation: int) -> tuple[float, float]:
    """A point of the upright picture, as the same point of the picture before it was turned.

    ``rotation`` is how many degrees clockwise the native picture is turned to be upright.
    """
    match rotation % 360:
        case 90:
            return y, 1 - x
        case 180:
            return 1 - x, 1 - y
        case 270:
            return 1 - y, x
    return x, y


def upright_size(width: int, height: int, rotation: int) -> tuple[int, int]:
    return (height, width) if rotation % 180 else (width, height)
