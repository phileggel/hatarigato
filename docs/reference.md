# Reference

What each tool does, how a script is run without an agent, and what an answer is worth. The
[README](../README.md) says what hatarigato is and how to install it.

## Tools

The machine is running or frozen. It is frozen to be read, changed or run for a counted
time. A key or the mouse is given to a frozen machine, which has it at an exact frame, or to a
running one.

### Session

| Tool | What it does |
|---|---|
| `start` | start an ST, a Mega ST, an STE, a Mega STE, a TT or a Falcon with a ROM image, a memory size, a floppy image, [a folder as hard drive](#a-folder-as-hard-drive) and one of their programs, with its window or hidden |
| `stop` | end the session |
| `freeze`, `resume` | stop the machine between two instructions, and let it go on |
| `fast_forward` | run some ten times faster than real time, or at the machine's own speed again |
| `insert_floppy` | change the floppy; the image file is never changed |
| `script` | make many of these calls in one, from a Lua script, given as a text or as a file: [its functions and its limits](lua.md) |

### Machine

| Tool | What it does |
|---|---|
| `run_until` | run to a condition, such as an address reached or a value in memory, or for a number of frames |
| `read_memory`, `write_memory` | read the RAM or the ROM, to the answer or to a file; write the RAM |
| `registers`, `write_registers` | read the registers of the processor; write some of them |
| `hardware` | read how the video, the palette, the interrupts and the timers are set (ST and Mega ST) |
| `press_key` | press a key, for a number of frames |
| `move_mouse` | move the mouse by so many pixels |
| `point_mouse` | bring a program's pointer to a position, read where the program keeps it |
| `mouse_button` | click, double click, press or release a button |

### What a program does over a number of frames

| Tool | What it does |
|---|---|
| `capture_code` | keep which code ran in a part of the memory, and so which did not (not on a TT or a Falcon) |
| `load_symbols` | load the names of a program's routines, for `run_until`, `capture_calls` and `capture_changes` |
| `capture_calls` | keep each start of a named routine, frame by frame |
| `capture_changes` | keep each change of a value in memory: the frame, the instruction, the value before and after |
| `capture_sound` | keep each write to the sound chip, frame by frame |
| `capture_frames` | keep each picture that the screen shows, and how long it lasts (low resolution, ST and Mega ST) |

### State and screen

| Tool | What it does |
|---|---|
| `save_state`, `load_state` | keep the whole machine in a file, floppy included, and go back to it, in a later session too |
| `import_state` | go on from a state that Hatari saved by itself, outside this server: [what is checked](#a-state-that-hatari-saved-by-itself) |
| `capture` | keep the screen as an exact PNG, rebuilt from the video memory (low resolution, ST and Mega ST) |

An answer is a fact, in a fixed form: what was read or done, and the same bytes for the
same call on the same frozen machine. What cannot be established is refused, with the
reason.

## What a result proves

A finding made by hand with the tools cannot be rerun, so it is not evidence. What is worth
keeping ends as a script or a test in the project that needed it.

A Lua script given to `script` can be kept and run again. From the same saved state it
proves what the machine does from there, with that ROM image and that version of Hatari.
From a new boot it proves less: two boots do not run alike, so its result can differ. The
same holds from a saved state while the machine uses the floppy drive, and for a script that
gives a key or the mouse to a running machine, which has it at a moment that the clock of the
computer sets. Given to a frozen machine, they are [the same each
time](lua.md#to-get-the-same-result-again). The state is a file beside the script: without it, the script alone replays
nothing.

## A folder as hard drive

`start` takes a folder, which the machine has as its drive C, with a floppy or without one. A
folder that holds only folders named by a letter, from C on, hidden files aside, is as many drives.
The machine works on a copy, of 512 MiB at most: what it writes is lost when the session ends, and the folder that
was given never changes. A folder that cannot be copied whole is refused before the machine
starts, and so is one where two names are the same once cut to the 8 and 3 characters of the ST.
A ROM older than TOS 1.04 is refused too: Hatari's folders do not work well with it.

A state keeps a sum of the files of the drive, and not the files. `load_state` refuses a state when
the files are no longer those that it was saved with: when the machine has written to the drive
since, or, in another session, when the folder is not what it was. `save_state` is refused
while the machine has a file open that it deleted or renamed since.

One thing is not brought back: a program that was reading the list of a folder, between `Fsfirst`
and `Fsnext`, finds the list at its end once the state is loaded. Hatari does not keep it.

`import_state` takes no state with a hard drive.

## A state that Hatari saved by itself

A state reached by hand, in a Hatari that this server did not start, is not lost. Start a session
with the same machine, memory size and ROM image, freeze it, and give the file to `import_state`.
Then `save_state` makes of it a state like any other.

What is checked: the version of Hatari, the machine, the memory size, the processor, the ROM and
the checksum of the file. A state with a hard drive or a cartridge is refused, since their content
is not in it, and so is one with an extended VDI resolution, whose screen this server cannot read.

What is not established: how the machine came there, whether a key or a button was down, whether
its floppies were write-protected, and the options of Hatari that a state does not hold. The settings that it does hold, such as the monitor
or the blitter, are now those of the machine, and the answer lists those that the session had
otherwise. A result found from such a state holds for that state, and not for a machine that was
started here.

## Keep a script and run it

A scenario kept as a Lua file runs again by one command, with no agent and no MCP client:

    hatarigato run --tos etos192us.img --floppy disk.st --window false scenario.lua 400

It starts the machine, runs the script, writes what it returns to the standard output as one
line of JSON, and stops the machine. The exit code is 0 when the script ends well. When it is
refused, stopped or fails, the exit code is another one, and the reason is on the standard
error. When Hatari falls after the last call of the script, what it returned is written, and the
exit code is not 0. Interrupted, the command takes Hatari with it.

The machine is set as `start` sets it, with the same defaults: `--tos`, which is needed,
`--floppy`, `--hard-drive`, `--program`, `--machine`, `--memory-kib` and `--window`. The name of the script
comes after them, and what follows it is given to the script:
[lua.md](lua.md#values-given-to-a-script) says how it reads it.

The machine has just started when the script begins, and it is running. So a kept script
often begins with `freeze()`, then `load_state` for a state that is kept beside it. A file
that it writes must not be there yet: a new run needs those of the last one moved away.

In an open session, the tool `script` takes the path of the same file, and `values`.

## The display and Hatari

Hatari is taken from the `PATH`, or from the file that `$HATARI` names.

The mouse tools need Hatari's window shown, on an X display. A Wayland desktop has one
through XWayland. The display can be a virtual one, such as Xvfb: `xvfb-run -a hatarigato`
starts the server on it, and no window opens on the screen. `move_mouse` and `point_mouse`
work in low and medium resolution, and not on a TT or a Falcon.
