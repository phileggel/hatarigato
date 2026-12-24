//! The session against a real Hatari. Run by name, with a ROM image:
//!
//!     TOS=/path/to/etos192us.img xvfb-run -a cargo test -- --ignored

mod common;

use std::env;
use std::fs;
use std::time::Duration;

use common::{Server, children, gone};
use serde_json::{Value, json};

/// The ROM image, absolute: the tests do not run where the command is typed.
fn tos() -> String {
    env::var("TOS").expect("$TOS names a ROM image")
}

fn started(request: Value) -> Server {
    let mut server = Server::start();
    server.handshake();
    server.call("start", request).unwrap();
    server
}

/// 720 KB with nothing on it.
fn blank_floppy(folder: &tempfile::TempDir) -> String {
    let floppy = folder.path().join("a disk.st");
    fs::write(&floppy, vec![0; 737_280]).unwrap();
    floppy.to_str().unwrap().into()
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_session_with_a_floppy_is_the_same_process_a_minute_later() {
    let held = tempfile::tempdir().unwrap();
    let request = json!({"tos": tos(), "floppy": blank_floppy(&held), "window": false});
    let mut server = started(request.clone());
    let pids = children(server.child.id());
    assert_eq!(pids.len(), 1);
    std::thread::sleep(Duration::from_secs(60));
    let refused = server.call("start", request).unwrap_err();
    assert_eq!(refused, "a session is already up: stop it first");
    assert_eq!(children(server.child.id()), pids);
    let stopped = server.call("stop", json!({})).unwrap();
    assert_eq!(stopped, json!({"ended": "quit", "status": "exit code 0"}));
    assert!(gone(pids[0]));
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn hidden_it_needs_no_display_and_shown_it_opens_one() {
    let nowhere = [("DISPLAY", ""), ("WAYLAND_DISPLAY", "")];
    let mut server = Server::start_with(&nowhere);
    server.handshake();
    server
        .call("start", json!({"tos": tos(), "window": false}))
        .unwrap();

    let mut server = started(json!({"tos": tos(), "machine": "megast", "memory_kib": 4096}));
    assert_eq!(server.call("stop", json!({})).unwrap()["ended"], "quit");

    // A display that cannot be opened is a refusal, and not a hidden window.
    let mut server = Server::start_with(&[("DISPLAY", ":7777"), ("WAYLAND_DISPLAY", "")]);
    server.handshake();
    let refused = server.call("start", json!({"tos": tos()})).unwrap_err();
    assert!(
        refused.contains("Hatari did not start: exit code 255"),
        "{refused}"
    );
    assert!(refused.contains("not available"), "{refused}");
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn what_hatari_would_not_take_as_asked_is_refused() {
    let held = tempfile::tempdir().unwrap();
    let text = held.path().join("a.txt");
    fs::write(&text, "no disk").unwrap();
    let mut server = Server::start();
    server.handshake();
    for (request, reason) in [
        (json!({"floppy": text}), "did not take the floppy image"),
        (json!({"memory_kib": 3333}), "Invalid memory size"),
        (json!({"memory_kib": 4}), "4 KiB is no size"),
        // EmuTOS for the ST on a Falcon: Hatari would go on as an ST.
        (json!({"machine": "falcon"}), "Hatari does not answer"),
    ] {
        let mut request = request;
        request["tos"] = json!(tos());
        request["window"] = json!(false);
        let refused = server.call("start", request).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
        assert!(!refused.contains("hatarigato-"), "{refused}");
    }
    assert!(children(server.child.id()).is_empty());
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn the_frozen_machine_does_not_move_and_the_resumed_one_does() {
    let mut server = started(json!({"tos": tos(), "window": false}));
    // EmuTOS waits at its desktop, in a loop that reads the time.
    std::thread::sleep(Duration::from_secs(2));
    let mut seen = Vec::new();
    for _ in 0..2 {
        server.call("freeze", json!({})).unwrap();
        for _ in 0..2 {
            seen.push(server.call("registers", json!({})).unwrap());
            std::thread::sleep(Duration::from_secs(1));
        }
        server.call("resume", json!({})).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(seen[0], seen[1]);
    assert_ne!(seen[1], seen[2]);
    assert_eq!(seen[2], seen[3]);
    // The ROM of this image is at 0xfc0000, and the machine runs in it.
    let pc = seen[0]["pc"].as_str().unwrap();
    assert!(pc.starts_with("0x00fc"), "{pc}");

    for _ in 0..100 {
        server.call("freeze", json!({})).unwrap();
        server.call("registers", json!({})).unwrap();
        server.call("resume", json!({})).unwrap();
    }
    server.call("freeze", json!({})).unwrap();
    let stopped = server.call("stop", json!({})).unwrap();
    assert_eq!(stopped, json!({"ended": "quit", "status": "exit code 0"}));
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn memory_reads_the_same_twice_and_holds_what_is_written() {
    let mut server = started(json!({"tos": tos(), "window": false}));
    std::thread::sleep(Duration::from_secs(2));
    server.call("freeze", json!({})).unwrap();
    let mut read = |address: &str, length: usize| {
        let request = json!({"address": address, "length": length});
        server
            .call("read_memory", request)
            .map(|read| read["bytes"].clone())
    };
    let counter = read("0x4ba", 4).unwrap();
    let all = read("0x0", 1024 * 1024).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(read("0x4ba", 4).unwrap(), counter);
    assert_eq!(read("0x0", 1024 * 1024).unwrap(), all);

    // The ROM is the image, at the place its header gives.
    let image = fs::read(tos()).unwrap();
    let start: String = image[..48].iter().map(|b| format!("{b:02x}")).collect();
    let base = u32::from_be_bytes(image[8..12].try_into().unwrap());
    assert_eq!(read(&format!("{base:#x}"), 48).unwrap(), start);
    let refused = read(&format!("{:#x}", base as usize + image.len()), 1).unwrap_err();
    assert!(refused.contains("nor in ROM"), "{refused}");
    // Hatari would answer zeros.
    let refused = read("0x100000", 1).unwrap_err();
    assert!(refused.contains("is not all in RAM"), "{refused}");

    // Far more than one command of the debugger takes, and from an odd address.
    let long: String = (0..5000u32)
        .map(|n| format!("{:02x}", n * 7 % 251))
        .collect();
    let write = |address: &str| json!({"address": address, "bytes": long});
    assert_eq!(
        server.call("write_memory", write("0x70001")).unwrap(),
        json!({"address": "0x00070001", "length": 5000})
    );
    let request = json!({"address": "0x70001", "length": 5000});
    let back = server.call("read_memory", request).unwrap();
    assert_eq!(back["bytes"], long.as_str());
    let refused = server.call("write_memory", write(&format!("{base:#x}")));
    assert!(refused.unwrap_err().contains("is not all in RAM"));

    server.call("resume", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    server.call("freeze", json!({})).unwrap();
    let request = json!({"address": "0x4ba", "length": 4});
    let later = server.call("read_memory", request).unwrap();
    assert_ne!(later["bytes"], counter);
}
