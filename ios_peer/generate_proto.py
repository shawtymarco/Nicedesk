"""Generates ios_peer/message_pb2.py from the app's message.proto."""

import sys
from pathlib import Path

from grpc_tools import protoc

here = Path(__file__).resolve().parent
protos = here.parent / "libs" / "base" / "protos"
sys.exit(protoc.main(["protoc", f"-I{protos}", f"--python_out={here / 'ios_peer'}", str(protos / "message.proto")]))
