"""Planar video memory to indices, and to a PNG."""

import tempfile
import unittest
from pathlib import Path

from hatarigato import screen


class TestScreen(unittest.TestCase):
    def test_planar_to_idx_to_png(self):
        # One plane alone, so that reversed plane weights give another index.
        frame = bytearray(160 * screen.H)
        frame[1 * 2] = 0x80
        regs = bytearray(32)
        regs[4:6] = b"\x07\x77"
        pixels, palette = screen.planar_to_indexed(frame, regs)
        self.assertEqual((pixels[0], pixels[1]), (2, 0))
        self.assertEqual(palette[2], 0x777)
        with tempfile.TemporaryDirectory() as held:
            idx, png = Path(held) / "f.idx", Path(held) / "f.png"
            screen.write_idx(idx, pixels, palette)
            back, pal = screen.load_idx(idx)
            self.assertEqual(back, pixels)
            self.assertEqual(pal[6:9], b"\x07\x07\x07")
            screen.idx_to_png(idx, png)
            self.assertTrue(png.read_bytes().startswith(b"\x89PNG\r\n\x1a\n"))


if __name__ == "__main__":
    unittest.main()
