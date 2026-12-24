# hatarigato

An MCP server that keeps one [Hatari](https://www.hatari-emu.org/) session open, so an
agent can ask an Atari ST many questions for the price of one boot.

## What it is for

Exploring. A script that boots Hatari, asks one thing and quits pays the boot every time.
Here the machine stays up: freeze it, read it, change it, let it run, ask again.

A finding made through it cannot be rerun, so it is not evidence. What is worth keeping
still ends as a script or a test in the project that needed it.

## Tools

| Group | Tools |
|---|---|
| Session | start, with a floppy image; stop; freeze; resume |
| Machine | read and write memory; registers; run to a breakpoint; press a key |
| State | save; load |
| Screen | an exact capture, rebuilt from video memory |

It knows Hatari and the Atari ST, and no game.

## Prior art

[ShirazMCP](https://github.com/shazz/ShirazMCP) (MIT) does this and much more, in Rust.
Code taken from it carries its licence notice.

## Requirements

Python 3 with no package to install, and [Hatari](https://www.hatari-emu.org/) 2.6.1 or later,
on the `PATH` or named by `$HATARI`.

A ROM image is needed too: [EmuTOS](https://emutos.sourceforge.io/) is free.

## Licence

[MIT](LICENSE). Hatari is a separate program under the GPL, version 2 or later. It is
neither included nor linked here: this project starts it and talks to it.
