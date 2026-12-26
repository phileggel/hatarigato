//! The files of a floppy image, for as far as the start of one of its programs needs them.

use std::collections::BTreeMap;

const SECTOR: usize = 512;
/// One entry of a folder.
const ENTRY: usize = 32;

/// The longest path that both TOS 1.04 and EmuTOS were seen to start.
const LONGEST: usize = 123;

/// What the desktop runs when it is opened.
const PROGRAMS: [&[u8]; 4] = [b"PRG", b"APP", b"TOS", b"TTP"];

/// The path of a program, as Hatari takes it, once it is found on the floppy.
pub fn program(image: &[u8], path: &str) -> Result<String, String> {
    let refused = |why: &str| Err(format!("program: {path}: {why}"));
    startable(path)?;
    let Some(names) = names(path) else {
        return refused(r"not a path of the floppy, such as A:\FOLDER\NAME.PRG");
    };
    match find(image, &names) {
        Some(true) => Ok(path.to_ascii_uppercase()),
        Some(false) => refused("not on the floppy"),
        None => refused("the files of this kind of floppy image cannot be read, to look for it"),
    }
}

/// The drive and the names, in capitals, of the path of a program that the desktop can start.
pub fn startable(path: &str) -> Result<(char, Vec<String>), String> {
    let refused = |why: &str| Err(format!("program: {path}: {why}"));
    let capitals = path.to_ascii_uppercase();
    let letter = capitals.chars().next().filter(char::is_ascii_uppercase);
    let (Some(letter), Some(names)) = (letter, names(&capitals.replacen(|_| true, "A", 1))) else {
        return refused(r"not a path of a drive, such as A:\FOLDER\NAME.PRG");
    };
    if !PROGRAMS.contains(&&names.last().unwrap()[8..]) {
        return refused("not a .PRG, .APP, .TOS or .TTP");
    }
    // Hatari gives the path to the desktop in a file, where these end it.
    if path.contains(['@', '{', '}']) {
        return refused("the desktop starts no name that holds @, { or }");
    }
    if path.len() > LONGEST {
        return refused("longer than the 123 characters that the desktop takes");
    }
    let names = capitals.split('\\').skip(1).map(String::from);
    Ok((letter, names.collect()))
}

/// The names of a path of drive A as its folders hold them: 8 and 3 characters, in capitals.
fn names(path: &str) -> Option<Vec<[u8; 11]>> {
    let path = path.to_ascii_uppercase();
    let names = path.strip_prefix(r"A:\")?.split('\\').map(|name| {
        let (stem, kind) = name.split_once('.').unwrap_or((name, ""));
        let sound = |part: &str, most| {
            let odd = |b: u8| !b.is_ascii_graphic() || b"\"*+,./:;<=>?[]|".contains(&b);
            part.len() <= most && !part.bytes().any(odd)
        };
        (!stem.is_empty() && sound(stem, 8) && sound(kind, 3)).then(|| {
            let held = format!("{stem:8}{kind:3}");
            held.as_bytes().try_into().unwrap()
        })
    });
    names.collect()
}

/// Whether a file is there and holds something. None when the image, or the file, cannot be read.
fn find(image: &[u8], names: &[[u8; 11]]) -> Option<bool> {
    let unpacked;
    let mut unread = Vec::new();
    let image = if image.starts_with(&[0x0e, 0x0f]) {
        unpacked = unpack(image)?;
        &unpacked
    } else if image.starts_with(b"RSY\0") {
        (unpacked, unread) = gather(image)?;
        &unpacked
    } else {
        image
    };
    let sub = |image, at: usize, length: usize| {
        let sectors = at / SECTOR..at.checked_add(length)?.div_ceil(SECTOR);
        let whole = !unread.iter().any(|sector| sectors.contains(sector));
        whole.then(|| sub(image, at, length))?
    };
    // The boot sector says where all is.
    let word = |at: usize| Some(usize::from(little(sub(image, at, 2)?, 0)?));
    let cluster = usize::from(*image.get(13)?);
    let (reserved, entries, fat) = (word(14)?, word(17)?, word(22)?);
    if word(11)? != SECTOR || cluster == 0 || reserved == 0 || entries == 0 || fat == 0 {
        return None;
    }
    // There are two tables for the machine, whatever the boot sector says of them.
    let root = (reserved + 2 * fat) * SECTOR;
    let data = root + (entries * ENTRY).next_multiple_of(SECTOR);
    let mut folder = sub(image, root, entries * ENTRY)?.to_vec();
    for (n, name) in names.iter().enumerate() {
        let last = n + 1 == names.len();
        // An entry that starts with a zero is after the last one.
        let mut held = folder
            .as_chunks::<ENTRY>()
            .0
            .iter()
            .take_while(|entry| entry[0] != 0);
        // Neither the name of the disk, nor a folder for a file or a file for a folder.
        let sought = |entry: &&[u8; ENTRY]| {
            entry[..11] == *name && entry[11] & 0x08 == 0 && (entry[11] & 0x10 == 0) == last
        };
        let Some(entry) = held.find(sought) else {
            return Some(false);
        };
        // The size of a folder is not told: it goes on to its last cluster.
        let size = if last { long(entry, 28)? } else { usize::MAX };
        if size == 0 {
            return Some(false);
        }
        let mut next = usize::from(little(entry, 26)?);
        folder = Vec::new();
        // The last cluster is followed by a mark. A chain that is damaged can turn round.
        while next < 0xff8 && folder.len() < size {
            if !(2..0xff0).contains(&next) || folder.len() > image.len() {
                return None;
            }
            let whole = cluster * SECTOR;
            let held = whole.min(size - folder.len());
            folder.extend(sub(image, data + (next - 2) * whole, held)?);
            // Twelve bits each: two of them in three bytes.
            let pair = word(reserved * SECTOR + next * 3 / 2)?;
            next = if next % 2 == 1 {
                pair >> 4
            } else {
                pair & 0xfff
            };
        }
        if last {
            return (folder.len() == size).then_some(true);
        }
    }
    None
}

/// The sectors of an .MSA image: tracks where a byte that repeats can stand once.
fn unpack(image: &[u8]) -> Option<Vec<u8>> {
    let word = |at: usize| {
        Some(usize::from(u16::from_be_bytes(
            sub(image, at, 2)?.try_into().ok()?,
        )))
    };
    let (sectors, sides, first, last) = (word(2)?, word(4)? + 1, word(6)?, word(8)?);
    if !(1..=36).contains(&sectors) || sides > 2 || first != 0 || last > 85 {
        return None;
    }
    let mut unpacked = Vec::new();
    let mut at = 10;
    for _ in 0..(last + 1) * sides {
        let length = word(at)?;
        let held = sub(image, at + 2, length)?;
        at += 2 + length;
        let end = unpacked.len() + sectors * SECTOR;
        if length == sectors * SECTOR {
            unpacked.extend(held);
            continue;
        }
        let mut left = held.iter().copied();
        while let Some(byte) = left.next() {
            if byte == 0xe5 {
                let (byte, times) = (left.next()?, [left.next()?, left.next()?]);
                unpacked.resize(
                    unpacked.len() + usize::from(u16::from_be_bytes(times)),
                    byte,
                );
            } else {
                unpacked.push(byte);
            }
            if unpacked.len() > end {
                return None;
            }
        }
        if unpacked.len() != end {
            return None;
        }
    }
    Some(unpacked)
}

/// The sectors of an .STX image, which keeps each track as it was on the disk, and the numbers of
/// those that a machine would not read, or not read twice alike.
fn gather(image: &[u8]) -> Option<(Vec<u8>, Vec<usize>)> {
    if little(image, 4)? != 3 {
        return None;
    }
    let mut found: BTreeMap<(u8, u8, usize), Option<&[u8]>> = BTreeMap::new();
    let mut at = 16;
    for _ in 0..*image.get(10)? {
        let track = sub(image, at, long(image, at)?)?;
        at += track.len();
        let mask = long(track, 4)?;
        let sectors = usize::from(little(track, 8)?);
        let told = little(track, 10)? & 1 != 0;
        let number = *track.get(14)?;
        for n in 0..sectors {
            // The sectors of a plain track are in order, and nothing is said of them.
            let (name, held) = if told {
                let about = sub(track, 16 + n * 16, 16)?;
                // The machine looks for the track that it is on.
                if about[8] != number & 0x7f {
                    continue;
                }
                let start = 16_usize
                    .checked_add(sectors * 16)?
                    .checked_add(mask)?
                    .checked_add(long(about, 0)?)?;
                // Not found, a wrong sum, or bits that change from one reading to the next.
                let sound = about[11] == 2 && about[14] & 0x98 == 0;
                let held = sound.then(|| sub(track, start, SECTOR)).flatten();
                (usize::from(about[10]), held)
            } else {
                (n + 1, Some(sub(track, 16 + n * SECTOR, SECTOR)?))
            };
            found
                .entry((number & 0x7f, number >> 7, name))
                // Of two with one number, the machine reads whichever comes first.
                .and_modify(|first| *first = first.filter(|first| Some(*first) == held))
                .or_insert(held);
        }
    }
    let boot = (*found.get(&(0, 0, 1))?)?;
    let (sectors, sides) = (little(boot, 24)?, little(boot, 26)?);
    if !(1..=36).contains(&sectors) || !(1..=2).contains(&sides) {
        return None;
    }
    let last = found.keys().next_back()?.0;
    let (mut disk, mut unread) = (Vec::new(), Vec::new());
    for track in 0..=last {
        for side in 0..sides as u8 {
            for sector in 1..=usize::from(sectors) {
                if let Some(Some(held)) = found.get(&(track, side, sector)) {
                    disk.extend(*held);
                } else {
                    unread.push(disk.len() / SECTOR);
                    disk.resize(disk.len() + SECTOR, 0);
                }
            }
        }
    }
    Some((disk, unread))
}

fn little(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(sub(bytes, at, 2)?.try_into().ok()?))
}

fn long(bytes: &[u8], at: usize) -> Option<usize> {
    let held = u32::from_le_bytes(sub(bytes, at, 4)?.try_into().ok()?);
    usize::try_from(held).ok()
}

fn sub(bytes: &[u8], at: usize, length: usize) -> Option<&[u8]> {
    bytes.get(at..at.checked_add(length)?)
}
