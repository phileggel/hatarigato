"""The driver, with no emulator: command strings, and refusals."""

import os
import tempfile
import threading
import time
import unittest
from pathlib import Path

from hatarigato import hatari


class Recorder(hatari.Emulator):
    """Records what goes down the fifo."""

    def __init__(self):
        super().__init__()
        self.sent = []

    def send(self, *lines):
        self.sent.extend(lines)


class Case(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.tmp = Path(held.name)


class TestCommands(Case):
    def setUp(self):
        super().setUp()
        self.emu = Recorder()

    def test_symbols_offsets_are_positional(self):
        self.emu.symbols("a.sym", text=0x11E00)
        self.assertEqual(self.emu.sent[-1], "hatari-debug symbols a.sym $11e00")
        self.emu.symbols("a.sym", text="TEXT", data="DATA", bss="BSS")
        self.assertEqual(self.emu.sent[-1],
                         "hatari-debug symbols a.sym TEXT DATA BSS")
        with self.assertRaisesRegex(ValueError, "text, data"):
            self.emu.symbols("a.sym", bss=1)


class TestFifo(Case):
    def emulator(self):
        fifo = self.tmp / "fifo"
        os.mkfifo(fifo)
        return hatari.Emulator(fifo=str(fifo))

    def in_thread(self, work):
        thread = threading.Thread(target=work, daemon=True)
        thread.start()
        return thread

    def test_no_reader_is_refused_and_not_waited_for(self):
        emu, said = self.emulator(), []

        def attempt():
            try:
                emu.send("hatari-debug r")
            except RuntimeError as why:
                said.append(str(why))

        thread = self.in_thread(attempt)
        thread.join(hatari.SEND_TIMEOUT * 5)
        self.assertFalse(thread.is_alive())
        self.assertIn("exited", said[0])

    def test_reader_that_reopens_is_waited_for(self):
        emu, got = self.emulator(), []

        def reader():
            for pause in (0.3, 0):
                got.append(Path(emu.fifo).read_text())
                time.sleep(pause)

        thread = self.in_thread(reader)
        emu.send("first")
        emu.send("second")
        thread.join(10)
        self.assertEqual(got, ["first\n", "second\n"])

    def test_batch_larger_than_the_pipe_arrives_whole(self):
        emu, got = self.emulator(), []

        def reader():
            with open(emu.fifo) as f:
                time.sleep(0.5)
                got.append(f.read())

        thread = self.in_thread(reader)
        lines = ["x" * 100000, "y" * 100000]
        emu.send(*lines)
        thread.join(10)
        self.assertEqual(got, ["\n".join(lines) + "\n"])


if __name__ == "__main__":
    unittest.main()
