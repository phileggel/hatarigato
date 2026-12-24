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
    let read = |server: &mut Server, address: &str, length: usize| {
        let request = json!({"address": address, "length": length});
        server
            .call("read_memory", request)
            .map(|read| read["bytes"].clone())
    };
    let counter = read(&mut server, "0x4ba", 4).unwrap();
    let all = read(&mut server, "0x0", 1024 * 1024).unwrap();
    let held = tempfile::tempdir().unwrap();
    let file = held.path().join("all.bin");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(read(&mut server, "0x4ba", 4).unwrap(), counter);
    assert_eq!(read(&mut server, "0x0", 1024 * 1024).unwrap(), all);
    let kept = json!({"address": "0x0", "length": 1024 * 1024, "file": file});
    let done = server.call("read_memory", kept).unwrap();
    assert_eq!(
        done,
        json!({"address": "0x00000000", "length": 1024 * 1024})
    );
    let kept: String = fs::read(&file)
        .unwrap()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(all == kept.as_str());

    // The ROM is the image, at the place its header gives.
    let image = fs::read(tos()).unwrap();
    let start: String = image[..48].iter().map(|b| format!("{b:02x}")).collect();
    let base = u32::from_be_bytes(image[8..12].try_into().unwrap());
    assert_eq!(read(&mut server, &format!("{base:#x}"), 48).unwrap(), start);
    let refused = read(
        &mut server,
        &format!("{:#x}", base as usize + image.len()),
        1,
    )
    .unwrap_err();
    assert!(refused.contains("nor in ROM"), "{refused}");
    // Hatari would answer zeros.
    let refused = read(&mut server, "0x100000", 1).unwrap_err();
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

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn the_machine_stops_where_its_condition_is_met_or_at_its_limit() {
    let mut server = started(json!({"tos": tos(), "window": false}));
    std::thread::sleep(Duration::from_secs(2));
    server.call("freeze", json!({})).unwrap();
    // The handler of the 200 Hz timer: the vector at $114 names it.
    let long = |server: &mut Server, address: &str| {
        let request = json!({"address": address, "length": 4});
        let bytes = server.call("read_memory", request).unwrap()["bytes"].clone();
        u32::from_str_radix(bytes.as_str().unwrap(), 16).unwrap()
    };
    let handler = long(&mut server, "0x114");
    let mut ticks = Vec::new();
    for _ in 0..2 {
        let until = json!({"condition": format!("pc = ${handler:x}"), "frames": 50});
        assert_eq!(
            server.call("run_until", until).unwrap(),
            json!({"state": "frozen", "met": true})
        );
        let registers = server.call("registers", json!({})).unwrap();
        assert_eq!(registers["pc"], format!("0x{handler:08x}"));
        ticks.push(long(&mut server, "0x4ba"));
    }
    assert_eq!(ticks[0] + 1, ticks[1]);

    // The machine counts its own frames at $466.
    let mut frames = Vec::new();
    for _ in 0..3 {
        let never = json!({"condition": "pc = 1", "frames": 50});
        assert_eq!(
            server.call("run_until", never).unwrap(),
            json!({"state": "frozen", "met": false})
        );
        frames.push(long(&mut server, "0x466"));
    }
    assert_eq!([frames[0] + 50, frames[1] + 50], [frames[1], frames[2]]);

    // Longer than Hatari may take to answer.
    let never = json!({"condition": "pc = 1", "frames": 600});
    assert_eq!(server.call("run_until", never).unwrap()["met"], false);

    for (condition, said) in [
        ("nonsense = 1", "invalid variable/register/symbol name"),
        ("pc", "condition comparison missing"),
        ("all", "condition comparison missing"),
    ] {
        let request = json!({"condition": condition, "frames": 1});
        let refused = server.call("run_until", request.clone()).unwrap_err();
        assert!(refused.contains(said), "{refused}");
        assert_eq!(server.call("run_until", request).unwrap_err(), refused);
        // Hatari's last word points at the fault.
        let last = refused.lines().last().unwrap();
        assert!(last.trim_start().starts_with("^-"), "{refused}");
        assert!(!refused.contains(":once"), "{refused}");
    }
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_loaded_state_is_the_saved_one_and_goes_on_alike() {
    let held = tempfile::tempdir().unwrap();
    // With a floppy the machine is caught while it reads it, and what comes next varies.
    for floppy in [true, false] {
        let file = json!({"file": held.path().join(format!("a state {floppy}.sav"))});
        let mut request = json!({"tos": tos(), "window": false});
        if floppy {
            request["floppy"] = json!(blank_floppy(&held));
        }
        // All there is to read, and what the machine makes of it over many interrupts.
        let look = |server: &mut Server| {
            let ram = json!({"address": "0x0", "length": 1024 * 1024});
            let mut seen = vec![
                server.call("read_memory", ram).unwrap(),
                server.call("hardware", json!({})).unwrap(),
                server.call("registers", json!({})).unwrap(),
            ];
            for _ in 0..if floppy { 0 } else { 30 } {
                let until = json!({"condition": "($4ba).l ! ($4ba).l", "frames": 50});
                assert_eq!(server.call("run_until", until).unwrap()["met"], true);
                seen.push(server.call("registers", json!({})).unwrap());
            }
            seen
        };
        let write = |bytes| json!({"address": "0x70000", "bytes": bytes});
        let mut server = started(request.clone());
        std::thread::sleep(Duration::from_secs(2));
        server.call("freeze", json!({})).unwrap();
        server.call("write_memory", write("1234")).unwrap();
        server.call("save_state", file.clone()).unwrap();
        let first = look(&mut server);
        server.call("write_memory", write("ffff")).unwrap();
        server.call("load_state", file.clone()).unwrap();
        assert!(look(&mut server) == first);
        server.call("stop", json!({})).unwrap();

        let mut server = started(request);
        server.call("freeze", json!({})).unwrap();
        server.call("load_state", file).unwrap();
        assert!(look(&mut server) == first);
        // The loaded machine still takes orders.
        server.call("resume", json!({})).unwrap();
        server.call("freeze", json!({})).unwrap();
        assert_eq!(server.call("stop", json!({})).unwrap()["ended"], "quit");
    }
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_refused_save_or_load_costs_nothing() {
    let held = tempfile::tempdir().unwrap();
    let path = |name: &str| held.path().join(name);
    std::fs::copy(tos(), path("a.img")).unwrap();
    let mut server = started(json!({"tos": path("a.img"), "window": false}));
    server.call("freeze", json!({})).unwrap();
    for _ in 0..2 {
        let nowhere = json!({"file": path("nowhere/a.sav")});
        let refused = server.call("save_state", nowhere).unwrap_err();
        assert!(refused.contains("not written"), "{refused}");
    }
    let file = json!({"file": path("a.sav")});
    server.call("save_state", file.clone()).unwrap();
    server.call("stop", json!({})).unwrap();

    // Hatari opens the ROM image again where it was, and does not live without it.
    std::fs::rename(path("a.img"), path("b.img")).unwrap();
    let mut server = started(json!({"tos": path("b.img"), "window": false}));
    server.call("freeze", json!({})).unwrap();
    let refused = server.call("load_state", file.clone()).unwrap_err();
    assert!(refused.contains("a.img: No such file"), "{refused}");
    server.call("registers", json!({})).unwrap();
    std::fs::write(path("a.img"), "another").unwrap();
    let refused = server.call("load_state", file.clone()).unwrap_err();
    assert!(
        refused.contains("a.img is no longer the ROM image"),
        "{refused}"
    );
    std::fs::copy(path("b.img"), path("a.img")).unwrap();
    server.call("load_state", file).unwrap();
    server.call("registers", json!({})).unwrap();
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_script_replays_the_same_from_a_saved_state() {
    let held = tempfile::tempdir().unwrap();
    let file = json!({"file": held.path().join("a.sav")});
    let mut server = started(json!({"tos": tos(), "window": false}));
    std::thread::sleep(Duration::from_secs(2));
    server.call("freeze", json!({})).unwrap();
    server.call("save_state", file.clone()).unwrap();
    let text = r#"
        local seen = {}
        for i = 1, 20 do
            assert(run_until("($4ba).l ! ($4ba).l", 50))
            seen[i] = registers()
            seen[i].ticks = string.unpack(">I4", read_memory(0x4ba, 4))
        end
        write_memory(0x70000, "\x12\x34")
        seen.last = nil
        return {seen = seen, mode = hardware()[0xff8260], held = read_memory(0x70000, 2):byte(2)}"#;
    let first = server.call("script", json!({ "script": text })).unwrap();
    assert_eq!(first["returned"]["held"], 0x34);
    assert_eq!(first["returned"]["mode"], 0);
    let ticks = |n: usize| first["returned"]["seen"][n]["ticks"].as_u64().unwrap();
    assert!(ticks(19) > ticks(0));
    server.call("load_state", file).unwrap();
    assert_eq!(
        server.call("script", json!({ "script": text })).unwrap(),
        first
    );
    // One that calls without an end is stopped, and the session goes on.
    let ever = json!({"script": "\nwhile true do read_memory(0, 1) end"});
    let refused = server.call("script", ever).unwrap_err();
    let why = "script:2: the script makes more than 10000 calls\nThe machine is frozen.";
    assert_eq!(refused, why);
    server.call("registers", json!({})).unwrap();
}
