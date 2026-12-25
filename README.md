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

| Group | Tools |
|---|---|
| Session | start, with a floppy image and one of its programs; change the floppy; stop; freeze; resume; run faster than real time, or not; a Lua script that does many of these calls in one |
| Machine | read and write memory; registers; how the hardware is set, on an ST or a Mega ST; run to a breakpoint; press a key; move the mouse and press its buttons; keep each write to the sound chip, frame by frame; keep which code ran, and so which did not; load the names of a program's routines, and keep each start of one |
| State | save; load |
| Screen | an exact capture, rebuilt from video memory, or one of each picture that successive frames show, in low resolution on an ST or a Mega ST |

It knows Hatari and the Atari ST, and no game.

An answer is a fact, in a fixed form: what was read or done, and the same bytes for the
same call on the same frozen machine. What cannot be established is refused, with the
reason.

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
