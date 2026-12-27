//! What a state that Hatari saved by itself says of its machine, in the order in which Hatari 2.6.1
//! writes it: the version, the settings, the memory, then the chips and the drives.

use schemars::JsonSchema;
use serde::Serialize;

/// The length of each path.
const PATH: usize = 4096;
/// The version, ended by a zero, then the processor's core.
const VERSION: usize = 7;
const DEVICES: usize = 8;
const IDES: usize = 2;
const END: [u8; 4] = [0xef, 0xbe, 0xad, 0xde];

/// Where the settings are. None has a place of its own: each comes after the one before.
struct Places {
    tos: usize,
    cartridge: usize,
    memory: usize,
    disks: [usize; 2],
    /// Whether each hard drive is there, with what it is called.
    drives: Vec<(usize, &'static str)>,
    machine: usize,
    /// The settings that `start` does not set, with their lengths.
    others: Vec<(&'static str, usize, usize)>,
}

fn places() -> Places {
    let mut at = VERSION;
    let mut next = |length: usize| {
        at += length;
        at - length
    };
    let (tos, cartridge) = (next(PATH), next(PATH));
    // A kernel and its files, for a system that no ST has.
    next(2 * PATH);
    let memory = next(4);
    let mut others = vec![("TT memory in KiB", next(4), 4)];
    // The image, the file in its archive, whether the drive is there and its heads.
    let [first, second] = [
        ["drive A", "heads of drive A"],
        ["drive B", "heads of drive B"],
    ]
    .map(|[there, heads]| {
        let image = next(2 * PATH);
        others.push((there, next(1), 1));
        others.push((heads, next(4), 4));
        image
    });
    let mut drives = vec![(next(1), "a folder as a hard drive")];
    next(PATH);
    for name in ["an ACSI drive", "a SCSI drive"] {
        for _ in 0..DEVICES {
            drives.push((next(1), name));
            next(PATH);
        }
    }
    for _ in 0..IDES {
        drives.push((next(1), "an IDE drive"));
        next(4 + PATH);
    }
    for (name, length) in [
        ("monitor", 4),
        ("extended VDI resolution", 1),
        ("VDI width", 4),
        ("VDI height", 4),
        ("VDI colours", 4),
        ("CPU level", 4),
        ("CPU frequency", 4),
        ("CPU prefetch", 1),
    ] {
        others.push((name, next(length), length));
    }
    let machine = next(4);
    for (name, length) in [
        ("blitter", 1),
        ("DSP", 4),
        ("timer D patch", 1),
        ("24-bit addresses", 1),
        ("CPU data cache", 1),
        ("cycle-exact CPU", 1),
        ("FPU", 4),
        ("exact FPU", 1),
        ("MMU", 1),
    ] {
        others.push((name, next(length), length));
    }
    Places {
        tos,
        cartridge,
        memory,
        disks: [first, second],
        drives,
        machine,
        others,
    }
}

/// The machines, in the order of their numbers.
const MACHINES: [&str; 6] = ["st", "megast", "ste", "megaste", "tt", "falcon"];

/// The most bytes that Hatari changes in a ROM image as it reads it.
const PATCHED: usize = 1024;

/// What the state sets, and `start` does not, when it is not what the session had.
#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct Setting {
    name: &'static str,
    /// As Hatari numbers it.
    value: u32,
    /// What it was in the session.
    was: u32,
}

/// What is taken of a state, once it is known to be of the machine of the session.
#[derive(Debug, PartialEq)]
pub struct Taken {
    /// How many bytes of its ROM are not those of the image.
    pub patched: usize,
    pub settings: Vec<Setting>,
}

/// What the session has: its ROM image, and a state that its own Hatari has just saved.
pub struct Session<'a> {
    pub tos: &'a [u8],
    pub image: &'a [u8],
    pub machine: usize,
    pub memory_kib: u32,
    pub own: &'a [u8],
}

fn number(state: &[u8], at: usize, length: usize) -> u32 {
    let bytes = state[at..at + length].iter().rev();
    bytes.fold(0, |number, byte| number << 8 | u32::from(*byte))
}

/// A path, up to the zero that ends it.
fn path(state: &[u8], at: usize) -> &[u8] {
    let field = &state[at..at + PATH];
    &field[..field.iter().position(|b| *b == 0).unwrap_or(PATH)]
}

fn put(state: &mut [u8], at: usize, path: &[u8]) {
    state[at..at + PATH].fill(0);
    state[at..at + path.len()].copy_from_slice(path);
}

fn find(state: &[u8], what: &[u8]) -> Vec<usize> {
    let ends = state.windows(what.len()).enumerate();
    ends.filter(|(_, held)| *held == what)
        .map(|(at, _)| at)
        .collect()
}

/// Check a state against the session, and have it name the session's own files: Hatari writes what
/// changes on a floppy back to the file that the state names, which is the user's.
pub fn take(state: &mut [u8], session: &Session, floppies: [&[u8]; 2]) -> Result<Taken, String> {
    let places = places();
    let own = session.own;
    let end = places
        .others
        .last()
        .map_or(0, |(_, at, length)| at + length);
    let memory = |state: &[u8]| number(state, places.memory, 4);
    let machine = |state: &[u8]| number(state, places.machine, 4);
    // The order is Hatari 2.6.1's. In its own state, all that is known is to be where expected.
    // Hatari writes the path of the ROM image its own way: less any "..".
    let tos = path(own, places.tos).to_vec();
    let name = session.tos.rsplit(|byte| *byte == b'/').next();
    let known = own.len() > end
        && name.is_some_and(|name| !name.is_empty() && tos.ends_with(name))
        && memory(own) == session.memory_kib
        && machine(own) as usize == session.machine;
    let changed = |state: &[u8], at: usize| {
        let held = state.get(at..at + session.image.len())?;
        let both = held.iter().zip(session.image);
        Some(both.filter(|(held, image)| held != image).count())
    };
    let whole = |state: &[u8], at| changed(state, at).filter(|changed| *changed <= PATCHED);
    // The ROM comes after the whole of the memory, which can hold a copy of it, and before the
    // floppies, which can too.
    let after = end + session.memory_kib as usize * 1024;
    let head = session.image.get(..48).filter(|_| known);
    let rom = head.and_then(|head| {
        let mut places = find(own, head).into_iter();
        places.find(|at| *at >= after && whole(own, *at).is_some())
    });
    let rom = rom.ok_or("how this version of Hatari writes its states is not known")?;
    if state.len() <= end || state[..VERSION] != own[..VERSION] || !state.ends_with(&END) {
        return Err("it is no state of this version of Hatari".into());
    }
    if machine(state) != machine(own) {
        let name = MACHINES.get(machine(state) as usize);
        let name = name.ok_or("it is no state of a machine that is known")?;
        return Err(format!("it is of another machine: {name}"));
    }
    if memory(state) != memory(own) {
        return Err(format!("it is of a memory of {} KiB", memory(state)));
    }
    for (at, name) in &places.drives {
        if state[*at] != 0 {
            return Err(format!("its machine has {name}, whose files are not in it"));
        }
    }
    if !path(state, places.cartridge).is_empty() {
        return Err("its machine has a cartridge, which is not in it".into());
    }
    let settings = places.others.iter().filter_map(|(name, at, length)| {
        let (value, was) = (number(state, *at, *length), number(own, *at, *length));
        (value != was).then_some(Setting { name, value, was })
    });
    let settings: Vec<_> = settings.collect();
    // The captures, the mouse and the search of the code go by the machine's name for these.
    for one in &settings {
        if ["extended VDI resolution", "CPU level"].contains(&one.name) {
            let Setting { name, value, was } = one;
            return Err(format!(
                "its {name} is {value}, and {was} is the only one that this server knows"
            ));
        }
    }
    // Memories of one size: the ROM is at one place.
    let patched = whole(state, rom).ok_or("its ROM is not the ROM image of this session")?;
    put(state, places.tos, &tos);
    for (at, new) in places.disks.into_iter().zip(floppies) {
        let old = path(state, at).to_vec();
        if old.is_empty() {
            continue;
        }
        // The settings name it, and so does the drive, after its bytes and their number.
        // That number has four bytes, the last of them a zero: one path can end another.
        let named = find(&state[rom..], &[b"\0", &old[..], b"\0"].concat());
        let [drive] = named[..] else {
            return Err("where it names its floppy cannot be told".into());
        };
        let drive = rom + drive + 1;
        if drive + PATH > state.len() {
            return Err("where it names its floppy cannot be told".into());
        }
        put(state, at, new);
        put(state, drive, new);
    }
    Ok(Taken { patched, settings })
}

#[cfg(test)]
mod tests;
