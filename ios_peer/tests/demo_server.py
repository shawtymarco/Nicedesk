"""Serves the fake iPad, to try the real Windows client without a device.

usage: python demo_server.py <port> <password> [rotation]
"""

import asyncio
import logging
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from fake_device import FakeDevice  # noqa: E402

from ios_peer.session import Session  # noqa: E402


async def main() -> None:
    port, password = int(sys.argv[1]), sys.argv[2]
    device = FakeDevice(rotation=int(sys.argv[3]) if len(sys.argv) > 3 else 0)

    async def serve(reader, writer):
        try:
            await Session(device, password, reader, writer).run()
        except Exception as e:
            print("session ended:", type(e).__name__, e, flush=True)
        finally:
            print("touches", len(device.touches), "keys", device.key_reports[-6:], "buttons", device.buttons, flush=True)
            writer.close()

    server = await asyncio.start_server(serve, "127.0.0.1", port)
    print("serving", port, flush=True)
    await server.serve_forever()


logging.basicConfig(level=logging.INFO)
asyncio.run(main())
