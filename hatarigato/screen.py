"""ST low-res screen conversion.

The `.idx` frame format: 64000 palette indices (320x200) followed by 16 RGB
triplets with 3-bit channels.
"""

import struct
import zlib
from pathlib import Path

W, H = 320, 200


def planar_to_indexed(frame, palette_regs):
    """Four interleaved bitplanes to indices, plus the palette words."""
    palette = [((palette_regs[i * 2] << 8) | palette_regs[i * 2 + 1]) & 0x777
               for i in range(16)]
    pixels = bytearray(W * H)
    for row in range(H):
        for group in range(20):
            o = row * 160 + group * 8
            words = [(frame[o + p * 2] << 8) | frame[o + p * 2 + 1]
                     for p in range(4)]
            for bit in range(16):
                v = 0
                for p in range(4):
                    v |= ((words[p] >> (15 - bit)) & 1) << p
                pixels[row * W + group * 16 + bit] = v
    return bytes(pixels), palette


def write_idx(path, pixels, palette):
    Path(path).write_bytes(bytes(pixels) + bytes(
        b for p in palette for b in ((p >> 8) & 7, (p >> 4) & 7, p & 7)))


def load_idx(path):
    data = Path(path).read_bytes()
    return data[: W * H], data[W * H : W * H + 48]


def write_png(path, rgb_rows):
    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data))

    raw = b"".join(b"\x00" + row for row in rgb_rows)
    Path(path).write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


def idx_to_png(idx_path, png_path):
    pixels, pal = load_idx(idx_path)
    rows = []
    for y in range(H):
        row = bytearray()
        for x in range(W):
            p = pixels[y * W + x] * 3
            row += bytes((pal[p] * 255 // 7, pal[p + 1] * 255 // 7,
                          pal[p + 2] * 255 // 7))
        rows.append(bytes(row))
    write_png(png_path, rows)
