"""Started by the Windows app. Reports its state as JSON lines on stdout.

The password comes from the environment, as arguments are visible to every process on the PC.
"""

import asyncio
import json
import logging
import os
import socket
import sys
import threading

from packaging.version import Version
from pymobiledevice3.exceptions import (
    AlreadyMountedError,
    ConnectionTerminatedError,
    NoDeviceConnectedError,
    PyMobileDevice3Exception,
)
from pymobiledevice3.lockdown import create_using_usbmux
from pymobiledevice3.remote.userspace_tunnel import UserspaceRsdTunnel
from pymobiledevice3.services.mobile_image_mounter import auto_mount

from .device import IPad

PASSWORD_VARIABLE = "IOS_PEER_PASSWORD"
MIN_VERSION = Version("27.0")
# The client files settings and history under the address, so it should stay the same.
PREFERRED_PORT = 21195


def report(state: str, **details: object) -> None:
    print(json.dumps({"state": state, **details}, ensure_ascii=False), flush=True)


def choose_port() -> int:
    for port in (PREFERRED_PORT, 0):
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", port))
            except OSError:
                continue
            return s.getsockname()[1]
    raise OSError("no free port")


def stop_when_parent_exits(loop: asyncio.AbstractEventLoop, task: asyncio.Task[None]) -> None:
    def wait() -> None:
        sys.stdin.buffer.read()
        loop.call_soon_threadsafe(task.cancel)

    threading.Thread(target=wait, daemon=True).start()


async def serve(password: str) -> None:
    if "--exit-with-parent" in sys.argv:
        task = asyncio.current_task()
        assert task is not None
        stop_when_parent_exits(asyncio.get_running_loop(), task)
    report("connecting")
    lockdown = await create_using_usbmux()
    try:
        name = lockdown.all_values.get("DeviceName") or "iPad"
        serial, version = lockdown.udid, lockdown.product_version
        if Version(version) < MIN_VERSION:
            report("error", reason="ios-too-old", version=version)
            return
        if not await lockdown.get_developer_mode_status():
            report("error", reason="developer-mode-off")
            return
    finally:
        await lockdown.close()
    async with UserspaceRsdTunnel(serial=serial) as rsd:
        report("preparing", name=name)
        try:
            await auto_mount(rsd)
        except AlreadyMountedError:
            pass
        port = choose_port()
        ipad = IPad(rsd, name, port, password)
        server = asyncio.create_task(ipad.serve())
        while not server.done() and not ipad.listening:
            await asyncio.sleep(0.1)
        if ipad.listening:
            report("ready", name=name, port=port)
        await server


def main() -> int:
    logging.basicConfig(level=logging.INFO, stream=sys.stderr)
    password = os.environ.pop(PASSWORD_VARIABLE, "")
    if len(password) < 16:
        report("error", reason="no-password")
        return 2
    try:
        asyncio.run(serve(password))
    except asyncio.CancelledError:
        return 0
    except NoDeviceConnectedError:
        report("error", reason="no-device")
        return 1
    except ConnectionTerminatedError:
        report("disconnected")
        return 1
    except PyMobileDevice3Exception as e:
        report("error", reason="device", detail=f"{type(e).__name__}: {e}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
