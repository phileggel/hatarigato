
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
