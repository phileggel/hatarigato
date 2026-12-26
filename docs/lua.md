# Lua scripts

The `script` tool runs a Lua 5.4 script on the open session, in one call. The script does
what the other tools do, with loops and conditions, and the answer is the one value it returns:
a number, a text, a list, or a table with names for keys. This one is for a frozen machine:

```lua
-- How many frames until a counter in memory changes, 500 at most.
local before = read_memory(0x4ba, 4)
for frame = 1, 500 do
    run_until(1)
    if read_memory(0x4ba, 4) ~= before then
        return {frame = frame, pc = registers().pc}
    end
end
return "it does not change"
```

The script is given to the tool as a text, or by the path of its file. A file also runs with
no session open, by the command `hatarigato run`: the
[reference](reference.md#keep-a-script-and-run-it) has it. The functions, the limits and the
result are the same.

`start` and `stop` are not there: a script works on a session that is already open, and the
command opens one for it. Nor is `import_state`: save the state again with `save_state`, and the
script loads that.

## Values given to a script

One script serves for many runs when what changes is given to it: a state, a seed, a number
of frames. It reads the values with `...`, in the order they were given:

```lua
-- Run from a saved state for a number of frames, and give a word of the memory.
local state, frames, address = ...
freeze()
load_state(state)
run_until(tonumber(frames))
return string.unpack(">I2", read_memory(tonumber(address), 2))
```

The tool takes them as a list, `values`, such as `["/tmp/a.sav", 400, 1210]`. A number arrives
as a number and a text as a text; nothing else is taken, nor a number of 2^63 or more, which
would be rounded.

The command takes what follows the name of the file, and each value is a text, even one that
reads like a number: `hatarigato run --tos etos192us.img scenario.lua a.sav 400 0x4ba`.
`tonumber` takes a number as well as a text, so the same script serves both. It begins with
`freeze()`, since the machine of the command is running: for the tool, `resume` one that is
frozen first.

A value that was not given is `nil`.

## The machine

A function that returns nothing gives no value here. An address is a number, such as
`0xff8240`, and so is a scancode.

| Function | Returns |
|---|---|
| `freeze()`, `resume()` | |
| `fast_forward(on)`, with `true` or `false` | |
| `run_until(condition, frames)` | `true` when the condition was met, `false` at the limit |
| `run_until(frames)` | `false` |
| `read_memory(address, length)` | the bytes, as a string for `string.unpack` |
| `write_memory(address, bytes)`, with a string, as `string.pack` makes it | |
| `registers()` | a table: `d0` to `d7`, `a0` to `a7`, `pc`, `sr` |
| `write_registers(values)`, with a table such as `{d0 = 1, pc = 0x70000}`, once the code at `pc` is written | |
| `hardware()` | a table: each value by its address |
| `press_key(scancode, frames)`, held for 5 frames when `frames` is left out | on a frozen machine, how many frames it made |
| `move_mouse(x, y)` | the same |
| `point_mouse(x, y, x_address, y_address)` | the same |
| `mouse_button(button, action)`, with `"left"` or `"right"`, then `"click"`, `"double"`, `"press"` or `"release"` | the same |
| `insert_floppy(file)` | |
| `save_state(file)`, `load_state(file)` | |
| `capture(file)` | |
| `capture_frames(folder, frames)` | the list of the pictures, each with `file`, `first` and `frames` |
| `capture_sound(file, frames)` | how many writes were kept |
| `capture_code(file, address, length, frames)` | how many ranges were kept |
| `load_symbols(file, text, data, bss)`, where the last three can be left out | how many names were loaded |
| `capture_calls(file, frames)` | how many starts were kept |
| `capture_changes(file, address, size, frames)`, with a size of 1, 2 or 4 bytes | how many changes were kept |

Each needs the machine frozen or running, as its tool does. The keys and the mouse take both:
see [below](#to-get-the-same-result-again). `freeze()` is refused on a frozen
machine and `resume()` on a running one, and a script cannot ask which it is: say in a
comment which one it is for.

## The language

The libraries `string`, `table` and `math` are there, and `assert`, `error`, `ipairs`,
`pairs`, `rawequal`, `rawget`, `rawlen`, `rawset`, `select`, `tonumber`, `tostring` and
`type`.

What is not there would let a script reach something else than the machine, go on after a
refusal, or differ from one run to the next: `math.random`, `print`, `pcall`,
`setmetatable`, `next`, `load`, `require`, and the libraries `io`, `os` and `debug`. A table
or a function has no text: `tostring` refuses it.

## When it stops

The first call that is refused ends the script, with the reason and the line. So does a
limit:

| What | At most |
|---|---|
| Frames of the machine | 65535 |
| Calls | 10000, of which 1000 for the keys and the mouse and 100 that write a file |
| Memory | 64 MiB |
| Work of the script itself, without that of the machine | some 20 million Lua instructions, and 10 seconds of the processor |
| What it returns | 1 MiB |

What it did to the machine stays, and so do the files it wrote. A script that is cancelled
releases the buttons it left down, and gives the machine back the speed there was.

## To get the same result again

Start from a saved state: `load_state` first, then the rest, and leave the machine frozen.
`run_until` lets it run, and so do the keys and the mouse, which it then has at an exact frame:

```lua
-- 10 frames after the saved state, the space bar for 3 frames, then a click.
local state = ...
load_state(state)
run_until(10)
press_key(0x39, 3)
mouse_button("left", "click")
return registers()
```

A frozen machine has what it is given in the frame that it goes on with, and is frozen again
some frames further. The call returns how many it made:

| Call | Frames made |
|---|---|
| `press_key(scancode, frames)` | `frames` + 1: the release is in the last one |
| `mouse_button` with `"press"` or `"release"` | 3 |
| `mouse_button` with `"click"` | 11 |
| `mouse_button` with `"double"` | 25 |
| `move_mouse`, `point_mouse` | as many as the machine takes to be told of the move, or to follow it |

Hatari reads its input every 18.7 ms of the machine. A frame at 50 Hz always has such a time. One
in nine at 60 Hz has none, and more at 71 Hz, nor may a frame that was frozen in its middle: what
is given is then for the frame after, and the call makes one more. It is the same one each time.

Three things can still differ from one run to the next: a key or the mouse given to a running
machine, which has it at a moment that the clock of the computer sets; someone who uses
Hatari's window meanwhile; and a program that uses the floppy drive, whose timing Hatari
varies.
