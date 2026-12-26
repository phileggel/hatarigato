//! A floppy with two programs of our own, `\PROG.PRG` and `\GAMES\PLAY.TOS`. Each writes a word
//! of its own at $60000, and then goes round for ever.

pub fn program(word: u16) -> Vec<u8> {
    // move.w #word,$60000 and bra.s to itself.
    let [high, low] = word.to_be_bytes();
    headed(&[0x33, 0xfc, high, low, 0, 6, 0, 0, 0x60, 0xfe])
}

/// This code after the header of a program.
pub fn headed(code: &[u8]) -> Vec<u8> {
    let mut held = vec![0x60, 0x1a, 0, 0, 0, code.len() as u8];
    held.resize(26, 0);
    held.extend([0, 1]);
    held.extend(code);
    held
}

fn entry(name: &str, kind: u8, cluster: u8, size: usize) -> Vec<u8> {
    let mut held = format!("{name:11}").into_bytes();
    held.push(kind);
    held.resize(26, 0);
    held.extend([cluster, 0, size as u8, 0, 0, 0]);
    held
}

/// 720 KB, as an ST formats it.
pub fn made() -> Vec<u8> {
    let mut disk = vec![0; 737_280];
    let mut put = |at: usize, bytes: &[u8]| disk[at..at + bytes.len()].copy_from_slice(bytes);
    let cluster = |n: usize| (14 + (n - 2) * 2) * 512;
    let (prog, play) = (program(0x1111), program(0x2222));
    let shape = [0, 2, 2, 1, 0, 2, 112, 0, 0xa0, 5, 0xf9, 3, 0, 9, 0, 2, 0];
    put(11, &shape);
    for fat in [1, 4] {
        // The folder is in two clusters that do not follow each other: 3, then 5.
        put(
            fat * 512,
            &[0xf9, 0xff, 0xff, 0xff, 0x5f, 0, 0xff, 0xff, 0xff],
        );
    }
    let mut gone = entry("OLD     PRG", 0, 2, 9);
    gone[0] = 0xe5;
    let root = [
        entry("A DISK", 0x08, 0, 0),
        gone,
        entry("GAMES", 0x10, 3, 0),
        entry("EMPTY   PRG", 0, 0, 0),
        entry("PROG    PRG", 0, 2, prog.len()),
    ];
    put(7 * 512, &root.concat());
    put(cluster(2), &prog);
    let many = (0..32).map(|n| entry(&format!("FILE{n:<4}DAT"), 0, 0, 0));
    put(cluster(3), &many.collect::<Vec<_>>().concat());
    put(cluster(5), &entry("PLAY    TOS", 0, 4, play.len()));
    put(cluster(4), &play);
    disk
}

/// The same, as an .MSA image: its zeros stand once.
pub fn packed(disk: &[u8]) -> Vec<u8> {
    let mut held = vec![0x0e, 0x0f, 0, 9, 0, 1, 0, 0, 0, 79];
    for track in disk.chunks(9 * 512) {
        let used = track
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |last| last + 1);
        let mut bytes = Vec::new();
        for byte in &track[..used] {
            match byte {
                0xe5 => bytes.extend([0xe5, 0xe5, 0, 1]),
                byte => bytes.push(*byte),
            }
        }
        let left = (track.len() - used) as u16;
        bytes.extend([0xe5, 0]);
        bytes.extend(left.to_be_bytes());
        held.extend((bytes.len() as u16).to_be_bytes());
        held.extend(bytes);
    }
    held
}

/// The same, as an .STX image. An odd track says where each of its sectors is, and has them
/// from the last one to the first, after a mask of bits that change; an even one only holds
/// them in order.
pub fn tracks(disk: &[u8]) -> Vec<u8> {
    let mut held = b"RSY\0\x03\0\x01\0\0\0\xa0\x02\0\0\0\0".to_vec();
    for (n, track) in disk.chunks(9 * 512).enumerate() {
        let (number, side) = ((n / 2) as u8, (n % 2) as u8);
        let told = number % 2 == 1;
        let mask: u32 = if told { 32 } else { 0 };
        let size = 16 + track.len() as u32 + if told { 9 * 16 + mask } else { 0 };
        held.extend(size.to_le_bytes());
        held.extend(mask.to_le_bytes());
        held.extend([9, 0, if told { 0x21 } else { 0 }, 0]);
        // Its length: Hatari takes it in bits for a plain track, and else in bytes.
        held.extend(if told { 6250_u16 } else { 50000 }.to_le_bytes());
        held.extend([number | side << 7, 0]);
        if told {
            for sector in 0..9_u8 {
                held.extend((u32::from(8 - sector) * 512).to_le_bytes());
                held.extend((500 + u16::from(sector) * 5000).to_le_bytes());
                held.extend([0, 0, number, side, sector + 1, 2, 0, 0, 0, 0]);
            }
            held.extend([0; 32]);
            held.extend(track.rchunks(512).flatten());
        } else {
            held.extend(track);
        }
    }
    held
}
