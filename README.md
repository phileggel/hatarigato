# hatarigato

An MCP server that keeps one [Hatari](https://www.hatari-emu.org/) session open, so an
agent can ask an Atari ST many questions for the price of one boot.

**Nothing is built yet.** This file states the scope.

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

## Licence

[MIT](LICENSE).
