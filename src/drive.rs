//! The folder that the machine has as its hard drive: its copy for the session, what is in it, and
//! where a state names it.

use std::fs::{self, File, FileTimes};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use flate2::Crc;

use crate::floppy;

/// The most that is copied for a session: a folder named by mistake can hold a whole disk.
const BYTES: u64 = 512 << 20;
const FILES: usize = 20_000;

/// What stands in a kept state for the folder of the session that saved it.
const NAMED: &[u8] = b"/the hard drive of this state";
/// The length of a path in a state.
const PATH: usize = 4096;

/// All that is in a folder, in an order that is always the same: each path from there, and whether
/// it is a folder. A link to a file counts as the file.
fn held(folder: &Path) -> Result<Vec<(PathBuf, bool)>, String> {
    let mut found = Vec::new();
    let mut left = vec![PathBuf::new()];
    while let Some(within) = left.pop() {
        let refused = |why: io::Error| format!("{}: {why}", folder.join(&within).display());
        for entry in fs::read_dir(folder.join(&within)).map_err(refused)? {
            let entry = entry.map_err(refused)?;
            let path = within.join(entry.file_name());
            let refused = |why: &str| Err(format!("{}: {why}", folder.join(&path).display()));
            let kind = match fs::metadata(entry.path()) {
                Ok(told) => told.file_type(),
                Err(why) => return refused(&why.to_string()),
            };
            if kind.is_dir() {
                // It could lead back to where it is.
                if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
                    return refused("a link to a folder is not followed");
                }
                left.push(path.clone());
            } else if !kind.is_file() {
                return refused("neither a file nor a folder");
            }
            found.push((path, kind.is_dir()));
            if found.len() > FILES {
                return Err(format!("it holds more than {FILES} files and folders"));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Copy a folder to a new one, with the dates of its files, which the machine can read.
pub fn copied(from: &Path, to: &Path) -> Result<(), String> {
    let refused = |why: String| format!("{}: {why}", from.display());
    if !fs::metadata(from)
        .map_err(|why| refused(why.to_string()))?
        .is_dir()
    {
        return Err(refused("not a folder".into()));
    }
    let held = held(from).map_err(refused)?;
    let sizes = held.iter().filter(|(_, folder)| !folder);
    let sizes = sizes.map(|(path, _)| fs::metadata(from.join(path)).map_or(0, |told| told.len()));
    if sizes.sum::<u64>() > BYTES {
        return Err(refused(format!("it holds more than {} MiB", BYTES >> 20)));
    }
    let copy = |path: &Path, folder: bool| {
        if folder {
            fs::create_dir(to.join(path))
        } else {
            fs::copy(from.join(path), to.join(path)).map(drop)
        }
    };
    let not_copied = |path: &Path, why| refused(format!("{}: not copied: {why}", path.display()));
    copy(Path::new(""), true).map_err(|why| not_copied(Path::new(""), why))?;
    for (path, folder) in &held {
        copy(path, *folder).map_err(|why| not_copied(path, why))?;
    }
    // A folder has the date of its last change: once it is full.
    for (path, _) in held.iter().rev() {
        let dated = || {
            let times = FileTimes::new().set_modified(fs::metadata(from.join(path))?.modified()?);
            File::open(to.join(path))?.set_times(times)
        };
        dated().map_err(|why| not_copied(path, why))?;
    }
    Ok(())
}

/// A sum of the names and the bytes of all that is in a folder.
pub fn sum(folder: &Path) -> Result<u32, String> {
    let mut sum = Crc::new();
    for (path, is_folder) in held(folder)? {
        let name = path.as_os_str().as_encoded_bytes();
        let refused = |why: io::Error| format!("{}: {why}", path.display());
        let mut bytes = Vec::new();
        if !is_folder {
            let mut file = File::open(folder.join(&path)).map_err(refused)?;
            file.read_to_end(&mut bytes).map_err(refused)?;
        }
        // Their lengths too: nothing can pass from one to the next.
        for length in [name.len(), usize::from(is_folder), bytes.len()] {
            sum.update(&(length as u64).to_le_bytes());
        }
        sum.update(name);
        sum.update(&bytes);
    }
    Ok(sum.sum())
}

/// The path of a program, as Hatari takes it, once it is found in the folder.
pub fn program(folder: &Path, path: &str) -> Result<String, String> {
    let (letter, names) = floppy::startable(path)?;
    let none = || format!("program: {path}: not on the hard drive");
    let children = |folder: &Path| -> Vec<PathBuf> {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect()
    };
    let named = |path: &Path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.to_ascii_uppercase()
    };
    // A folder that holds only folders named by a letter is as many drives.
    let first = children(folder);
    let drives = !first.is_empty()
        && first
            .iter()
            .all(|one| one.is_dir() && matches!(named(one).as_bytes(), [b'C'..=b'Z']));
    let mut at = match (drives, letter) {
        (true, _) => {
            let mine = first
                .into_iter()
                .find(|one| named(one) == letter.to_string());
            mine.ok_or_else(none)?
        }
        (false, 'C') => folder.to_path_buf(),
        _ => return Err(none()),
    };
    for name in names {
        let found = children(&at).into_iter().find(|one| named(one) == name);
        at = found.ok_or_else(none)?;
    }
    match fs::metadata(&at) {
        Ok(told) if told.is_file() && told.len() > 0 => Ok(path.to_ascii_uppercase()),
        _ => Err(none()),
    }
}

/// Have a state name another folder in place of one, wherever it does: the drive, the place where
/// the machine is in it, and each file that is open.
fn renamed(state: &mut [u8], from: &[u8], to: &[u8]) -> Result<(), String> {
    let mut at = 0;
    let mut times = 0;
    while let Some(found) = state[at..]
        .windows(from.len())
        .position(|held| held == from)
    {
        at += found;
        let field = &state[at + from.len()..];
        let rest = field.iter().position(|byte| *byte == 0);
        let rest = field[..rest.unwrap_or(PATH).min(field.len())].to_vec();
        let whole = [to, &rest].concat();
        let length = whole.len().max(from.len() + rest.len()) + 1;
        if length > PATH || at + length > state.len() {
            return Err("a path of its hard drive is too long".into());
        }
        state[at..at + length].fill(0);
        state[at..at + whole.len()].copy_from_slice(&whole);
        at += length;
        times += 1;
    }
    // The settings name it, and so does the drive.
    if times < 2 {
        return Err("where it names its hard drive is not known".into());
    }
    Ok(())
}

/// Have a state that is kept name no folder of a session.
pub fn unnamed(state: &mut [u8], folder: &Path) -> Result<(), String> {
    renamed(state, folder.as_os_str().as_encoded_bytes(), NAMED)
}

/// Have a kept state name the folder of this session.
pub fn named(state: &mut [u8], folder: &Path) -> Result<(), String> {
    renamed(state, NAMED, folder.as_os_str().as_encoded_bytes())
}

/// A file of the folder that a process has open to write, by its path from there.
pub fn written(process: u32, folder: &Path) -> Option<PathBuf> {
    let open = fs::read_dir(format!("/proc/{process}/fd")).ok()?;
    open.flatten().find_map(|fd| {
        let file = fs::read_link(fd.path()).ok()?;
        let file = file.strip_prefix(folder).ok()?.to_path_buf();
        let number = fd.file_name();
        let told = format!("/proc/{process}/fdinfo/{}", number.to_string_lossy());
        let told = fs::read_to_string(told).ok()?;
        let flags = told.lines().find_map(|line| line.strip_prefix("flags:"))?;
        let flags = i32::from_str_radix(flags.trim(), 8).ok()?;
        (flags & libc::O_ACCMODE != libc::O_RDONLY).then_some(file)
    })
}
