# hatarigato

An MCP server that keeps one [Hatari](https://www.hatari-emu.org/) session open, so an
agent can ask an Atari ST many questions for the price of one boot.

## What it is for

Exploring. A script that boots Hatari, asks one thing and quits pays the boot every time.
Here the machine stays up: freeze it, read it, change it, let it run, ask again.

A finding made by hand through it cannot be rerun, so it is not evidence. What is worth
keeping ends as a script or a test in the project that needed it.

A Lua script given to `script` can be kept and run again. From the same saved state it
proves what the machine does from there, with that ROM image and that version of Hatari.
From a new boot it proves less: two boots do not run alike, so its result can differ. The
same holds from a saved state while the machine uses the floppy drive, and for a script that
uses the keys or the mouse: they reach the running machine at a moment that the clock of the
computer sets. The state is a file beside the script: without it, the script alone replays
nothing.

## Tools

The machine is running or frozen. It is frozen to be read, changed or run for a counted
time, and running to be given a key or the mouse.

### Session

| Tool | What it does |
|---|---|
| `start` | start an ST, a Mega ST, an STE, a Mega STE, a TT or a Falcon with a ROM image, a memory size, a floppy image and one of its programs, with its window or hidden |
| `stop` | end the session |
| `freeze`, `resume` | stop the machine between two instructions, and let it go on |
| `fast_forward` | run some ten times faster than real time, or at the machine's own speed again |
| `insert_floppy` | change the floppy; the image file is never changed |
| `script` | make many of these calls in one, from a Lua script, given as a text or as a file: [its functions and its limits](docs/lua.md) |

### Machine

| Tool | What it does |
|---|---|
| `run_until` | run to a condition, such as an address reached or a value in memory, or for a number of frames |
| `read_memory`, `write_memory` | read the RAM or the ROM, to the answer or to a file; write the RAM |
| `registers`, `write_registers` | read the registers of the processor; write some of them |
| `hardware` | read how the video, the palette, the interrupts and the timers are set (ST and Mega ST) |
| `press_key` | press a key |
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
| `capture` | keep the screen as an exact PNG, rebuilt from the video memory (low resolution, ST and Mega ST) |

It knows Hatari and the Atari ST, and no game.

An answer is a fact, in a fixed form: what was read or done, and the same bytes for the
same call on the same frozen machine. What cannot be established is refused, with the
reason.

## Keep a script and run it

A scenario kept as a Lua file runs again by one command, with no agent and no MCP client:

    hatarigato run --tos etos192us.img --floppy disk.st --window false scenario.lua 400

It starts the machine, runs the script, writes what it returns to the standard output as one
line of JSON, and stops the machine. The exit code is 0 when the script ends well. When it is
refused, stopped or fails, the exit code is another one, and the reason is on the standard
error. When Hatari falls after the last call of the script, what it returned is written, and the
exit code is not 0. Interrupted, the command takes Hatari with it.

The machine is set as `start` sets it, with the same defaults: `--tos`, which is needed,
`--floppy`, `--program`, `--machine`, `--memory-kib` and `--window`. The name of the script
comes after them, and what follows it is given to the script:
[docs/lua.md](docs/lua.md#values-given-to-a-script) says how it reads it.

The machine has just started when the script begins, and it is running. So a kept script
often begins with `freeze()`, then `load_state` for a state that is kept beside it. A file
that it writes must not be there yet: a new run needs those of the last one moved away.

In an open session, the tool `script` takes the path of the same file, and `values`.

## Requirements

Linux on x86-64, and [Hatari](https://www.hatari-emu.org/) 2.6.1 or later, on the `PATH`
or named by `$HATARI`.

The mouse tools need Hatari's window shown, on an X display. A Wayland desktop has one
through XWayland.

A ROM image is needed too: [EmuTOS](https://emutos.sourceforge.io/) is free.

## Install

It is one program, written in Rust on the official MCP SDK, with nothing else to install.
Take `hatarigato` from the [releases](https://github.com/phileggel/hatarigato/releases), or
build a version from source, which takes a C compiler for Lua:

    cargo install --git https://github.com/phileggel/hatarigato --tag <version>

Then name it to the agent. For Claude Code:

    claude mcp add hatarigato -- /path/to/hatarigato

## See also

[ShirazMCP](https://github.com/shazz/ShirazMCP) (MIT) also drives Hatari for an agent, in
Rust, with a wider scope.

## Licence

[MIT](LICENSE). Hatari is a separate program under the GPL, version 2 or later. It is
neither included nor linked here: this project starts it and talks to it.
