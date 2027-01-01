"""RustDesk's packet framing: the low two bits of the first byte say how long the length is."""

import asyncio

MAX_LOGIN_PACKET = 64 * 1024
MAX_PACKET = 32 * 1024 * 1024


def encode(payload: bytes) -> bytes:
    n = len(payload)
    for extra, limit in enumerate((0x3F, 0x3FFF, 0x3FFFFF, 0x3FFFFFFF)):
        if n <= limit:
            return (n << 2 | extra).to_bytes(extra + 1, "little") + payload
    raise ValueError("packet too big")


async def read(reader: asyncio.StreamReader, limit: int = MAX_PACKET) -> bytes:
    """One packet. Raises `asyncio.IncompleteReadError` at the end of the stream."""
    head = await reader.readexactly(1)
    head += await reader.readexactly(head[0] & 3)
    n = int.from_bytes(head, "little") >> 2
    if n > limit:
        raise ValueError(f"packet of {n} bytes exceeds {limit}")
    return await reader.readexactly(n)
