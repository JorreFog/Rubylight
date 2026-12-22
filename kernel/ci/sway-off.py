#!/usr/bin/env python3
"""In the guest, with sway running: how long after its owner dies is a display gone?

sway-off.py VDISPLAY CYCLES

Kills the process that owns the display, as if the host had crashed, and takes the time
until sway's IPC reports an output change and lists no output any more. Standard library only.
"""
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import time

GET_OUTPUTS, SUBSCRIBE, OUTPUT_EVENT = 3, 2, 0x80000001


class Sway:
    def __init__(self):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(os.environ["SWAYSOCK"])
        self.socket.settimeout(20)

    def send(self, kind, body=b""):
        self.socket.sendall(b"i3-ipc" + struct.pack("=II", len(body), kind) + body)

    def receive(self):
        def exactly(count):
            data = b""
            while len(data) < count:
                data += self.socket.recv(count - len(data))
            return data

        length, kind = struct.unpack("=6xII", exactly(14))
        return kind, json.loads(exactly(length))

    def outputs(self):
        self.send(GET_OUTPUTS)
        return [output for output in self.receive()[1] if output.get("active")]


def wait_for(events, ask, count):
    while len(ask.outputs()) != count:
        events.receive()


vdisplay, cycles = sys.argv[1], int(sys.argv[2])
events, ask = Sway(), Sway()
events.send(SUBSCRIBE, b'["output"]')
events.receive()
times = []
for _ in range(cycles):
    owner = subprocess.Popen([vdisplay, "1920x1080@120", "--quiet", "--seconds", "60"], stdout=subprocess.DEVNULL)
    wait_for(events, ask, 1)
    time.sleep(0.4)
    start = time.monotonic()
    owner.send_signal(signal.SIGKILL)
    wait_for(events, ask, 0)
    times.append((time.monotonic() - start) * 1e3)
    owner.wait()
    time.sleep(0.2)
times.sort()
at = [times[round((len(times) - 1) * q)] for q in (0.5, 0.95, 0.99, 1)]
print(f"owner killed to output gone from sway, {cycles} times: "
      "p50 {:.1f}, p95 {:.1f}, p99 {:.1f}, max {:.1f} ms".format(*at))
