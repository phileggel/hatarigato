"""Hatari session control over the command FIFO.

An Emulator wraps one Hatari process: launch options, debugger commands
(breakpoints, memory pokes, savebin, state save/load), screenshots, and
exact framebuffer capture through the video base registers.
"""

import errno
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from . import screen

# The final chunk of a PNG: a zero-length IEND and its constant CRC. Its
# presence is what says the file is complete rather than merely open.
PNG_END = b"IEND\xae\x42\x60\x82"

# Which Hatari to run: whatever is first on PATH, unless $HATARI names another.
# A machine can carry two builds, and reproducing a capture needs the one that
# took it.
DEFAULT_EXE = os.environ.get("HATARI", "hatari")

# How long `send` waits for something to be reading the fifo before it
# refuses. The open is the only unbounded wait in this file — every read
# below carries a deadline of its own — and opening a fifo for writing
# blocks until a reader arrives, so without a bound an
# emulator that is gone hangs its caller for ever.
#
# Hatari 2.6.1 opens the fifo `O_RDONLY | O_NONBLOCK` and holds it for its whole
# life, so an open answers in microseconds either way. The retry covers a build
# that closes and reopens around each EOF instead.
SEND_TIMEOUT = 2.0

# How long `quit` gives the emulator to go on its own before it is
# terminated, and again before it is killed. Measured on 2.6.1: a healthy
# Hatari exits 0.10s after the debugger's quit, and one stopped at a FATAL
# modal error never does — it is still up 15 seconds later, still holding
# the fifo, having taken the command and ignored it. Five seconds is fifty
# times the healthy exit and well short of noticing a wedged one by hand.
QUIT_TIMEOUT = 5.0


class Emulator:
    def __init__(self, tos, shots_dir, fifo="/tmp/hatarigato-fifo",
                 log="/tmp/hatarigato.log", disk_a=None, harddrive=None,
                 extra=(), exe=None):
        self.exe = exe or DEFAULT_EXE
        self.tos = str(tos)
        self.shots = Path(shots_dir)
        self.fifo = fifo
        self.log = Path(log)
        self.disk_a = disk_a
        self.harddrive = harddrive
        self.extra = list(extra)
        # The running emulator, once `launch` starts one. `quit` is the
        # only thing that ends it, so this is what it has to end.
        self.proc = None

    def resolved(self):
        """The path `exe` actually names, so a log records a build and not
        a word. `hatari` is whatever PATH says today, which is not the same
        answer tomorrow on a machine carrying two."""
        return shutil.which(self.exe) or self.exe

    def version(self):
        """Hatari's own version line, or why it could not be asked."""
        try:
            out = subprocess.run([self.exe, "--version"], capture_output=True,
                                 text=True, timeout=10).stdout
        except (OSError, subprocess.SubprocessError) as e:
            return "version unknown: %s" % e
        line = next((ln for ln in out.splitlines() if ln.strip()), "")
        return line.strip() or "version unknown: no output"

    def launch(self, grab=False, sound=False):
        """`grab` locks the host pointer inside the window, which is the only
        way to play by hand: without it the emulated pointer moves on relative
        SDL events, so a fast movement runs the host cursor out of the window
        and the two stop agreeing. AltGr+m toggles it back off. `sound` turns
        the YM emulation on, for listening sessions; frame verification keeps
        it off.

        The emulator is started in **its own session**, so that it survives
        the script that brought it up for a person to play by hand. Nothing
        here waits for the child: `quit` ends it, and reaps it."""
        self.shots.mkdir(parents=True, exist_ok=True)
        if os.path.exists(self.fifo):
            os.unlink(self.fifo)
        args = [
            self.exe,
            "--tos", self.tos,
            "--machine", "st",
            "--memsize", "1",
            "--fast-boot", "on",
            "--sound", "44100" if sound else "off",
            "--cmd-fifo", self.fifo,
            "--screenshot-dir", str(self.shots),
            "--statusbar", "off",
            "--confirm-quit", "off",
        ]
        if self.disk_a:
            args += ["--disk-a", str(self.disk_a), "--disk-b", ""]
        if self.harddrive:
            args += ["--harddrive", str(self.harddrive)]
        if grab:
            args += ["--grab"]
        args += self.extra
        # Head the log with which build answered, resolved to a path: a
        # disagreeing capture can come from the emulator having changed.
        handle = open(self.log, "w")
        handle.write("; hatari: %s\n; %s\n" % (self.resolved(), self.version()))
        handle.flush()
        self.proc = subprocess.Popen(
            args,
            stdout=handle,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        for _ in range(100):
            if os.path.exists(self.fifo):
                return
            time.sleep(0.1)
        # A launch that failed still started something. Left alone it holds
        # the fifo and outlives the shell that ran the driver, and the next
        # launch meets a machine nobody knows about.
        self._reap()
        raise RuntimeError("hatari did not create the fifo")

    def send(self, *lines):
        """Writes every line in ONE open of the fifo.

        Closing the fifo signals EOF to Hatari, which then reopens it. Two
        opens in quick succession race that reopen: the second write can land
        while the first is still being parsed, and the reader splits a line in
        half — the tail arrives as a command of its own and is rejected with
        "unrecognized hatari command". One open per batch, plus a pause for the
        reader to drain, is what stops it.

        The drain scales with the batch: a flat pause is long enough after one
        line and not after six, and the symptom of getting it wrong is a
        *silent* loss rather than an error — a six-chunk record write followed
        by its one-line count write landed the record and dropped the count.

        Bounded by SEND_TIMEOUT rather than waiting for a reader that may
        never come. One wait remains and is not this one's to bound: a
        reader still holding the fifo but no longer draining it blocks the
        write once 64K of unread commands have queued, which is a wedged
        emulator rather than a departed one, and every read below fails on
        its own deadline long before that many batches are sent."""
        fd = self._fifo_writer()
        # Blocking for the write itself. O_NONBLOCK is how the open reports
        # a departed reader, and a non-blocking write is free to come back
        # short — which drops the tail of a command and is exactly the
        # silent loss described above. A reader is attested present by the
        # open, so what remains is EPIPE if the emulator dies mid-write,
        # and that is an error rather than a wait.
        os.set_blocking(fd, True)
        with os.fdopen(fd, "w") as f:
            f.write("".join(line + "\n" for line in lines))
        time.sleep(0.05 + 0.02 * len(lines))

    def _fifo_writer(self):
        """A write descriptor on the fifo, or a refusal naming the emulator.

        ENXIO is a fifo with no reader, which is what a Hatari that has
        exited or never started leaves behind — the file outlives the
        process. It is also, on a build that reopens rather than holding
        the descriptor, a healthy emulator caught between two batches, so
        it is retried to a deadline instead of refused on sight: refusing
        on sight would trade a hang for a flake, which is worse.
        """
        deadline = time.time() + SEND_TIMEOUT
        while True:
            try:
                return os.open(self.fifo, os.O_WRONLY | os.O_NONBLOCK)
            except OSError as why:
                # Anything else is the caller's to see as itself: ENOENT is
                # a fifo that was never created, and reporting that as an
                # emulator that stopped reading describes the wrong fault.
                if why.errno != errno.ENXIO:
                    raise
                if time.time() >= deadline:
                    # Names the emulator and not the command: the command
                    # is fine, and a driver reporting the command it was on
                    # sends its reader looking at the wrong thing.
                    raise RuntimeError(
                        "nothing has been reading %s for %.1fs — hatari has "
                        "exited, or never opened it"
                        % (self.fifo, SEND_TIMEOUT))
                time.sleep(0.01)

    def debug(self, *cmds):
        self.send(*("hatari-debug " + c for c in cmds))

    def keypress(self, scancode):
        self.send("hatari-event keypress %d" % scancode)

    def insert_disk(self, path, drive="a"):
        self.send("hatari-option --disk-%s %s" % (drive, path))

    # The debugger caps a command at 64 arguments and, past that, answers
    # "too many arguments" and writes NOTHING — a long write looks like it
    # worked and silently did not. Where exactly the cap falls depends on how
    # the command word and address are counted, so writes go out in comfortable
    # 32-byte chunks rather than at the edge of it.
    WRITE_CHUNK = 32

    # How many `w` lines survive one open is not reliably more than one.
    # Seven in a batch landed six; four landed two — and always in silence,
    # so a poked record comes back part old, part new and the capture built
    # on it is quietly wrong. One command per open, each drained, is the
    # only thing that measured clean.
    BATCH_LINES = 1

    def write_chunks(self, *blocks):
        """Several (address, data) pokes, split so none of them is lost.

        A poke that spans more than one command — a record and the count
        beside it — must ALL arrive, or the emulator is left in a state that
        never existed and the capture built on it is quietly wrong."""
        cmds = []
        for address, data in blocks:
            data = list(data)
            cmds += [
                "w $%x %s"
                % (address + at,
                   " ".join("$%02x" % b for b in data[at:at + self.WRITE_CHUNK]))
                for at in range(0, len(data), self.WRITE_CHUNK)
            ]
        for at in range(0, len(cmds), self.BATCH_LINES):
            self.debug(*cmds[at:at + self.BATCH_LINES])

    def write_bytes(self, address, data):
        self.write_chunks((address, data))

    def write_word(self, address, value):
        self.write_bytes(address, [(value >> 8) & 0xFF, value & 0xFF])

    def savebin(self, path, address, length):
        self.debug("savebin %s $%x $%x" % (path, address, length))

    def statesave(self, path):
        self.debug("statesave %s" % path)

    def stateload(self, path):
        self.debug("stateload %s" % path)

    def pc(self):
        """The program counter, read from the debugger's register dump. The
        only reliable way to tell whether a program is really running: probing
        RAM cannot distinguish loaded from executing, and reading the screen
        gives false positives on any frame that happens to match."""
        import re
        import time
        before = self.log.stat().st_size
        self.debug("r")
        for _ in range(40):
            time.sleep(0.1)
            text = self.log.read_text(errors="replace")[before:]
            found = re.findall(r"Next PC:\s*([0-9a-f]+)", text)
            if found:
                return int(found[-1], 16)
        raise RuntimeError("the debugger did not report a PC")

    def running_in(self, start, end):
        return start <= self.pc() < end

    def symbols(self, path, text=None, data=None, bss=None):
        """Load a symbol file so `disasm` and `trace cpu_symbols` name routines.

        Hatari's ASCII symbol format is one `address type name` line per
        symbol, whitespace separated, where T is text (code), D is data and
        B is BSS. Blank lines and lines starting with # are ignored.

            e01034 T random
            e01076 T kbdvbase

        Hatari relocates symbols it reads out of a program binary itself,
        but the addresses in an ASCII file are taken exactly as written
        unless the section offsets are given here. A program at a
        fixed load address needs none
        of them. One that TOS relocates needs at least `text`, and without
        it every symbol lands at the wrong address, silently.

        An offset is an int, or a string for the debugger's own variables:

            emu.symbols("game.sym", text="TEXT", data="DATA", bss="BSS")

        The string form has an ordering constraint. TEXT, DATA and BSS come
        from the *currently loaded* program's basepage and are set only once
        TOS has loaded it, so issuing this before then reads a stale or zero
        offset and puts every symbol somewhere wrong — the same silent
        failure as omitting `text`. `info basepage` is how to confirm. An
        int does not have this problem.

        Hatari takes the three positionally, so they may be dropped from the
        right (text alone, or text and data) but not from the middle.
        """
        given = (("text", text), ("data", data), ("bss", bss))
        last = max((i for i, (_, v) in enumerate(given) if v is not None),
                   default=-1)
        missing = [n for n, v in given[:last + 1] if v is None]
        if missing:
            raise ValueError(
                "Hatari reads the offsets positionally, so %s cannot be "
                "left out while a later one is given" % ", ".join(missing))
        offsets = [v for _, v in given[:last + 1]]
        self.debug("symbols %s%s" % (path, "".join(
            " $%x" % v if isinstance(v, int) else " %s" % v for v in offsets)))

    def trace(self, what):
        """Enable a trace class: cpu_symbols logs every call to a loaded
        symbol, gemdos every OS call (which is how overlay loading shows
        itself), io_all every hardware access. `trace none` stops."""
        self.debug("trace %s" % what)

    def screenshot(self, name):
        """A PNG of the window at `shots/<name>.png`, named by Hatari itself.

        `hatari-shortcut screenshot` is on the 2.6 deprecation list and
        cannot say where the file went: it writes `grabNNNN.png` into the
        screenshot directory, so finding it means diffing a glob before and
        after and renaming whatever is new, and anything else writing a
        `grab*.png` in that window wins the race. `hatari-debug screenshot
        <path>` names the file, which removes the race rather than
        narrowing it.

        The path is unchanged for a caller, but this **needs Hatari 2.3.0**
        (2020-11-28), where the debugger gained `screenshot`. Verified on
        2.4.1 and 2.6.1; below 2.3.0 the command is unrecognised and the
        poll below times out blaming the emulator for a version problem.
        """
        target = self.shots / (name + ".png")
        if target.exists():
            # Before, not after: the poll cannot tell a fresh capture from
            # last one still lying there, and would hand back a stale
            # frame as evidence.
            target.unlink()
        # The debugger splits its command line on whitespace, so it rejects
        # a path with a space outright. Spool through a name that has none
        # rather than lose screenshots taken under such a path.
        spool = None
        if " " in str(target):
            spool = Path(tempfile.gettempdir()) / ("hatarigato-shot-%d.png"
                                                   % os.getpid())
        self.debug("screenshot %s" % (spool or target))
        for _ in range(50):
            # The name appears when Hatari opens the file and the size is
            # nonzero well before it is finished, so wait for the chunk
            # that only exists once the PNG is complete.
            written = spool or target
            if written.exists() and written.read_bytes()[-8:] == PNG_END:
                if spool:
                    os.replace(spool, target)
                return target
            time.sleep(0.1)
        raise RuntimeError("no screenshot appeared at %s" % (spool or target))

    @staticmethod
    def base_of(regs):
        """The screen base from a $FF8200 dump.

        The one place that decodes it: the guard in `_assemble` recomputes
        the base through this too.

        $FF8201 high, $FF8203 mid. NOT byte 5 — that is $FF8205, the video
        address *counter*, which tracks the beam and shifts the base by its
        high byte on any screen above 64K. The STE's base-low is byte 13
        ($FF820D), deliberately unread: no ST needs it and no STE capture
        has been measured.
        """
        return (regs[1] << 16) | (regs[3] << 8)

    def _debugger_dir(self):
        """A directory safe to name in a debugger command.

        The debugger splits its command line on whitespace and rejects a
        path with a space, so a directory that has one is spooled around.
        """
        if " " not in str(self.shots):
            self.shots.mkdir(parents=True, exist_ok=True)
            return self.shots
        spool = Path(tempfile.gettempdir()) / ("hatarigato-cap-%d" % os.getpid())
        spool.mkdir(parents=True, exist_ok=True)
        return spool

    def _video_base(self):
        """Where the bitmap is, read before a capture can name it.

        Not atomic — but every capture re-reads the registers inside its
        own stopped window, so a base that moved is detected rather than
        silently producing a frame from the wrong buffer.
        """
        probe = self._debugger_dir() / ".video-regs.bin"
        probe.unlink(missing_ok=True)
        self.savebin(probe, 0xFF8200, 0x10)
        for _ in range(50):
            if probe.exists() and probe.stat().st_size >= 0x10:
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("could not read the video base registers")
        regs = probe.read_bytes()
        return self.base_of(regs)

    SIZES = {"regs.bin": 0x10, "frame.bin": 0x7D00, "pal.bin": 0x22}
    # The shifter mode byte, at the far end of the palette dump: the
    # palette is $FF8240..$FF825F and $FF8260 is the next byte after it,
    # so two extra bytes carry it and `planar_to_indexed` reads only the
    # sixteen words in front.
    MODE = 0x20
    MODES = {0: "low", 1: "medium", 2: "high"}

    def _arm(self, out_name, base, condition):
        """A breakpoint that captures a whole frame while stopped.

        `:trace :file` runs the file's commands on hit and continues
        WITHOUT entering the debugger, so it needs no terminal — and the
        machine is stopped for the whole file. Measured delta across the
        32000-byte dump is zero ticks, against 97 for the same three
        reads sent down the fifo.
        """
        stamp = self._debugger_dir() / (out_name + ".parts")
        stamp.mkdir(parents=True, exist_ok=True)
        want = {n: stamp / n for n in ("regs.bin", "frame.bin", "pal.bin")}
        for q in want.values():
            q.unlink(missing_ok=True)
        cmds = stamp / "capture.txt"
        cmds.write_text(
            "savebin %s $ff8200 $10\n" % want["regs.bin"]
            + "savebin %s $%x $7d00\n" % (want["frame.bin"], base)
            + "savebin %s $ff8240 $22\n" % want["pal.bin"]
            + "c\n")
        self.debug("b %s :once :trace :file %s" % (condition, cmds))
        return want

    def _await(self, want, condition, timeout):
        deadline = time.time() + timeout
        while time.time() < deadline:
            # Size, not existence: the name appears when Hatari opens the
            # file, and a short frame.bin raises IndexError out of
            # planar_to_indexed with nothing naming the cause.
            if all(q.exists() and q.stat().st_size >= self.SIZES[n]
                   for n, q in want.items()):
                return
            time.sleep(0.1)
        # No version in this message: every debugger feature `_arm` sends
        # is older than the newest option `launch` passes, so a build that
        # got this far has all of them and a timeout is never a version.
        raise RuntimeError(
            "no capture after %.0fs — condition %r never matched, or the "
            "breakpoint never fired. A VBL already gone past never matches: "
            "ask for a later one." % (timeout, condition))

    def _assemble(self, want, out_name, base):
        shot = want["regs.bin"].read_bytes()
        taken = self.base_of(shot)
        if taken != base:
            raise RuntimeError(
                "the video base moved between planning the capture and "
                "taking it ($%06X -> $%06X), so the bitmap is from the "
                "wrong buffer. Retry, or pin the moment with at=."
                % (base, taken))
        pal = want["pal.bin"].read_bytes()
        # `screen.py` converts four interleaved bitplanes at 320x200, and
        # nothing downstream can tell that from two planes or one: a
        # medium-res or mono screen yields 64000 plausible indices.
        mode = pal[self.MODE] & 3
        if mode != 0:
            raise RuntimeError(
                "the machine is in %s resolution ($FF8260 = %d) and this "
                "reads four bitplanes at 320x200, so the frame would be "
                "64000 indices of nothing. Capture a low-resolution screen."
                % (self.MODES.get(mode, "an unknown"), mode))
        pixels, palette = screen.planar_to_indexed(
            want["frame.bin"].read_bytes(), pal)
        raw = self.shots / (out_name + ".idx")
        screen.write_idx(raw, pixels, palette)
        return raw

    def grab_frame(self, out_name, at=None, timeout=20.0):
        """An indexed frame, all of it taken at one instant.

        One breakpoint, three reads, one instant. Sending three separate
        `savebin`s down the fifo does not work: the machine does not stop
        for a fifo command, so the reads land up
        to 97 ticks apart, about 24 frames at 50 Hz. On a screen that holds
        still every read returns the same thing, which is what makes the
        defect invisible; on a moving screen the result is a frame that
        never existed.

        So the reads are handed to a breakpoint instead. `:trace :file`
        runs a command file on hit and continues *without* entering the
        debugger, so it needs no terminal, and the machine is stopped for
        the whole file: measured delta across the 32000-byte dump is zero
        ticks, against 97 over the fifo.

        `at` is the breakpoint condition and so decides *when*:

            emu.grab_frame("title")                  atomic, but unpinned
            emu.grab_frame("title", at="VBL = 900")  a chosen frame
            emu.grab_frame("f", at="VBL = 900 && LineCycles = 5")
        """
        base = self._video_base()
        condition = at or "pc > 0"
        want = self._arm(out_name, base, condition)
        self._await(want, condition, timeout)
        return self._assemble(want, out_name, base)

    def grab_sequence(self, out_name, vbls, timeout=30.0):
        """One exact frame per VBL, as `<out_name>-<vbl>.idx`.

        Every breakpoint is armed **before any of them fires**, which is
        the only way consecutive frames work: arming one costs about half
        a second, and the machine runs 25 VBLs in that time, so a capture
        loop that armed them one at a time would ask for frames that had
        already gone past. The emulator then walks through them in order.

        An animation is capturable this way, but know what it is: not a
        recording. Each frame is exact indices, atomic, and labelled with
        the VBL that produced it — which is what a diff needs and a
        recording cannot give, because Hatari's AVI frames are 832x552
        with borders rather than the 320x200 indexed contract.

        So: the AVI recorder to *watch* a sequence and find where it
        diverges, this to pin those moments and compare them.

            emu.grab_sequence("walk", range(900, 910))

        Every VBL must still be ahead of the emulator.
        """
        vbls = list(vbls)
        base = self._video_base()
        armed = [(vbl, "%s-%06d" % (out_name, vbl)) for vbl in vbls]
        pending = [(vbl, name, self._arm(name, base, "VBL = %d" % vbl))
                   for vbl, name in armed]
        out = []
        for vbl, name, want in pending:
            self._await(want, "VBL = %d" % vbl, timeout)
            out.append((vbl, self._assemble(want, name, base)))
        return out

    def quit(self):
        """Ask the emulator to exit, then make sure it did.

        Asking is not enough on its own. A Hatari stopped at a modal error
        — the shape a bad ROM or a missing disk takes — accepts the command
        off the fifo and goes on running, so a fire-and-forget quit leaves
        a machine holding the fifo that only `pkill` ends.
        """
        # `hatari-shortcut quit` is deprecated in 2.6; the debugger form
        # works on 2.4.1 too and takes an optional exit value.
        try:
            self.debug("quit")
        except (RuntimeError, OSError):
            # Nothing is reading the fifo, or there is no fifo to read.
            # Either way there is nothing to ask, which is this method's
            # own goal already met — or a process that stopped reading and
            # is still there to be reaped. `send` is right to raise both
            # at every other caller; here they are the answer.
            pass
        self._reap()

    def _reap(self):
        """End the process `launch` started, and wait until it has ended.

        Nothing where this Emulator did not start one: an object that never
        launched has nothing to answer for, and neither does one whose
        emulator has already been reaped.
        """
        if self.proc is None:
            return
        try:
            self.proc.wait(timeout=QUIT_TIMEOUT)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=QUIT_TIMEOUT)
            except subprocess.TimeoutExpired:
                # SIGTERM refused too. Nothing below this is negotiable,
                # and a wait with no timeout is safe against SIGKILL.
                self.proc.kill()
                self.proc.wait()
        self.proc = None
