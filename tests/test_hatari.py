"""The driver, with no emulator: command strings, refusals and process ends."""

import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

from hatarigato import hatari

PNG = b"\x89PNG\r\n\x1a\n" + bytes(8) + hatari.PNG_END


class Recorder(hatari.Emulator):
    """Records what goes down the fifo, and writes the files it names."""

    def __init__(self, tmp):
        super().__init__(tos="/none.img", shots_dir=tmp / "shots")
        self.shots.mkdir(parents=True, exist_ok=True)
        self.sent = []
        self.writes = True
        self.armed_at_first_wait = None

    def _await(self, want, condition, timeout):
        if self.armed_at_first_wait is None:
            self.armed_at_first_wait = sum(" :file " in s for s in self.sent)
        return super()._await(want, condition, timeout)

    def send(self, *lines):
        self.sent.extend(lines)
        for line in lines if self.writes else ():
            if line.startswith("hatari-debug screenshot "):
                Path(line.split(" ", 2)[2]).write_bytes(PNG)
            if line.startswith("hatari-debug savebin "):
                self.dump(line.split(" ", 1)[1])
            if " :file " in line:
                recipe = Path(line.split(" :file ", 1)[1]).read_text()
                for cmd in recipe.splitlines():
                    if cmd.startswith("savebin"):
                        self.dump(cmd)

    def dump(self, cmd):
        _, path, _, length = cmd.split()
        Path(path).write_bytes(bytes(int(length.lstrip("$"), 16)))


class Case(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.tmp = Path(held.name)


class TestCommands(Case):
    def setUp(self):
        super().setUp()
        self.emu = Recorder(self.tmp)

    def test_symbols_offsets_are_positional(self):
        self.emu.symbols("a.sym", text=0x11E00)
        self.assertEqual(self.emu.sent[-1], "hatari-debug symbols a.sym $11e00")
        self.emu.symbols("a.sym", text="TEXT", data="DATA", bss="BSS")
        self.assertEqual(self.emu.sent[-1],
                         "hatari-debug symbols a.sym TEXT DATA BSS")
        with self.assertRaisesRegex(ValueError, "text, data"):
            self.emu.symbols("a.sym", bss=1)

    def test_long_write_is_split_and_whole(self):
        data = bytes(range(70))
        self.emu.write_bytes(0x1000, data)
        got = {}
        for line in self.emu.sent:
            _, _, address, *values = line.split()
            self.assertLessEqual(len(values), 32)
            for at, v in enumerate(values):
                got[int(address[1:], 16) + at] = int(v[1:], 16)
        self.assertEqual(got, {0x1000 + i: b for i, b in enumerate(data)})

    def test_screenshot_never_returns_a_stale_file(self):
        old = self.emu.shots / "f.png"
        old.write_bytes(PNG)
        self.emu.writes = False
        with mock.patch.object(hatari.time, "sleep"):
            with self.assertRaises(RuntimeError):
                self.emu.screenshot("f")
        self.assertFalse(old.exists())

    def test_screenshot_waits_for_the_whole_file(self):
        self.emu.writes = False
        target = self.emu.shots / "f.png"
        steps = iter([PNG[:-4], PNG[:-4], PNG])
        with mock.patch.object(hatari.time, "sleep",
                               lambda _: target.write_bytes(next(steps))):
            self.assertEqual(self.emu.screenshot("f").read_bytes(), PNG)

    def test_path_with_a_space_is_spooled(self):
        self.emu.shots = self.tmp / "with space"
        self.emu.shots.mkdir()
        self.assertTrue(self.emu.screenshot("f").exists())
        self.assertNotIn(" ", self.emu.sent[-1].split(" ", 2)[2])
        self.assertNotIn(" ", str(self.emu._debugger_dir()))


class TestCapture(Case):
    BASE = 0x0F8000
    # $FF8205 and $FF8207 are the beam's counter, and not the base.
    REGS = bytes([0, 0x0F, 0, 0x80, 0, 0x0F, 0, 0x42] + [0] * 8)

    def parts(self, emu, regs=REGS, mode=0):
        want = emu._arm("cap", self.BASE, "VBL = 900")
        want["regs.bin"].write_bytes(regs)
        want["pal.bin"].write_bytes(bytes(32) + bytes([mode, 0]))
        return want

    def test_one_breakpoint_reads_everything(self):
        emu = Recorder(self.tmp)
        emu._arm("cap", self.BASE, "VBL = 900")
        self.assertIn("b VBL = 900 :once :trace :file ", emu.sent[-1])
        recipe = Path(emu.sent[-1].split(" :file ", 1)[1]).read_text()
        self.assertEqual(recipe.count("savebin"), 3)
        self.assertIn("$ff8240 $22", recipe)
        self.assertTrue(recipe.endswith("\nc\n"))

    def test_base_ignores_the_video_counter(self):
        emu = Recorder(self.tmp)
        self.assertTrue(emu._assemble(self.parts(emu), "f", self.BASE).exists())

    def test_moved_base_is_refused(self):
        emu = Recorder(self.tmp)
        with self.assertRaisesRegex(RuntimeError, "wrong buffer"):
            emu._assemble(self.parts(emu, bytes(16)), "f", self.BASE)

    def test_only_low_resolution_is_converted(self):
        emu = Recorder(self.tmp)
        for mode in (1, 2, 3):
            with self.assertRaisesRegex(RuntimeError, "resolution"):
                emu._assemble(self.parts(emu, mode=mode), "f", self.BASE)
        # Only bits 0 and 1 are the mode.
        emu._assemble(self.parts(emu, mode=0xFC), "f", self.BASE)

    def test_sequence_arms_all_before_waiting(self):
        emu = Recorder(self.tmp)
        frames = emu.grab_sequence("s", (900, 901, 902))
        self.assertEqual([v for v, _ in frames], [900, 901, 902])
        self.assertEqual(emu.armed_at_first_wait, 3)


class TestFifo(Case):
    def emulator(self):
        fifo = self.tmp / "fifo"
        os.mkfifo(fifo)
        return hatari.Emulator("/none.img", self.tmp, fifo=str(fifo),
                               log=str(self.tmp / "log"))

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


class TestProcess(Case):
    """`launch` and `quit` over a real child that ignores SIGTERM."""

    def launched(self, fifo=True):
        real, started = subprocess.Popen, []

        def popen(args, **kw):
            if "--cmd-fifo" not in args:
                return real(args, **kw)
            if fifo:
                os.mkfifo(args[args.index("--cmd-fifo") + 1])
            child = real([sys.executable, "-c",
                          "import signal, time\n"
                          "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                          "print('up', flush=True)\ntime.sleep(60)"], **kw)
            self.addCleanup(child.wait)
            self.addCleanup(child.kill)
            started.append(child)
            return child

        for name, value in (("SEND_TIMEOUT", 0.1), ("QUIT_TIMEOUT", 0.5)):
            patch = mock.patch.object(hatari, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        emu = hatari.Emulator("/none.img", self.tmp / "shots", exe="/none/hatari",
                              fifo=str(self.tmp / "fifo"),
                              log=str(self.tmp / "log"))
        with mock.patch.object(subprocess, "Popen", popen):
            try:
                emu.launch()
            except RuntimeError as why:
                return emu, started[0], str(why)
        deadline = time.time() + 10
        while "up" not in emu.log.read_text().split() and time.time() < deadline:
            time.sleep(0.05)
        return emu, started[0], None

    def test_quit_ends_a_process_that_ignores_it(self):
        emu, child, why = self.launched()
        self.assertIsNone(why)
        self.assertIsNone(child.poll())
        self.assertIn("/none/hatari", emu.log.read_text())
        emu.quit()
        self.assertEqual(child.returncode, -9)

    def test_failed_launch_leaves_nothing(self):
        with mock.patch.object(hatari.time, "sleep"):
            _, child, why = self.launched(fifo=False)
        self.assertIn("fifo", why)
        self.assertIsNotNone(child.returncode)

    def test_quit_without_launch(self):
        hatari.Emulator("/none.img", self.tmp, fifo=str(self.tmp / "no")).quit()


if __name__ == "__main__":
    unittest.main()
