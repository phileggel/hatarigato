"""The driver against a real Hatari. Skipped unless $TOS names a ROM image.

    TOS=/path/to/etos192us.img xvfb-run -a python3 -m unittest tests.test_live
"""

import os
import tempfile
import time
import unittest
from pathlib import Path

from hatarigato import hatari, screen

TOS = os.environ.get("TOS")


@unittest.skipUnless(TOS, "needs a ROM image in $TOS")
class TestLive(unittest.TestCase):
    def test_boot_poke_capture_quit(self):
        with tempfile.TemporaryDirectory() as held:
            tmp = Path(held)
            emu = hatari.Emulator(TOS, tmp / "shots", fifo=str(tmp / "fifo"),
                                  log=str(tmp / "log"))
            emu.launch()
            self.addCleanup(emu.quit)
            time.sleep(5)
            self.assertGreater(emu.pc(), 0)

            data = bytes(range(70))
            emu.write_bytes(0x70000, data)
            out = tmp / "ram.bin"
            emu.savebin(out, 0x70000, len(data))
            deadline = time.time() + 5
            while time.time() < deadline and not (
                    out.exists() and out.stat().st_size == len(data)):
                time.sleep(0.1)
            self.assertEqual(out.read_bytes(), data)

            pixels, _ = screen.load_idx(emu.grab_frame("desktop"))
            self.assertEqual(len(pixels), 64000)
            self.assertGreater(len(set(pixels)), 1, "the frame is blank")

            child = emu.proc
            emu.quit()
            self.assertEqual(child.returncode, 0)


if __name__ == "__main__":
    unittest.main()
