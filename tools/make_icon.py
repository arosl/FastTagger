#!/usr/bin/env python3
"""tools/make_icon.py OUT.icns: write the icon of FastTagger.app (SPEC.md §18.1).

It is the shape that theme::app_icon() draws for the window (crates/fasttagger/src/theme.rs): a
label with a hole, white, on a rounded square of the accent colour. The icon is drawn here at build
time, so no image file is in the repository (SPEC.md §17.8). A placeholder until FastTagger has a
designed icon.

The design is 64 units wide, as app_icon()'s. Its rounded square fills 824 of 1024 pixels, as the
app icons of macOS do. The edges are smoothed by the distance to each shape. Only the standard
library (Python 3.9, the python3 of the Xcode command line tools), so tools/make_app.sh and a
Homebrew formula can run it.
"""

import math
import struct
import sys
import zlib

ACCENT = (0x2B, 0x56, 0xC6)  # theme.rs LIGHT.accent
FILL = 824 / 1024  # the share of the canvas that the rounded square covers
ROOT2 = math.sqrt(2.0)

# The entries of an .icns as iconutil writes them: (type, side in pixels).
ENTRIES = [
    (b"icp4", 16),
    (b"ic11", 32),
    (b"icp5", 32),
    (b"ic12", 64),
    (b"ic07", 128),
    (b"ic13", 256),
    (b"ic08", 256),
    (b"ic14", 512),
    (b"ic09", 512),
    (b"ic10", 1024),
]


def ground(x, y):
    """Signed distance (units, negative inside) to the rounded square of app_icon()."""
    dx, dy = abs(x - 32.0) - 20.0, abs(y - 32.0) - 20.0
    return math.hypot(max(dx, 0.0), max(dy, 0.0)) + min(max(dx, dy), 0.0) - 12.0


def label(x, y):
    """Signed distance (about) to the label of app_icon(): a square on its corner, longer at one
    side, with a hole."""
    u, v = (x - y) / ROOT2, (x + y - 64.0) / ROOT2
    return max(
        abs(u) - 13.0,
        abs(v) - 19.0,
        (abs(u) - 24.0 - v) / ROOT2,
        3.4 - math.hypot(u, v + 11.0),
    )


def picture(side):
    """The icon as rows of RGBA bytes, `side` pixels square."""
    scale = side * FILL / 64.0  # pixels per unit
    offset = side * (1.0 - FILL) / 2.0
    rows = []
    for py in range(side):
        y = (py + 0.5 - offset) / scale
        row = bytearray()
        for px in range(side):
            x = (px + 0.5 - offset) / scale
            alpha = min(max(0.5 - ground(x, y) * scale, 0.0), 1.0)
            white = min(max(0.5 - label(x, y) * scale, 0.0), 1.0)
            ink = [round(c + (255 - c) * white) for c in ACCENT]
            row += bytes(ink) + bytes([round(alpha * 255)])
        rows.append(bytes(row))
    return rows


def png(side):
    rows = picture(side)
    raw = b"".join(b"\x00" + row for row in rows)

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", side, side, 8, 6, 0, 0, 0)  # 8 bits, RGBA
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def icns():
    drawn = {}
    body = b""
    for kind, side in ENTRIES:
        if side not in drawn:
            drawn[side] = png(side)
        body += kind + struct.pack(">I", 8 + len(drawn[side])) + drawn[side]
    return b"icns" + struct.pack(">I", 8 + len(body)) + body


def main(argv):
    if len(argv) != 2 or argv[1].startswith("-"):
        sys.stderr.write(__doc__.split("\n\n")[0] + "\n")
        return 2
    with open(argv[1], "wb") as out:
        out.write(icns())
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
