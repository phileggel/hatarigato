# hatarigato

hatarigato lets an AI agent, such as Claude Code, use
[Hatari](https://www.hatari-emu.org/), the emulator of the Atari ST, STE, TT and Falcon. It
is an MCP server: the agent starts a machine, sees its screen, uses its keyboard and mouse,
and reads its memory.

The machine stays on between two questions, so it does not have to start again each time.

## What it does

- **Use the machine**: start a program, press keys, move the mouse, change the floppy, run
  faster than real time.
- **Look inside**: freeze the machine, then read or change its memory and its processor.
- **Follow a program**: see which code runs, what changes a value, which sounds are played
  and which pictures are shown.
- **Save and go back**: keep the whole machine in a file, and return to it later. A state that
  Hatari saved by itself can be used too, but how its machine came there
  [is not known](docs/reference.md#a-state-that-hatari-saved-by-itself).
- **Run it again**: keep a series of actions as a script, and run it with one command,
  without an agent.

A folder of your computer can be the hard drive of the machine: it works on a copy. Floppy images
and that folder are never changed. When something cannot be established, the answer is a
refusal with its reason, not a guess.

## Examples of requests

- "Start this floppy and show me the screen."
- "Which instruction changes this counter, and when?"
- "Save the machine as it is now, so that we can go on from here tomorrow."

## Install

You need:

- Linux on a 64-bit PC (x86-64), recent enough for the ready-made program: Ubuntu 24.04 or
  Debian 13, for example
- [Hatari](https://www.hatari-emu.org/) 2.6.1 or later, on the `PATH` or named by
  `$HATARI`
- a ROM image, the system of the Atari: [EmuTOS](https://emutos.sourceforge.io/) is free

Then:

1. Download the archive from the
   [latest release](https://github.com/phileggel/hatarigato/releases/latest) and unpack it.
2. Give the program to your agent. For Claude Code:

       claude mcp add hatarigato -- /path/to/hatarigato

3. Ask: "Start a machine with the ROM image `/path/to/etos192us.img`, and show me the
   screen."

On an older Linux, build it from source, with Rust and a C compiler:

    cargo install --locked --git https://github.com/phileggel/hatarigato --tag <version>

### Use the mouse with no window on your screen

The mouse needs Hatari's window. To have it on no screen, or on a computer that has none, start
hatarigato on a virtual display. `xvfb-run` makes one; it comes with the package `xvfb` of
Debian and Ubuntu. For Claude Code:

    claude mcp add hatarigato -- xvfb-run -a /path/to/hatarigato

For another MCP client:

```json
{
  "mcpServers": {
    "hatarigato": {
      "command": "xvfb-run",
      "args": ["-a", "/path/to/hatarigato"]
    }
  }
}
```

If your client ends its servers with a signal, `xvfb-run` leaves its display running, one more each
time. Run by `bash`, it removes it: `bash /usr/bin/xvfb-run -a /path/to/hatarigato`.

## Limits

- Some tools do not work on every machine yet: pictures of the screen, for example, are
  taken in low resolution only, on an ST or a Mega ST.
- The mouse works only when Hatari's window is shown, on your screen or on
  [a virtual one](#use-the-mouse-with-no-window-on-your-screen). It is not moved in high
  resolution, nor on a TT or a Falcon.
- The tests run on an ST. The other machines are less tried.

## Learn more

- [Reference](docs/reference.md): every tool, and the command that runs a script
- [Lua scripts](docs/lua.md): how to write one
- [lpeek](https://github.com/phileggel/lpeek): a plugin of Claude Code to port an Atari ST game from
  its binary, which reads the memory that hatarigato saves to a file
- [ShirazMCP](https://github.com/shazz/ShirazMCP) (MIT): another project that drives Hatari
  for an agent, with a wider scope

## Licence

[MIT](LICENSE). Hatari is a separate program under the GPL, version 2 or later: it is not
included here, and hatarigato only starts it and talks to it.
