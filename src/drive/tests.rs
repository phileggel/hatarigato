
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
