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
mod tests {
    use super::*;

    /// As the session has it, and as Hatari writes it.
    const TOS: &[u8] = b"/a/b/../tos.img";
    const WRITTEN: &[u8] = b"/a/tos.img";

    fn image() -> Vec<u8> {
        // Nothing in it is there twice.
        let mut last = 1u32;
        let mut next = |_| {
            last ^= last << 13;
            last ^= last >> 17;
            last ^= last << 5;
            last as u8
        };
        (0..8192).map(&mut next).collect()
    }

    /// The settings of an ST with 1 MiB, a ROM, the drive of a floppy when there is one, the end.
    fn state(floppy: &[u8]) -> Vec<u8> {
        let places = places();
        let (_, at, length) = places.others[places.others.len() - 1];
        let mut state = vec![0; at + length];
        state[..5].copy_from_slice(b"2.6.1");
        put(&mut state, places.tos, WRITTEN);
        state[places.memory..places.memory + 4].copy_from_slice(&1024u32.to_le_bytes());
        put(&mut state, places.disks[0], floppy);
        // The memory, with a copy of the ROM in it.
        state.resize(state.len() + (1 << 20), 0);
        state[at + length + 5000..][..8192].copy_from_slice(&image());
        state.extend([0; 100]);
        state.extend(image());
        state.extend(737_280u32.to_le_bytes());
        let drive = state.len();
        state.extend([0; PATH]);
        put(&mut state, drive, floppy);
        state.extend(END);
        state
    }

    fn taken(state: &mut [u8], own: &[u8]) -> Result<Taken, String> {
        let session = Session {
            tos: TOS,
            image: &image(),
            machine: 0,
            memory_kib: 1024,
            own,
        };
        take(state, &session, [b"/s/a.st", b"/s/b.st"])
    }

    #[test]
    fn a_state_names_the_files_of_the_session_and_no_other() {
        let places = places();
        let mut given = state(b"/home/me/a disk.st");
        put(&mut given, places.tos, b"/elsewhere/tos.img");
        let (_, blitter, _) = places.others.iter().find(|one| one.0 == "blitter").unwrap();
        given[*blitter] = 1;
        let taken = taken(&mut given, &state(b"")).unwrap();
        assert_eq!(taken.patched, 0);
        let blitter = Setting {
            name: "blitter",
            value: 1,
            was: 0,
        };
        assert_eq!(taken.settings, [blitter]);
        assert_eq!(path(&given, places.tos), WRITTEN);
        assert_eq!(find(&given, b"/s/a.st\0").len(), 2);
        assert!(find(&given, b"disk").is_empty());

        // One path is the end of the other.
        let mut given = state(b"/a.st");
        put(&mut given, places.disks[1], b"/b/a.st");
        let drive = given.len() - END.len();
        given.splice(drive..drive, [0; PATH + 1]);
        put(&mut given, drive + 1, b"/b/a.st");
        self::taken(&mut given, &state(b"")).unwrap();
        assert_eq!(find(&given, b"/s/a.st\0").len(), 2);
        assert_eq!(find(&given, b"/s/b.st\0").len(), 2);
    }

    #[test]
    fn a_state_that_cannot_be_what_it_says_is_refused() {
        let places = places();
        let own = state(b"");
        let rom = find(&own, &image()[..48])[1];
        let other = |name| places.others.iter().find(|one| one.0 == name).unwrap().1;
        type Change<'a> = &'a dyn Fn(&mut Vec<u8>);
        let cases: [(Change, &str); 11] = [
            (&|one| one[other("CPU level")] = 3, "its CPU level is 3"),
            (
                &|one| one[other("extended VDI resolution")] = 1,
                "resolution is 1",
            ),
            (&|one| one[4] = b'2', "no state of this version"),
            (&|one| one.truncate(5000), "no state of this version"),
            (
                &|one| *one.last_mut().unwrap() = 0,
                "no state of this version",
            ),
            (&|one| one[places.machine] = 9, "no state of a machine"),
            (&|one| one[places.memory] = 1, "a memory of 1025 KiB"),
            (&|one| one[places.drives[1].0] = 1, "an ACSI drive"),
            (&|one| one[places.cartridge] = b'/', "a cartridge"),
            (
                &|one| one[rom..rom + 2000].iter_mut().for_each(|b| *b ^= 1),
                "not the ROM image",
            ),
            (
                &|one| one[places.disks[1]..][..2].copy_from_slice(b"/b"),
                "names its floppy",
            ),
        ];
        for (change, why) in cases {
            let mut given = state(b"/a.st");
            change(&mut given);
            let refused = taken(&mut given, &own).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
        // Some bytes are Hatari's own changes of the image, and are told.
        let mut given = state(b"");
        given[rom + 100..rom + 110].iter_mut().for_each(|b| *b ^= 1);
        assert_eq!(taken(&mut given, &own).unwrap().patched, 10);
        // A Hatari that writes its states in another order.
        let others = [&own[..VERSION], b"more", &own[VERSION..]].concat();
        let refused = taken(&mut state(b""), &others).unwrap_err();
        assert!(refused.contains("is not known"), "{refused}");
    }
}
