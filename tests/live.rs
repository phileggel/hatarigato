//! The session against a real Hatari. Run by name, with a ROM image:
//!
//!     TOS=/path/to/etos192us.img xvfb-run -a cargo test -- --ignored

mod common;

use std::env;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use common::{Server, children, gone};
use serde_json::{Value, json};

/// For a test that opens a window, for as long as it lasts: another window that opens over it takes
/// the pointer from it, and Hatari has the machine's mouse move.
fn alone() -> MutexGuard<'static, ()> {
    static DISPLAY: Mutex<()> = Mutex::new(());
    DISPLAY.lock().unwrap_or_else(PoisonError::into_inner)
}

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
    let _alone = alone();
    let nowhere = [("DISPLAY", ""), ("WAYLAND_DISPLAY", "")];
    let mut server = Server::start_with(&nowhere);
    server.handshake();
    server
        .call("start", json!({"tos": tos(), "window": false}))
        .unwrap();

    let mut server = started(json!({"tos": tos(), "machine": "megast", "memory_kib": 4096}));
    assert_eq!(server.call("stop", json!({})).unwrap()["ended"], "quit");

    // With no display at all, the mouse has the virtual one that the documents name.
    let mut command = Command::new("xvfb-run");
    command
        .args(["-a", env!("CARGO_BIN_EXE_hatarigato")])
        .envs(nowhere);
    let mut server = Server::start_by(command);
    server.handshake();
    server.call("start", json!({"tos": tos()})).unwrap();
    std::thread::sleep(Duration::from_secs(4));
    // Where EmuTOS keeps its pointer is another test's: the machine is told, or it is an error.
    server
        .call("move_mouse", json!({"x": 20, "y": 10}))
        .unwrap();
    server
        .call("mouse_button", json!({"button": "left", "action": "click"}))
        .unwrap();
    server.call("stop", json!({})).unwrap();

    // Ended by a signal, it leaves no display when `bash` runs it, as the README says.
    let mut command = Command::new("bash");
    command
        .args(["/usr/bin/xvfb-run", "-a", env!("CARGO_BIN_EXE_hatarigato")])
        .envs(nowhere);
    let mut server = Server::start_by(command);
    server.handshake();
    let script = server.child.id();
    let started = children(script);
    assert_eq!(started.len(), 2, "the display and the server");
    // SAFETY: the script is not reaped yet, so its pid is still its own.
    unsafe { libc::kill(script as i32, libc::SIGTERM) };
    server.close_stdin();
    for pid in started {
        assert!(gone(pid), "a display or a server is left");
    }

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
    server.call("freeze", json!({})).unwrap();
    let mut seen = Vec::new();
    for _ in 0..2 {
        seen.push(server.call("registers", json!({})).unwrap());
        std::thread::sleep(Duration::from_secs(1));
    }
    assert_eq!(seen[0], seen[1]);
    // On a busy computer it can take a while to move.
    let moved = (0..50).any(|_| {
        server.call("resume", json!({})).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        server.call("freeze", json!({})).unwrap();
        server.call("registers", json!({})).unwrap() != seen[0]
    });
    assert!(moved);
    server.call("resume", json!({})).unwrap();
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
        assert_eq!(
            server.call("run_until", json!({"frames": 50})).unwrap(),
            json!({"state": "frozen", "met": false})
        );
        frames.push(long(&mut server, "0x466"));
    }
    assert_eq!([frames[0] + 50, frames[1] + 50], [frames[1], frames[2]]);

    // Longer than the 10 seconds that Hatari may take to answer, however fast this computer is.
    let mut run = |frames: u32| {
        let begun = Instant::now();
        let never = json!({"condition": "pc = 1", "frames": frames});
        assert_eq!(server.call("run_until", never).unwrap()["met"], false);
        begun.elapsed().as_secs_f64()
    };
    let mut frames = 3000;
    loop {
        let took = run(frames);
        if took > 10.5 {
            break;
        }
        assert!(frames < 65535, "{frames} frames in {took} seconds");
        frames = (f64::from(frames) * 17.0 / took).min(65535.0) as u32;
    }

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

/// A state that a Hatari of its own saves, as a user has it do, two seconds after its start.
fn saved_by_hatari(folder: &std::path::Path, name: &str, options: &[&str]) -> PathBuf {
    let (fifo, state) = (folder.join(format!("{name}.fifo")), folder.join(name));
    let mut hatari = Command::new("hatari")
        .args(["--tos", &tos(), "--sound", "off", "--confirm-quit", "off"])
        .args(options)
        .arg("--cmd-fifo")
        .arg(&fifo)
        .current_dir(folder)
        .envs([
            ("HOME", folder.to_str().unwrap()),
            ("SDL_VIDEODRIVER", "dummy"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(2));
    fs::write(&fifo, "hatari-debug b pc < $80000001 :once\n").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let orders = format!("w $70000 $12 $34\nstatesave {name}\nquit\n");
    hatari
        .stdin
        .take()
        .unwrap()
        .write_all(orders.as_bytes())
        .unwrap();
    assert!(hatari.wait().unwrap().success());
    state
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_state_that_hatari_saved_by_itself_is_taken_and_kept() {
    let held = tempfile::tempdir().unwrap();
    let path = |name: &str| held.path().join(name);
    // Hatari writes back only a floppy whose first sector says how it is made.
    let floppy = blank_floppy(&held);
    let mut blank = fs::read(&floppy).unwrap();
    blank[11..30].copy_from_slice(&[
        0, 2, 2, 1, 0, 2, 112, 0, 0xa0, 5, 0xf9, 5, 0, 9, 0, 2, 0, 0, 0,
    ]);
    fs::write(&floppy, &blank).unwrap();
    let st = ["--machine", "st", "--memsize", "1024"];
    let by_hand = saved_by_hatari(
        held.path(),
        "hand",
        &[&st[..], &["--disk-a", &floppy, "--blitter", "on"]].concat(),
    );
    let mut server = started(json!({"tos": tos(), "window": false}));
    server.call("freeze", json!({})).unwrap();
    server
        .call(
            "write_memory",
            json!({"address": "0x70000", "bytes": "aaaa"}),
        )
        .unwrap();

    // What is refused leaves the session as it was.
    let sound = fs::read(&by_hand).unwrap();
    fs::write(path("short"), &sound[..sound.len() / 2]).unwrap();
    fs::write(path("text"), "a text").unwrap();
    // A disk named by mistake is not read whole, nor what a small file unpacks to.
    let vast = fs::File::create(path("disk")).unwrap();
    vast.set_len(1 << 30).unwrap();
    let mut zeros = Command::new("gzip");
    zeros.stdin(fs::File::open(path("disk")).unwrap());
    zeros.stdout(fs::File::create(path("zeros")).unwrap());
    assert!(zeros.status().unwrap().success());
    server
        .call("save_state", json!({"file": path("ours")}))
        .unwrap();
    let before = server.call("registers", json!({})).unwrap();
    fs::create_dir(path("folder")).unwrap();
    let folder = path("folder");
    // Each takes some seconds: all at once.
    let others: [(&str, Vec<&str>, &str); 4] = [
        (
            "mega",
            vec!["--machine", "megast", "--memsize", "1024"],
            "it is of another machine: megast",
        ),
        (
            "large",
            vec!["--machine", "st", "--memsize", "2048"],
            "it is of a memory of 2048 KiB",
        ),
        (
            "drive",
            [&st[..], &["--harddrive", folder.to_str().unwrap()]].concat(),
            "a folder as a hard drive",
        ),
        (
            "vdi",
            [&st[..], &["--vdi", "on"]].concat(),
            "its extended VDI resolution is 1",
        ),
    ];
    std::thread::scope(|all| {
        for (name, options, _) in &others {
            all.spawn(|| saved_by_hatari(held.path(), name, options));
        }
    });
    let others = others.map(|(name, _, why)| (path(name), why));
    for (file, why) in [
        (path("short"), "is damaged"),
        (path("text"), "it is no state of Hatari"),
        (path("disk"), "it is no state of Hatari"),
        (path("zeros"), "it is too large"),
        (path("ours"), "`load_state` is what takes it"),
        (path("none"), "No such file"),
    ]
    .into_iter()
    .chain(others)
    {
        let refused = server
            .call("import_state", json!({ "file": file }))
            .unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert_eq!(server.call("registers", json!({})).unwrap(), before);
    }
    let status = fs::read_to_string(format!("/proc/{}/status", server.child.id())).unwrap();
    let most = status.lines().find(|line| line.starts_with("VmHWM"));
    let most = most.unwrap().split_whitespace().nth(1).unwrap();
    assert!(most.parse::<u64>().unwrap() < 300_000, "it took {most} KiB");
    let read = |server: &mut Server| {
        let word = json!({"address": "0x70000", "length": 2});
        server.call("read_memory", word).unwrap()["bytes"].clone()
    };
    assert_eq!(read(&mut server), "aaaa");
    let refused = server
        .call("load_state", json!({"file": by_hand}))
        .unwrap_err();
    assert!(refused.contains("`import_state` takes one"), "{refused}");

    let done = server
        .call("import_state", json!({"file": by_hand}))
        .unwrap();
    assert_eq!(done["state"], "frozen");
    assert_eq!(done["rom_bytes_changed"], 0);
    let settings = done["settings"].as_array().unwrap();
    let blitter = json!({"name": "blitter", "value": 1, "was": 0});
    assert!(settings.contains(&blitter), "{settings:?}");
    assert_eq!(read(&mut server), "1234");

    // The machine writes on its floppy, and the user's file is not changed: a sector from $70000,
    // with XBIOS Flopwr, from a routine that the timer's vector starts.
    let writes = r#"write_memory(0x71000, "\x08\xb8\x00\x05\xfa\x11\x46\xfc\x23\x00"
            .. "\x3f\x3c\x00\x01\x42\x67\x42\x67\x3f\x3c\x00\x01"
            .. "\x42\x67\x42\xa7\x48\x79\x00\x07\x00\x00\x3f\x3c\x00\x09\x4e\x4e\x60\xfe")
        local vector = read_memory(0x114, 4)
        write_memory(0x114, "\x00\x07\x10\x00")
        assert(run_until("pc = $71000", 50))
        write_memory(0x114, vector)
        assert(run_until("pc = $71026", 1000))
        return registers().d0"#;
    let done = server.call("script", json!({"script": writes})).unwrap();
    assert_eq!(done["returned"], 0);
    let kept = json!({"file": path("kept")});
    server.call("save_state", kept.clone()).unwrap();
    server.call("stop", json!({})).unwrap();
    assert!(fs::read(&floppy).unwrap() == blank);

    let mut server = started(json!({"tos": tos(), "window": false}));
    server.call("freeze", json!({})).unwrap();
    server.call("load_state", kept).unwrap();
    assert_eq!(read(&mut server), "1234");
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

/// A program for $70000, which the timer's vector starts. For ever: keep each byte that the
/// keyboard chip sends from $61000 on, and add the moves of the mouse to the words at $60000.
const LISTENS: &str = "\\x41\\xf9\\x00\\x06\\x10\\x00\\x61\\x20\\x02\\x00\\x00\\xfc\\x0c\\x00\\x00\\xf8\\x66\\xf4\
    \\x61\\x14\\x48\\x80\\xd1\\x79\\x00\\x06\\x00\\x00\\x61\\x0a\\x48\\x80\\xd1\\x79\\x00\\x06\\x00\\x02\\x60\\xde\
    \\x08\\x38\\x00\\x00\\xfc\\x00\\x67\\xf8\\x10\\x38\\xfc\\x02\\x10\\xc0\\x4e\\x75";

#[test]
#[ignore = "needs a ROM image in $TOS and a display"]
fn a_script_plays_a_scenario_that_the_machine_receives() {
    let _alone = alone();
    let held = tempfile::tempdir().unwrap();
    let floppy = |name: &str, mark: u8| {
        let mut held_there = vec![0; 720 * 1024];
        held_there[11..30].copy_from_slice(&[
            0, 2, 2, 1, 0, 2, 112, 0, 0xa0, 5, 0xf9, 5, 0, 9, 0, 2, 0, 0, 0,
        ]);
        held_there[64] = mark;
        let file = held.path().join(name);
        fs::write(&file, held_there).unwrap();
        file
    };
    let first = floppy("first.st", 0x11);
    floppy("second.st", 0x22);
    let mut server = started(json!({"tos": tos(), "floppy": first}));
    std::thread::sleep(Duration::from_secs(4));

    // The timer's vector starts a routine that is no interrupt any more, and reads the first
    // sector to $60000 with XBIOS Floprd.
    let text = format!(
        r#"local here = "{}/"
        local function start(program)
            write_memory(0x70000, program)
            local vector = read_memory(0x114, 4)
            write_memory(0x114, "\x00\x07\x00\x00")
            assert(run_until("pc = $70000", 50))
            write_memory(0x114, vector)
        end
        insert_floppy(here .. "second.st")
        freeze()
        save_state(here .. "a.sav")
        write_memory(0x60040, "\x00")
        start("\x08\xb8\x00\x05\xfa\x11\x46\xfc\x23\x00\x3f\x3c\x00\x01\x42\x67\x42\x67\x3f\x3c\x00\x01"
            .. "\x42\x67\x42\xa7\x48\x79\x00\x06\x00\x00\x3f\x3c\x00\x08\x4e\x4e\x4f\xef\x00\x14\x60\xfe")
        assert(run_until("pc = $7002a", 500))
        local mark = read_memory(0x60040, 1):byte()
        load_state(here .. "a.sav")

        write_memory(0x60000, ("\x00"):rep(4))
        write_memory(0x61000, ("\x00"):rep(256))
        start("{LISTENS}")
        resume()
        press_key(0x39)
        point_mouse(100, 50, 0x60000, 0x60002)
        move_mouse(-40, 20)
        mouse_button("left", "press")
        mouse_button("left", "release")
        mouse_button("right", "click")
        freeze()
        local x, y = string.unpack(">i2i2", read_memory(0x60000, 4))
        local told, heads = {{read_memory(0x61000, 256):byte(1, 256)}}, {{}}
        local keys, i = {{told[1], told[2]}}, 3
        while told[i] >= 0xf8 do heads[#heads + 1] = told[i] & 3 i = i + 3 end
        capture(here .. "a.png")
        local pictures = capture_frames(here .. "frames", 3)
        return {{mark = mark, x = x, y = y, keys = keys, heads = heads, pictures = pictures,
                writes = capture_sound(here .. "a.txt", 3)}}"#,
        held.path().display()
    );
    let done = server.call("script", json!({"script": text})).unwrap();
    let done = &done["returned"];
    assert_eq!(done["mark"], 0x22);
    assert_eq!((&done["x"], &done["y"]), (&json!(60), &json!(70)));
    assert_eq!(done["keys"], json!([0x39, 0xb9]));
    let mut heads: Vec<_> = done["heads"].as_array().unwrap().clone();
    heads.dedup();
    assert_eq!(heads, [0, 2, 0, 1, 0]);
    let still = json!([{"file": "0001.png", "first": 1, "frames": 3}]);
    assert_eq!(done["pictures"], still);
    assert_eq!(done["writes"], 0);
    let png = fs::read(held.path().join("a.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    assert_eq!(fs::read(held.path().join("frames/0001.png")).unwrap(), png);
    assert_eq!(fs::read_to_string(held.path().join("a.txt")).unwrap(), "");

    // Cancelled with a button down, it leaves none, on a running machine or a frozen one.
    for ends in ["while true do end", "freeze() run_until('pc = 1', 60000)"] {
        let frozen = ends.starts_with("freeze");
        let _ = server.call("resume", json!({}));
        // This one is the client's own, for a drag, and stays.
        let own = |action: &str| json!({"button": "right", "action": action});
        server.call("mouse_button", own("press")).unwrap();
        let text = format!("mouse_button('left', 'press') {ends}");
        let call = json!({"name": "script", "arguments": {"script": text}});
        server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
        std::thread::sleep(Duration::from_secs(2));
        server.send(json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
        }));
        let other = if frozen { "resume" } else { "freeze" };
        server.call(other, json!({})).unwrap();
        if !frozen {
            server.call("resume", json!({})).unwrap();
        }
        let up = json!({"button": "left", "action": "release"});
        let refused = server.call("mouse_button", up).unwrap_err();
        assert_eq!(refused, "the button is not down");
        server.call("mouse_button", own("release")).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        server.call("freeze", json!({})).unwrap();
        let log = json!({"address": "0x61000", "length": 512});
        let log = server.call("read_memory", log).unwrap();
        let log = log["bytes"].as_str().unwrap().trim_end_matches('0');
        assert!(log.contains("fb"), "{log}");
        assert!(log.ends_with("f8"), "{log}");
    }
}

#[test]
#[ignore = "needs a ROM image in $TOS and a display"]
fn keys_and_mouse_given_to_a_frozen_machine_replay_the_same_on_a_busy_computer_too() {
    let _alone = alone();
    let held = tempfile::tempdir().unwrap();
    let path = |name: &str| held.path().join(name).to_str().unwrap().to_owned();
    let mut server = started(json!({"tos": tos()}));
    std::thread::sleep(Duration::from_secs(2));
    server.call("freeze", json!({})).unwrap();
    let ready = format!(
        r#"write_memory(0x60000, ("\x00"):rep(4)) write_memory(0x61000, ("\x00"):rep(256))
        write_memory(0x70000, "{LISTENS}")
        write_registers({{pc = 0x70000, sr = 0x2700}})
        save_state("{}")"#,
        path("a.sav")
    );
    server.call("script", json!({"script": ready})).unwrap();
    let plays = r#"local state, picture = ...
        load_state(state)
        run_until(3)
        press_key(0x39)
        press_key(0x1e, 1)
        point_mouse(100, 50, 0x60000, 0x60002)
        mouse_button("left", "press")
        run_until(4)
        move_mouse(-40, 20)
        mouse_button("left", "release")
        mouse_button("right", "click")
        mouse_button("left", "double")
        capture(picture)
        return {registers = registers(), told = {read_memory(0x61000, 256):byte(1, 256)},
                x = string.unpack(">i2", read_memory(0x60000, 2)),
                y = string.unpack(">i2", read_memory(0x60002, 2))}"#;
    let mut first = None;
    for run in 0..10 {
        // Half of them while each processor has more to do than it can.
        let busy: Vec<_> = (0..if run % 2 == 0 {
            0
        } else {
            2 * std::thread::available_parallelism().unwrap().get()
        })
            .map(|_| {
                let mut busy = std::process::Command::new("sh");
                busy.args(["-c", "while :; do :; done"]).spawn().unwrap()
            })
            .collect();
        let (picture, memory) = (path(&format!("{run}.png")), path(&format!("{run}.ram")));
        let call = json!({"script": plays, "values": [path("a.sav"), picture]});
        let done = server.call("script", call);
        for mut one in busy {
            one.kill().unwrap();
            one.wait().unwrap();
        }
        let done = done.unwrap();
        let all = json!({"address": "0x0", "length": 1 << 20, "file": memory});
        server.call("read_memory", all).unwrap();
        let seen = (done, fs::read(picture).unwrap(), fs::read(memory).unwrap());
        let first = first.get_or_insert_with(|| seen.clone());
        assert_eq!(seen.0, first.0, "run {run}");
        assert!(seen.1 == first.1, "run {run}: another picture");
        assert!(seen.2 == first.2, "run {run}: another memory");
    }
    let done = &first.unwrap().0["returned"];
    assert_eq!((&done["x"], &done["y"]), (&json!(60), &json!(70)));
    let told: Vec<u64> = serde_json::from_value(done["told"].clone()).unwrap();
    assert_eq!(told[..4], [0x39, 0xb9, 0x1e, 0x9e]);
    let mut heads: Vec<_> = told[4..].chunks(3).map(|packet| packet[0]).collect();
    heads.retain(|head| *head >= 0xf8);
    heads.dedup();
    let (none, left, right) = (0xf8, 0xfa, 0xf9);
    assert_eq!(
        heads,
        [none, left, none, right, none, left, none, left, none]
    );
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn the_code_that_ran_is_told_from_the_code_that_did_not() {
    let held = tempfile::tempdir().unwrap();
    let mut server = started(json!({"tos": tos(), "window": false}));
    std::thread::sleep(Duration::from_secs(2));
    // The timer's vector starts each program, for ever. The first jumps over $70004 to $70008,
    // and its longest instruction is there. The second is 3000 `nop`, more than a page of
    // Hatari's profile.
    let text = format!(
        r#"local here = "{}/"
        freeze()
        save_state(here .. "a.sav")
        local function ran(name, at, program, from, length)
            load_state(here .. "a.sav")
            write_memory(at, program)
            write_memory(0x114, string.pack(">I4", at))
            assert(run_until(("pc = $%x"):format(at), 50))
            return capture_code(here .. name, from, length, 3)
        end
        local branch = "\x70\x00\x67\x04\x4e\x71\x4e\x71\x23\xfc\x12\x34\x56\x78\x00\x06\x00\x00\x60\xec"
        local long = ("\x4e\x71"):rep(3000) .. "\x60\x00\xe8\x8e"
        return {{ran("one", 0x70000, branch, 0x70000, 0x1000), ran("two", 0x70000, branch, 0x70000, 0x1000),
                ran("part", 0x70000, branch, 0x7000a, 4), ran("long", 0x40000, long, 0x3f000, 0x10000),
                ran("none", 0x40000, long, 0x70000, 0x1000)}}"#,
        held.path().display()
    );
    let done = server.call("script", json!({"script": text})).unwrap();
    assert_eq!(done["returned"], json!([2, 2, 1, 1, 0]));
    let kept = |name: &str| fs::read_to_string(held.path().join(name)).unwrap();
    assert_eq!(
        kept("one"),
        "0x00070000 0x00070004\n0x00070008 0x00070014\n"
    );
    assert_eq!(kept("two"), kept("one"));
    assert_eq!(kept("part"), "0x0007000a 0x0007000e\n");
    assert_eq!(kept("long"), "0x00040000 0x00041774\n");
    assert_eq!(kept("none"), "");

    // The machine's own code, in ROM, is the same each time from the same state.
    let base = fs::read(tos()).unwrap()[8..12].to_vec();
    let base = u32::from_be_bytes(base.try_into().unwrap());
    for name in ["rom one", "rom two"] {
        let state = json!({"file": held.path().join("a.sav")});
        server.call("load_state", state).unwrap();
        let request = json!({"file": held.path().join(name), "address": format!("{base:#x}"),
            "length": 0x10000, "frames": 25});
        let done = server.call("capture_code", request).unwrap();
        assert!(done["ranges"].as_u64().unwrap() > 10);
    }
    assert_eq!(kept("rom one"), kept("rom two"));
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn each_start_of_a_routine_with_a_name_is_kept_in_order() {
    let held = tempfile::tempdir().unwrap();
    let mut server = started(json!({"tos": tos(), "window": false}));
    std::thread::sleep(Duration::from_secs(2));
    fs::write(
        held.path().join("names"),
        "0 T main\n30 T called\n40 T jumped_to\n50 T never\n0 D waits\n",
    )
    .unwrap();
    // The timer's vector starts it, for ever: it calls `called` twice, jumps to `jumped_to`,
    // and goes back to `main` after some 45000 cycles. A frame has 160256.
    let text = format!(
        r#"local here = "{}/"
        freeze()
        write_memory(0x70000, "\x70\x00\x61\x2c\x4e\xb9\x00\x07\x00\x30\x4e\xf9\x00\x07\x00\x40")
        write_memory(0x70030, "\x4e\x75")
        write_memory(0x70040, "\x32\x3c\x0f\xa0\x4e\x71\x51\xc9\xff\xfe\x60\xb4")
        write_memory(0x114, string.pack(">I4", 0x70000))
        assert(run_until("pc = $70000", 50))
        local loaded = load_symbols(here .. "names", 0x70000, 0x70044)
        save_state(here .. "a.sav")
        local one = capture_calls(here .. "one", 3)
        load_state(here .. "a.sav")
        capture_calls(here .. "two", 3)
        return {{loaded, one, run_until("pc = called", 3), registers().pc}}"#,
        held.path().display()
    );
    let done = server.call("script", json!({"script": text})).unwrap();
    let kept = |name: &str| fs::read_to_string(held.path().join(name)).unwrap();
    let (one, starts) = (kept("one"), &done["returned"][1]);
    assert_eq!(done["returned"], json!([5, starts, true, 0x70030]));
    assert_eq!(one, kept("two"));
    assert_eq!(starts, one.lines().count());
    for frame in 1..=3 {
        let mark = format!("{frame} ");
        let of_frame = one.lines().filter_map(|line| line.strip_prefix(&mark));
        let mut names: Vec<&str> = of_frame.collect();
        names.dedup();
        let names = names.join(" ");
        let turns = names.matches("main called jumped_to waits").count();
        assert!((2..=4).contains(&turns), "{names}");
        assert!(!names.contains("never"));
    }
    // The call and the jump to the same routine are each told.
    assert!(one.contains("1 main\n1 called\n1 called\n1 jumped_to\n1 waits\n"));

    // A file that is refused leaves the names there were.
    fs::write(held.path().join("bad"), "10 T a\n10 T b\n").unwrap();
    let request = json!({"file": held.path().join("bad")});
    server.call("load_symbols", request).unwrap_err();
    let request = json!({"condition": "pc = jumped_to", "frames": 3});
    server.call("run_until", request).unwrap();
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_name_where_the_processor_stops_is_refused_and_a_loop_is_not() {
    let held = tempfile::tempdir().unwrap();
    let mut server = started(json!({"tos": tos(), "window": false}));
    std::thread::sleep(Duration::from_secs(2));
    server.call("freeze", json!({})).unwrap();
    // `waits` is `stop #$2300`, which Hatari tells again and again while the processor waits.
    // `turns` is a branch to itself: each time is a start.
    let programs = [("waits", "4e71 4e72 2300 60f8"), ("turns", "4e71 60fe")];
    for (name, program) in programs {
        fs::write(held.path().join("names"), format!("70002 T {name}\n")).unwrap();
        let program = program.replace(' ', "");
        let write = json!({"address": "0x70000", "bytes": program});
        server.call("write_memory", write).unwrap();
        let write = json!({"address": "0x70", "bytes": "00070000"});
        server.call("write_memory", write).unwrap();
        let run = json!({"condition": "pc = $70002", "frames": 5});
        server.call("run_until", run).unwrap();
        // The next interrupt only comes back.
        let write = json!({"address": "0x70010", "bytes": "4e73"});
        server.call("write_memory", write).unwrap();
        let write = json!({"address": "0x70", "bytes": "00070010"});
        server.call("write_memory", write).unwrap();
        let request = json!({"file": held.path().join("names")});
        server.call("load_symbols", request).unwrap();
        let request = json!({"file": held.path().join(name), "frames": 2});
        let done = server.call("capture_calls", request);
        if name == "waits" {
            let refused = done.unwrap_err();
            assert!(
                refused.contains("`waits` is a STOP instruction"),
                "{refused}"
            );
        } else {
            assert!(done.unwrap()["starts"].as_u64().unwrap() > 1000);
        }
    }
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_program_of_the_floppy_starts_by_itself() {
    let held = tempfile::tempdir().unwrap();
    let disk = common::floppy::made();
    for (name, bytes) in [
        ("a disk.st", &disk),
        ("a.msa", &common::floppy::packed(&disk)),
        ("a.stx", &common::floppy::tracks(&disk)),
    ] {
        let floppy = held.path().join(name);
        fs::write(&floppy, bytes).unwrap();
        for (program, word) in [(r"A:\PROG.PRG", "1111"), (r"a:\games\play.tos", "2222")] {
            let mut server = started(json!({
                "tos": tos(), "floppy": floppy, "program": program, "window": false
            }));
            server.call("freeze", json!({})).unwrap();
            let runs = json!({"condition": format!("($60000).w = ${word}"), "frames": 2000});
            assert_eq!(server.call("run_until", runs).unwrap()["met"], true);
        }
    }
}

#[test]
#[ignore = "needs a ROM image in $TOS and a display"]
fn a_double_click_opens_an_icon_each_time() {
    let _alone = alone();
    let held = tempfile::tempdir().unwrap();
    let floppy = held.path().join("a disk.st");
    fs::write(&floppy, common::floppy::made()).unwrap();
    let mut server = started(json!({"tos": tos(), "floppy": floppy}));
    server.call("freeze", json!({})).unwrap();
    server.call("run_until", json!({"frames": 700})).unwrap();
    server.call("resume", json!({})).unwrap();
    // From the middle of the desktop to the icon of drive A.
    let icon = json!({"x": -124, "y": -72});
    server.call("move_mouse", icon).unwrap();
    server.call("freeze", json!({})).unwrap();
    let state = json!({"file": held.path().join("a state")});
    server.call("save_state", state.clone()).unwrap();
    let screen = |server: &mut Server| {
        let at = server
            .call("read_memory", json!({"address": "0x44e", "length": 4}))
            .unwrap();
        let at = format!("0x{}", at["bytes"].as_str().unwrap());
        let shown = server.call("read_memory", json!({"address": at, "length": 32000}));
        shown.unwrap()["bytes"].as_str().unwrap().to_owned()
    };
    let before = screen(&mut server);
    let mut changed = |action: &str, wait: u32, fast: bool| {
        server.call("load_state", state.clone()).unwrap();
        server.call("fast_forward", json!({"on": fast})).unwrap();
        server.call("run_until", json!({"frames": wait})).unwrap();
        server.call("resume", json!({})).unwrap();
        let click = json!({"button": "left", "action": action});
        server.call("mouse_button", click).unwrap();
        server.call("freeze", json!({})).unwrap();
        server.call("run_until", json!({"frames": 300})).unwrap();
        let after = screen(&mut server);
        let pairs = before.as_bytes().iter().zip(after.as_bytes());
        pairs.filter(|(old, new)| old != new).count()
    };
    // A click only selects the icon. What opens takes a good part of the screen.
    let selected = changed("click", 1, false);
    assert!((1..2000).contains(&selected), "{selected}");
    for turn in 0..10 {
        let opened = changed("double", 1 + turn, turn % 2 == 1);
        assert!(
            opened > 5000,
            "turn {turn}: {opened}, and {selected} selected"
        );
    }
}

#[test]
#[ignore = "needs a ROM image in $TOS and a display"]
fn a_click_that_is_not_told_leaves_a_fast_machine_fast() {
    let _alone = alone();
    let mut server = started(json!({"tos": tos()}));
    server.call("freeze", json!({})).unwrap();
    server.call("run_until", json!({"frames": 300})).unwrap();
    // move.b #$12,$fffffc02.w: the keyboard chip tells no more of the mouse. Then, for ever,
    // addq.l #1,d0; bra.s
    let code = json!({"address": "0x70000", "bytes": "11fc0012fc02528060fc"});
    server.call("write_memory", code).unwrap();
    let mut counted = |fast: bool| {
        let values = json!({"values": {"sr": "0x2700", "pc": "0x70000", "d0": "0x0"}});
        server.call("write_registers", values).unwrap();
        server.call("fast_forward", json!({"on": fast})).unwrap();
        server.call("resume", json!({})).unwrap();
        let click = json!({"button": "left", "action": "click"});
        let refused = server.call("mouse_button", click).unwrap_err();
        assert!(refused.contains("told nothing"), "{refused}");
        // Before it is frozen: `resume` would give it the speed again.
        std::thread::sleep(Duration::from_secs(2));
        server.call("freeze", json!({})).unwrap();
        let now = server.call("registers", json!({})).unwrap();
        let count = now["d"][0].as_str().unwrap().trim_start_matches("0x");
        u32::from_str_radix(count, 16).unwrap()
    };
    let (slow, fast) = (counted(false), counted(true));
    assert!(fast > 3 * slow, "{fast} fast, and {slow} at its own speed");
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_script_calls_a_routine_with_the_registers_it_chose() {
    let mut server = started(json!({"tos": tos(), "window": false}));
    server.call("freeze", json!({})).unwrap();
    let script = r#"
        -- As it starts, the ROM waits in a STOP now and then.
        run_until(300)
        -- add.l d1,d0; rts, and where it returns to: bra.s to itself.
        write_memory(0x70000, "\xd0\x81\x4e\x75")
        write_memory(0x70010, "\x60\xfe")
        local function routine(x, y, mode)
            write_memory(0x60000, string.pack(">I4", 0x70010))
            write_registers({d0 = x, d1 = y, a7 = 0x60000, sr = mode, pc = 0x70000})
            assert(run_until("pc = $70010", 5), "it does not return")
            local now = registers()
            return {now.d0, now.a7, now.sr >> 8}
        end
        local first = routine(2, 3, 0x2700)
        local again = routine(0xffffffff, 2, 0x0700)
        -- The stack of the other mode is where it was left.
        write_registers({sr = 0x2700})
        local other = registers().a7
        return {first, again, other}
    "#;
    let told = server.call("script", json!({"script": script})).unwrap();
    let after = 0x60004;
    assert_eq!(
        told["returned"],
        json!([[5, after, 0x27], [1, after, 0x07], after])
    );
    // One register is written, and the others are as they were.
    let before = server.call("registers", json!({})).unwrap();
    let mut now = server
        .call("write_registers", json!({"values": {"a3": "0xdeadbeef"}}))
        .unwrap();
    assert_eq!(now["a"][3], "0xdeadbeef");
    now["a"][3] = before["a"][3].clone();
    assert_eq!(now, before);

    // In a STOP, here stop #$2700, Hatari sets SR back as the machine goes on, and it would come
    // back four bytes too far from the next interrupt.
    let script = r#"
        write_memory(0x70020, "\x4e\x72\x27\x00")
        write_registers({pc = 0x70020})
        run_until(2)"#;
    server.call("script", json!({"script": script})).unwrap();
    let write = |server: &mut Server, name: &str, value: &str| {
        let values = json!({"values": {"d0": "0x99", name: value}});
        server.call("write_registers", values)
    };
    for (name, value) in [("pc", "0x70000"), ("sr", "0x2300")] {
        let refused = write(&mut server, name, value).unwrap_err();
        assert!(refused.contains("waits in a STOP"), "{refused}");
        let held = server.call("registers", json!({})).unwrap();
        assert_ne!(held["d"][0], "0x00000099");
    }
    write(&mut server, "d1", "0x1").unwrap();
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn each_change_of_a_value_is_kept_with_the_instruction_that_wrote_it() {
    let held = tempfile::tempdir().unwrap();
    let mut server = started(json!({"tos": tos(), "window": false}));
    server.call("freeze", json!({})).unwrap();
    fs::write(held.path().join("names"), "0 T main\n6 T second\n").unwrap();
    // It adds 1 twice to the word at $60000, writes that word over itself, and waits for some
    // 100000 cycles. A frame has 160256.
    let text = format!(
        r#"local here = "{}/"
        run_until(300)
        write_memory(0x70000, "\x52\x79\0\x06\0\0\x52\x79\0\x06\0\0")
        write_memory(0x7000c, "\x33\xf9\0\x06\0\0\0\x06\0\0\x30\x3c\x27\x10\x51\xc8\xff\xfe\x60\xe0")
        write_memory(0x60000, "\0\xf8\0\0")
        write_registers({{sr = 0x2700, pc = 0x70000}})
        save_state(here .. "a.sav")
        local kept = {{}}
        for size = 1, 4 do if size ~= 3 then
            load_state(here .. "a.sav")
            kept[#kept + 1] = capture_changes(here .. size, 0x60000, size, 5)
        end end
        load_state(here .. "a.sav")
        load_symbols(here .. "names", 0x70000)
        capture_changes(here .. "named", 0x60000, 2, 5)
        return {{kept, run_until("pc = $70000", 3), registers().pc}}"#,
        held.path().display()
    );
    let done = server.call("script", json!({"script": text})).unwrap();
    let kept = |name: &str| fs::read_to_string(held.path().join(name)).unwrap();
    let count = |name: &str| kept(name).lines().count();
    let counts = json!([count("1"), count("2"), count("4")]);
    assert_eq!(done["returned"], json!([counts, true, 0x70000]));
    // Which instruction wrote, and the values, one after the other.
    let words = kept("2");
    let mut last = None;
    for line in words.lines() {
        let told: Vec<&str> = line.split(' ').collect();
        let number = |n: usize| u32::from_str_radix(&told[n][2..], 16).unwrap();
        let (by, before, after) = (number(1), number(2), number(3));
        assert_eq!(after, before + 1, "{words}");
        assert_eq!(
            by,
            if before % 2 == 0 { 0x70000 } else { 0x70006 },
            "{words}"
        );
        assert!(last.is_none_or(|last| last == before), "{words}");
        last = Some(after);
    }
    for frame in 1..=5 {
        let mark = format!("{frame} ");
        assert!(words.lines().filter(|line| line.starts_with(&mark)).count() >= 2);
    }
    // The long holds the word, and its first byte changes once, from 0x00ff to 0x0100.
    let long: String = kept("4")
        .lines()
        .map(|line| {
            let (rest, after) = line.rsplit_once(' ').unwrap();
            let (rest, before) = rest.rsplit_once(' ').unwrap();
            let word = |long: &str| long.strip_suffix("0000").unwrap().to_string();
            format!("{rest} {} {}\n", word(before), word(after))
        })
        .collect();
    assert_eq!(long, words);
    let byte = kept("1");
    assert!(byte.ends_with(" 0x00070006 0x00 0x01\n"), "{byte}");
    assert_eq!(byte.lines().count(), 1);
    let named = words
        .replace("0x00070000 ", "main ")
        .replace("0x00070006 ", "second ");
    let moved: String = kept("named")
        .lines()
        .map(|line| {
            let told: Vec<&str> = line.split(' ').collect();
            format!("{} {} {} {}\n", told[0], told[4], told[2], told[3])
        })
        .collect();
    assert_eq!(moved, named);
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_kept_script_gives_the_same_by_the_command_as_by_the_tool() {
    let held = tempfile::tempdir().unwrap();
    let (state, file) = (held.path().join("a.sav"), held.path().join("a.lua"));
    let mut server = started(json!({"tos": tos(), "window": false}));
    server.call("freeze", json!({})).unwrap();
    server.call("run_until", json!({"frames": 200})).unwrap();
    server.call("save_state", json!({"file": state})).unwrap();
    let text = r#"
        local state, changes = ...
        load_state(state)
        local seen = {}
        for i = 1, tonumber(changes) do
            assert(run_until("($4ba).l ! ($4ba).l", 50))
            seen[i] = registers()
            seen[i].ticks = string.unpack(">I4", read_memory(0x4ba, 4))
        end
        return seen"#;
    // The machine that the command starts is running.
    fs::write(&file, format!("freeze() {text}")).unwrap();
    server.call("resume", json!({})).unwrap();
    let by_tool = server
        .call("script", json!({"file": file, "values": [state, 20]}))
        .unwrap();
    let ticks = |n: usize| by_tool["returned"][n]["ticks"].as_u64().unwrap();
    assert!(ticks(19) > ticks(0));
    let mut command = Command::new(env!("CARGO_BIN_EXE_hatarigato"));
    command.args(["run", "--tos", &tos(), "--window", "false"]);
    let done = command.arg(&file).arg(&state).arg("20").output().unwrap();
    assert!(done.status.success(), "{done:?}");
    let by_command: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(by_command, by_tool["returned"]);
}

#[test]
#[ignore = "needs a ROM image in $TOS and a display"]
fn an_interrupted_command_leaves_no_hatari_and_no_button_down() {
    let _alone = alone();
    let held = tempfile::tempdir().unwrap();
    let (file, pressed) = (held.path().join("a.lua"), held.path().join("a.sav"));
    // Nothing reads the mouse before the desktop is there.
    let text = format!(
        "freeze() run_until(400) resume() mouse_button('left', 'press')
         freeze() save_state('{}') while true do end",
        pressed.display()
    );
    fs::write(&file, text).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hatarigato"))
        .args(["run", "--tos", &tos()])
        .arg(&file)
        .spawn()
        .unwrap();
    let begun = Instant::now();
    while !pressed.exists() {
        assert!(child.try_wait().unwrap().is_none(), "it ended");
        assert!(begun.elapsed() < common::LIMIT, "no button is pressed");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Hatari and the script. The button is one of Hatari's window, and goes with it.
    let left = children(child.id());
    assert_eq!(left.len(), 2);
    // SAFETY: the child is not reaped yet, so its pid is still its own.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(left.into_iter().all(gone));
}

/// Every file of a folder, with its bytes and its date.
fn files(folder: &std::path::Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        let date = entry.metadata().unwrap().modified().unwrap();
        if path.is_dir() {
            found.extend(files(&path));
            found.push((path, Vec::new(), date));
        } else {
            found.push((path.clone(), fs::read(&path).unwrap(), date));
        }
    }
    found.sort();
    found
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_folder_is_a_hard_drive_and_never_changes() {
    let held = tempfile::tempdir().unwrap();
    let path = |name: &str| held.path().join(name);
    let folder = path("a drive");
    fs::create_dir_all(folder.join("GAMES")).unwrap();
    fs::write(folder.join("PROG.PRG"), common::floppy::program(0x1111)).unwrap();
    let play = common::floppy::program(0x4444);
    fs::write(folder.join("GAMES/PLAY.TOS"), play).unwrap();
    // It makes C:\NEW.TXT, writes four bytes to it, says $2222, waits for ($60002), closes the
    // file and says $3333.
    let mut code = vec![
        0x42, 0x67, 0x48, 0x7a, 0, 0x3e, 0x3f, 0x3c, 0, 0x3c, 0x4e, 0x41, 0x3e, 0, 0x48, 0x7a, 0,
        0x32, 0x2f, 0x3c, 0, 0, 0, 4, 0x3f, 7, 0x3f, 0x3c, 0, 0x40, 0x4e, 0x41, 0x33, 0xfc, 0x22,
        0x22, 0, 6, 0, 0, 0x4a, 0x79, 0, 6, 0, 2, 0x67, 0xf8, 0x3f, 7, 0x3f, 0x3c, 0, 0x3e, 0x4e,
        0x41, 0x33, 0xfc, 0x33, 0x33, 0, 6, 0, 0, 0x60, 0xfe,
    ];
    code.extend(b"C:\\NEW.TXT\0");
    fs::write(folder.join("NEW.PRG"), common::floppy::headed(&code)).unwrap();
    let before = files(&folder);
    let floppy = blank_floppy(&held);
    let start = |program: &str, floppy: Option<&str>| {
        let mut request = json!({
            "tos": tos(), "hard_drive": folder, "program": program, "window": false
        });
        if let Some(floppy) = floppy {
            request["floppy"] = json!(floppy);
        }
        let mut server = started(request);
        server.call("freeze", json!({})).unwrap();
        server
    };
    let says = |server: &mut Server, word: &str| {
        let runs = json!({"condition": format!("($60000).w = ${word}"), "frames": 2000});
        assert_eq!(
            server.call("run_until", runs).unwrap()["met"],
            true,
            "{word}"
        );
    };

    let mut server = start(r"C:\PROG.PRG", None);
    says(&mut server, "1111");
    let kept = json!({"file": path("kept")});
    server.call("save_state", kept.clone()).unwrap();
    let there = server.call("registers", json!({})).unwrap();
    server.call("stop", json!({})).unwrap();
    says(&mut start(r"C:\GAMES\PLAY.TOS", Some(&floppy)), "4444");

    let mut server = start(r"C:\NEW.PRG", Some(&floppy));
    says(&mut server, "2222");
    // The file that it has open keeps its bytes, and is still written to and closed.
    let open = json!({"file": path("open")});
    server.call("save_state", open.clone()).unwrap();
    server.call("load_state", open.clone()).unwrap();
    server.call("load_state", open).unwrap();
    let goes_on = json!({"address": "0x60002", "bytes": "0001"});
    server.call("write_memory", goes_on).unwrap();
    says(&mut server, "3333");
    // The state of the other session is of the files as they were.
    let refused = server.call("load_state", kept.clone()).unwrap_err();
    assert!(
        refused.contains("no longer those it was saved with"),
        "{refused}"
    );
    let written = json!({"file": path("written")});
    server.call("save_state", written.clone()).unwrap();
    server.call("load_state", written.clone()).unwrap();
    server.call("stop", json!({})).unwrap();
    assert_eq!(files(&folder), before);

    // Another session, whose copy is elsewhere: the machine still finds its drive.
    let mut server = started(json!({"tos": tos(), "hard_drive": folder, "window": false}));
    server.call("freeze", json!({})).unwrap();
    let refused = server.call("load_state", written).unwrap_err();
    assert!(
        refused.contains("no longer those it was saved with"),
        "{refused}"
    );
    server.call("load_state", kept.clone()).unwrap();
    assert_eq!(server.call("registers", json!({})).unwrap(), there);
    // Fopen of the program that runs, in place of its loop: a handle, and no error.
    let opens = r#"local at = registers().pc
        write_memory(0x60100, "C:\\PROG.PRG\0")
        write_memory(at, "\x42\x67\x48\x79\x00\x06\x01\x00\x3f\x3c\x00\x3d\x4e\x41\x60\xfe")
        assert(run_until("pc = $" .. string.format("%x", at + 14), 100))
        return registers().d0"#;
    let done = server.call("script", json!({"script": opens})).unwrap();
    let handle = done["returned"].as_u64().unwrap();
    assert!((1..0x8000).contains(&handle), "{handle:x}");
    // It is open to read: kept, unless its name is gone, by Fdelete.
    let reads = json!({"file": path("reads")});
    server.call("save_state", reads.clone()).unwrap();
    server.call("load_state", reads).unwrap();
    let deletes = r#"local at = registers().pc
        write_memory(at, "\x48\x79\x00\x06\x01\x00\x3f\x3c\x00\x41\x4e\x41\x60\xfe")
        assert(run_until("pc = $" .. string.format("%x", at + 12), 100))
        return registers().d0"#;
    let done = server.call("script", json!({"script": deletes})).unwrap();
    assert_eq!(done["returned"], 0);
    let refused = server
        .call("save_state", json!({"file": path("gone")}))
        .unwrap_err();
    assert!(refused.contains("deleted or renamed"), "{refused}");
    server.call("stop", json!({})).unwrap();

    let mut server = started(json!({"tos": tos(), "window": false}));
    server.call("freeze", json!({})).unwrap();
    let refused = server.call("load_state", kept).unwrap_err();
    assert!(refused.contains("this one has none"), "{refused}");
    server.call("stop", json!({})).unwrap();
    assert_eq!(files(&folder), before);
}

#[test]
#[ignore = "needs a ROM image in $TOS"]
fn a_program_is_started_from_its_drive_with_hidden_files_beside_the_drives() {
    let held = tempfile::tempdir().unwrap();
    for (drive, word) in [("C", 0x1111), ("D", 0x2222)] {
        fs::create_dir(held.path().join(drive)).unwrap();
        let program = held.path().join(drive).join("PROG.PRG");
        fs::write(program, common::floppy::program(word)).unwrap();
    }
    fs::write(held.path().join(".DS_Store"), "").unwrap();
    for (program, word) in [(r"C:\PROG.PRG", "1111"), (r"D:\PROG.PRG", "2222")] {
        let mut server = started(json!({
            "tos": tos(), "hard_drive": held.path(), "program": program, "window": false
        }));
        server.call("freeze", json!({})).unwrap();
        let runs = json!({"condition": format!("($60000).w = ${word}"), "frames": 2000});
        assert_eq!(server.call("run_until", runs).unwrap()["met"], true);
    }
}
