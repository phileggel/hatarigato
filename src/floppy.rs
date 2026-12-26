//! The files of a floppy image, for as far as the start of one of its programs needs them.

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

/// Whether a file is there and holds something. None when the image cannot be read.
fn find(image: &[u8], names: &[[u8; 11]]) -> Option<bool> {
    let unpacked;
    let image = if image.starts_with(&[0x0e, 0x0f]) {
        unpacked = unpack(image)?;
        &unpacked
    } else {
        image
    };
    // The boot sector says where all is.
    let word = |at: usize| {
        Some(usize::from(u16::from_le_bytes(
            sub(image, at, 2)?.try_into().ok()?,
        )))
    };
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
        if last {
            return Some(entry[28..32] != [0; 4]);
        }
        let mut next = usize::from(u16::from_le_bytes([entry[26], entry[27]]));
        folder = Vec::new();
        // The last cluster is followed by a mark. A chain that is damaged can turn round.
        while next < 0xff8 {
            if !(2..0xff0).contains(&next) || folder.len() > image.len() {
                return None;
            }
            let size = cluster * SECTOR;
            folder.extend(sub(image, data + (next - 2) * size, size)?);
            // Twelve bits each: two of them in three bytes.
            let pair = word(reserved * SECTOR + next * 3 / 2)?;
            next = if next % 2 == 1 {
                pair >> 4
            } else {
                pair & 0xfff
            };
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

fn sub(bytes: &[u8], at: usize, length: usize) -> Option<&[u8]> {
    bytes.get(at..at.checked_add(length)?)
}
