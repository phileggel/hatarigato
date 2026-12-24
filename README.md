# hatarigato

An MCP server that keeps one [Hatari](https://www.hatari-emu.org/) session open, so an
agent can ask an Atari ST many questions for the price of one boot.

**There is no server yet.** What exists is the driver it will stand on: `hatarigato/hatari.py`
launches and controls Hatari, and `hatarigato/screen.py` converts its video memory.

## What it is for

Exploring. A script that boots Hatari, asks one thing and quits pays the boot every time.
Here the machine stays up: freeze it, read it, change it, let it run, ask again.

A finding made through it cannot be rerun, so it is not evidence. What is worth keeping
still ends as a script or a test in the project that needed it.

## First version

| Group | Tools |
|---|---|
| Session | start, with a floppy image; stop; freeze; resume |
| Machine | read and write memory; registers; run to a breakpoint; press a key |
| State | save; load |
| Screen | an exact capture, rebuilt from video memory |

It knows Hatari and the Atari ST, and no game.

**What decides whether it goes further:** one real reverse-engineering question, answered
in a single boot, against the same question asked with scripts. Without a clear gain it
stops there.

## Prior art

[ShirazMCP](https://github.com/shazz/ShirazMCP) (MIT) does this and much more, in Rust.
Its way of freezing the CPU with a breakpoint, and of confirming each debugger command by
a marker of its own, is worth following; code taken from it carries its licence notice.

## Running it

Python 3 with no dependency, and Hatari 2.3 or later on the `PATH`, or named by `$HATARI`.

    python3 -m unittest discover -s tests -t .
    TOS=/path/to/etos192us.img xvfb-run -a python3 -m unittest tests.test_live

The second one boots a real Hatari, and needs a ROM image:
[EmuTOS](https://emutos.sourceforge.io/) is free.

## Licence

[MIT](LICENSE). Hatari is a separate program under the GPL, version 2 or later. It is
neither included nor linked here: this project starts it and talks to it.
