//! The folder that the machine has as its hard drive: its copy for the session, what is in it, and
//! where a state names it.

use std::collections::HashMap;
use std::fs::{self, File, FileTimes};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::Crc;

use crate::floppy;

/// The most that is copied for a session: a folder named by mistake can hold a whole disk.
const BYTES: u64 = 512 << 20;
const FILES: usize = 20_000;

/// What stands in a kept state for the folder of the session that saved it.
const NAMED: &[u8] = b"/the hard drive of this state";
/// The room that Hatari has for a path of the drive, with the zero that ends it: a file that is
/// open has no more in a state.
const PATH: usize = 256;

/// Set once nobody waits for the work any more.
fn waited_for(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    Ok(())
}

/// All that is in a folder, in an order that is always the same: each path from there, and whether
/// it is a folder. A link to a file counts as the file.
fn held(folder: &Path, stop: &AtomicBool) -> Result<Vec<(PathBuf, bool)>, String> {
    let mut found = Vec::new();
    let mut left = vec![PathBuf::new()];
    while let Some(within) = left.pop() {
        let refused = |why: io::Error| format!("{}: {why}", folder.join(&within).display());
        for entry in fs::read_dir(folder.join(&within)).map_err(refused)? {
            waited_for(stop)?;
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

/// The name that the machine sees for a file: 8 and 3 characters, in capitals, with a sign in place
/// of what none can hold.
fn seen(path: &Path) -> PathBuf {
    let one = |part: &str, most: usize| -> String {
        let fits = |c: char| c.is_ascii_graphic() && !r#"."/\[]:;,|=+<>*?"#.contains(c);
        let signs = part.chars().take(most);
        let signs = signs.map(|c| if fits(c) { c.to_ascii_uppercase() } else { '+' });
        signs.collect()
    };
    let names = path.iter().map(|name| {
        let name = name.to_string_lossy();
        match name.rsplit_once('.') {
            Some((name, end)) => format!("{}.{}", one(name, 8), one(end, 3)),
            None => one(&name, 8),
        }
    });
    names.collect()
}

/// Refuse what the machine would not see, or not open, with nothing to tell it.
fn all_seen(held: &[(PathBuf, bool)], to: &Path) -> Result<(), String> {
    let mut names = HashMap::new();
    for (path, _) in held {
        if to.join(path).as_os_str().len() >= PATH {
            return Err(format!(
                "{}: the path is too long for Hatari",
                path.display()
            ));
        }
        // It lists no name that starts with a point.
        if path.iter().any(|name| name.as_encoded_bytes()[0] == b'.') {
            continue;
        }
        if let Some(other) = names.insert(seen(path), path) {
            let (one, other) = (other.display(), path.display());
            return Err(format!(
                "{one} and {other} have the same name for the machine"
            ));
        }
    }
    Ok(())
}

/// Copy a folder to a new one, with the dates of its files, which the machine can read.
pub fn copied(from: &Path, to: &Path, stop: &AtomicBool) -> Result<(), String> {
    let refused = |why: String| format!("{}: {why}", from.display());
    if !fs::metadata(from)
        .map_err(|why| refused(why.to_string()))?
        .is_dir()
    {
        return Err(refused("not a folder".into()));
    }
    let held = held(from, stop).map_err(refused)?;
    all_seen(&held, to).map_err(refused)?;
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
        waited_for(stop)?;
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
pub fn sum(folder: &Path, stop: &AtomicBool) -> Result<u32, String> {
    let mut sum = Crc::new();
    for (path, is_folder) in held(folder, stop)? {
        let name = path.as_os_str().as_encoded_bytes();
        let refused = |why: io::Error| format!("{}: {why}", path.display());
        // Their lengths too: nothing can pass from one to the next.
        sum.update(&(name.len() as u64).to_le_bytes());
        sum.update(name);
        sum.update(&[u8::from(is_folder)]);
        let mut length = 0;
        if !is_folder {
            let mut file = File::open(folder.join(&path)).map_err(refused)?;
            let mut bytes = vec![0; 1 << 16];
            loop {
                waited_for(stop)?;
                let read = file.read(&mut bytes).map_err(refused)?;
                if read == 0 {
                    break;
                }
                sum.update(&bytes[..read]);
                length += read as u64;
            }
        }
        sum.update(&length.to_le_bytes());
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
    // A folder that holds only names of one letter is as many drives. Hatari passes over a hidden
    // name, and does not look whether the others are folders.
    let mut first = children(folder);
    first.retain(|one| !named(one).starts_with('.'));
    let one_letter = |one| matches!(named(one).as_bytes(), [b'C'..=b'Z']);
    let drives = !first.is_empty() && first.iter().all(|one| one_letter(one));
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

/// The files of the folder that a process has open.
pub fn open(process: u32, folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for fd in fs::read_dir(format!("/proc/{process}/fd"))? {
        match fs::read_link(fd?.path()) {
            Ok(file) if file.starts_with(folder) => found.push(file),
            Ok(_) => {}
            // Closed since the list was read.
            Err(why) if why.kind() == ErrorKind::NotFound => {}
            Err(why) => return Err(why),
        }
    }
    Ok(found)
}

/// Have a state open this file again as it is. Hatari writes at once what the machine does, and
/// opens a file again as it was first opened: one that the machine made would be emptied. False
/// when the state does not name the file.
pub fn kept_open(state: &mut [u8], file: &Path) -> bool {
    let name = [file.as_os_str().as_encoded_bytes(), b"\0"].concat();
    let places = state.windows(name.len()).enumerate();
    let places = places.filter(|(_, held)| *held == name).map(|(at, _)| at);
    let mut found = false;
    for at in places.collect::<Vec<_>>() {
        // How it was opened comes before its name, with four bytes between them.
        let Some(way) = at.checked_sub(8).map(|from| &mut state[from..from + 3]) else {
            continue;
        };
        if way == b"wb+" {
            way[0] = b'r';
        }
        found |= way.starts_with(b"rb");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_the_machine_would_not_see_whole_is_refused() {
        let all = |names: &[&str]| {
            let held: Vec<_> = names.iter().map(|name| (name.into(), false)).collect();
            all_seen(&held, Path::new("/to"))
        };
        all(&[
            "README.TXT",
            "readme.doc",
            "A/README.TXT",
            "README",
            ".a",
            ".A",
        ])
        .unwrap();
        for clash in [
            ["README.TXT", "readme.txt"],
            ["long names 1.txt", "long names 2.txt"],
            ["A.TEXT", "A.TEX"],
            ["a+b", "a,b"],
        ] {
            let refused = all(&clash).unwrap_err();
            assert!(refused.contains("the same name"), "{refused}");
        }
        all(&[&"a".repeat(251)]).unwrap();
        let refused = all(&[&"a".repeat(252)]).unwrap_err();
        assert!(refused.contains("too long"), "{refused}");
    }

    #[test]
    fn a_path_that_has_no_room_is_not_written_over_the_next() {
        let mut state = vec![0; 1024];
        let file = [NAMED, b"/A.TXT"].concat();
        for at in [0, 256] {
            state[at..at + file.len()].copy_from_slice(&file);
        }
        let long = PathBuf::from(format!("/{}", "a".repeat(249)));
        let refused = named(&mut state.clone(), &long).unwrap_err();
        assert!(refused.contains("too long"), "{refused}");
        let fits = PathBuf::from(format!("/{}", "a".repeat(248)));
        assert!(fits.join("A.TXT").as_os_str().len() < PATH);
        named(&mut state, &fits).unwrap();
        let file = [fits.as_os_str().as_encoded_bytes(), b"/A.TXT\0"].concat();
        assert!(state.starts_with(&file) && state[256..].starts_with(&file));
    }

    #[test]
    fn a_work_that_nobody_waits_for_stops() {
        let held = tempfile::tempdir().unwrap();
        fs::write(held.path().join("A"), "a").unwrap();
        let stopped = AtomicBool::new(true);
        assert_eq!(sum(held.path(), &stopped).unwrap_err(), "cancelled");
        let to = held.path().join("to");
        copied(held.path(), &to, &stopped).unwrap_err();
        assert!(!to.exists());
    }
}
