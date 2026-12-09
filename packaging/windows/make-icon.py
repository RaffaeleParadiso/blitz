"""Draws blitz.ico, the icon built into blitz.exe (see build.rs).

It is the amber folder with a lightning bolt of ../blitz.svg, drawn
separately for every size so that the small ones stay sharp. Only needed
again when the drawing changes:

    python packaging/windows/make-icon.py        (needs Pillow)
"""

import io
import os
import struct

from PIL import Image, ImageDraw

BACK = (0xD9, 0x9A, 0x1E, 0xFF)
FRONT = (0xF6, 0xC4, 0x4F, 0xFF)
# (x0, y0, x1, y1, corner radius, colour) on a 64 x 64 grid.
SHAPES = [
    (5, 10, 30, 30, 5, BACK),
    (5, 16, 59, 40, 6, BACK),
    (5, 22, 59, 54, 6, FRONT),
]
# The lightning bolt on the front, which tells the program apart from a plain folder.
BOLT = (0x2A, 0x2E, 0x37, 0xFF)
BOLT_POINTS = [(37, 25), (24.5, 39.5), (31.5, 39.5), (27.5, 51.5), (40.5, 36.5), (33.5, 36.5)]
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
OVERSAMPLE = 8


def draw(size):
    big = size * OVERSAMPLE
    f = big / 64
    image = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    pen = ImageDraw.Draw(image)
    for x0, y0, x1, y1, r, colour in SHAPES:
        pen.rounded_rectangle([x0 * f, y0 * f, x1 * f - 1, y1 * f - 1], radius=r * f, fill=colour)
    pen.polygon([(x * f, y * f) for x, y in BOLT_POINTS], fill=BOLT)
    # Scale down with the colours weighted by their opacity, so the edges do not darken.
    return image.convert("RGBa").resize((size, size), Image.LANCZOS).convert("RGBA")


def as_bitmap(image):
    """The classic icon layout: a bottom-up BGRA picture followed by a 1-bit mask."""
    n = image.width
    header = struct.pack("<IiiHHIIiiII", 40, n, 2 * n, 1, 32, 0, 0, 0, 0, 0, 0)
    flipped = image.transpose(Image.FLIP_TOP_BOTTOM)
    pixels = flipped.tobytes("raw", "BGRA")
    row = (n + 31) // 32 * 4
    mask = bytearray()
    alpha = flipped.getchannel("A").tobytes()
    for y in range(n):
        bits = bytearray(row)
        for x in range(n):
            if alpha[y * n + x] == 0:
                bits[x // 8] |= 0x80 >> (x % 8)
        mask += bits
    return header + pixels + bytes(mask)


def as_png(image):
    out = io.BytesIO()
    image.save(out, "PNG", optimize=True)
    return out.getvalue()


def main():
    # Windows expects the 256-pixel picture as PNG and the small ones as bitmaps.
    pictures = [(n, as_png(draw(n)) if n >= 256 else as_bitmap(draw(n))) for n in SIZES]
    directory = struct.pack("<HHH", 0, 1, len(pictures))
    offset = len(directory) + 16 * len(pictures)
    body = b""
    for n, data in pictures:
        directory += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
        body += data
    target = os.path.join(os.path.dirname(os.path.abspath(__file__)), "blitz.ico")
    with open(target, "wb") as f:
        f.write(directory + body)
    print(f"wrote {target}: {len(directory) + len(body)} bytes, sizes {SIZES}")


if __name__ == "__main__":
    main()
