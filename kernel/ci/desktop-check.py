#!/usr/bin/env python3
"""Pictures and a mouse for desktop-check.sh; standard library only.

desktop-check.py image FILE.png WIDTH HEIGHT    write a test picture
desktop-check.py compare FILE.ppm [RRGGBB]      compare a capture with it, or a colour
desktop-check.py mouse SECONDS                  plug a uinput mouse in and move it
"""
import fcntl
import os
import struct
import sys
import time
import zlib


def pixel(x, y):
    """Gradients that no shift, swap or scale leaves alone, and hard edges."""
    if (x // 40 + y // 40) % 2:
        return bytes((x * 255 // 4095 & 255, y & 255, (x ^ y) & 255))
    return bytes((x & 255, (x * 3 + y * 5) & 255, 255 - (y & 255)))


def image(path, width, height):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    rows = b"".join(b"\0" + b"".join(pixel(x, y) for x in range(width)) for y in range(height))
    with open(path, "wb") as out:
        out.write(b"\x89PNG\r\n\x1a\n"
                  + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
                  + chunk(b"IDAT", zlib.compress(rows, 1)) + chunk(b"IEND", b""))


def compare(path, colour):
    with open(path, "rb") as capture:
        magic, size, depth, data = capture.read().split(b"\n", 3)
    width, height = map(int, size.split())
    assert (magic, depth, len(data)) == (b"P6", b"255", width * height * 3)
    if colour:
        want = bytes.fromhex(colour) * (width * height)
    else:
        want = b"".join(pixel(x, y) for y in range(height) for x in range(width))
    worst = max(abs(a - b) for a, b in zip(data, want))
    wrong = sum(data[i:i + 3] != want[i:i + 3] for i in range(0, len(want), 3))
    print(f"{width}x{height}: {wrong} of {width * height} pixels differ, by at most {worst}")
    return worst == 0


def mouse(seconds):
    ev_key, ev_rel, syn = 1, 2, struct.pack("llHHi", 0, 0, 0, 0, 0)
    fd = os.open("/dev/uinput", os.O_WRONLY)
    for request, value in ((0x40045564, ev_key), (0x40045564, ev_rel), (0x40045565, 0x110),
                           (0x40045566, 0), (0x40045566, 1)):
        fcntl.ioctl(fd, request, value)
    os.write(fd, struct.pack("80sHHHHI1024x", b"test mouse", 3, 1, 1, 1, 0))
    fcntl.ioctl(fd, 0x5501)
    time.sleep(1)
    end, steps = time.monotonic() + seconds, 0
    while time.monotonic() < end:
        step = 5 if steps // 40 % 2 == 0 else -5
        os.write(fd, struct.pack("llHHi", 0, 0, ev_rel, 0, step)
                 + struct.pack("llHHi", 0, 0, ev_rel, 1, 2 * step) + syn)
        steps += 1
        time.sleep(0.02)
    print(f"{steps} mouse movements")


command, args = sys.argv[1], sys.argv[2:]
if command == "image":
    image(args[0], int(args[1]), int(args[2]))
elif command == "compare":
    sys.exit(not compare(args[0], args[1] if len(args) > 1 else ""))
elif command == "mouse":
    mouse(float(args[0]))
