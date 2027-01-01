"""Touch to picture latency over the network path, without the client's own rendering.

Works with any peer whose screen flips between dark and bright on every touch.
usage: python measure_latency.py <host> <port> <password> [samples]
"""

import asyncio
import statistics
import sys
import time
from pathlib import Path

import av

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from ios_peer import framing  # noqa: E402
from ios_peer.message_pb2 import Message  # noqa: E402
from ios_peer.session import password_proof  # noqa: E402


def brightness(frame: av.VideoFrame) -> float:
    plane = frame.planes[0]
    row = bytes(memoryview(plane)[plane.line_size * (frame.height // 2) :][: frame.width])
    return sum(row) / len(row)


async def main() -> None:
    host, port, password = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    samples = int(sys.argv[4]) if len(sys.argv) > 4 else 100
    reader, writer = await asyncio.open_connection(host, port, limit=2**24)

    def send(message: Message) -> None:
        writer.write(framing.encode(message.SerializeToString()))

    decoder, format_name = None, None
    display = None
    results, arrivals, size = [], [], 0
    bright, touched = None, None
    deadline = time.perf_counter() + 90
    while len(results) < samples and time.perf_counter() < deadline:
        message = Message.FromString(await asyncio.wait_for(framing.read(reader), 20))
        match message.WhichOneof("union"):
            case "hash":
                login = Message()
                request = login.login_request
                request.password = password_proof(password, message.hash.salt, message.hash.challenge)
                request.username = host  # an address, as the client sends for a direct connection
                request.my_id, request.my_name, request.version = "latency", "latency", "1.5.5"
                decoding = request.option.supported_decoding
                decoding.ability_h264 = decoding.ability_h265 = decoding.ability_vp9 = decoding.ability_vp8 = 1
                send(login)
            case "login_response":
                if message.login_response.error:
                    sys.exit(f"login failed: {message.login_response.error}")
                display = message.login_response.peer_info.displays[0]
                print("peer", message.login_response.peer_info.platform, display.width, display.height)
            case "test_delay" if not message.test_delay.from_client:
                send(message)
            case "video_frame":
                kind = message.video_frame.WhichOneof("union")
                if kind != format_name:
                    format_name = kind
                    decoder = av.CodecContext.create(
                        {"h264s": "h264", "h265s": "hevc", "vp9s": "vp9", "vp8s": "vp8"}[kind], "r"
                    )
                    decoder.thread_count = 1
                    print("codec", kind)
                now = time.perf_counter()
                arrivals.append(now)
                for packet in getattr(message.video_frame, kind).frames:
                    size += len(packet.data)
                    try:
                        frames = decoder.decode(av.Packet(packet.data))
                    except av.FFmpegError:
                        continue
                    for frame in frames:
                        is_bright = brightness(frame) > 128
                        if touched is not None and is_bright != bright:
                            results.append((time.perf_counter() - touched) * 1000)
                            touched = None
                        bright = is_bright
                if touched is not None and now - touched > 2:
                    touched = None
                if touched is None and len(arrivals) > 2:
                    await asyncio.sleep(0.05 + 0.013 * (len(results) % 7))
                    touched = time.perf_counter()
                    for mask in (0, 9, 10):
                        event = Message()
                        event.mouse_event.mask = mask
                        event.mouse_event.x, event.mouse_event.y = display.width // 2, display.height // 2
                        send(event)
        await writer.drain()
    writer.close()
    if not results:
        sys.exit("no touch changed the picture")
    results.sort()
    span = arrivals[-1] - arrivals[0]
    print(
        f"{len(results)} samples: median {statistics.median(results):.0f} ms, "
        f"p95 {results[int(len(results) * 0.95) - 1]:.0f} ms, max {results[-1]:.0f} ms | "
        f"{len(arrivals) / span:.0f} fps, {size * 8 / span / 1e6:.1f} Mbit/s"
    )


asyncio.run(main())
