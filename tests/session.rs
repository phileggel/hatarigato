//! The session, against a false Hatari: what no real one does on demand.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use common::{Server, children, gone};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A shell script that answers as Hatari does: its version, then the command fifo. What
/// differs from a sound one is given: its version line, and what it does when told to
/// quit.
struct False {
    folder: TempDir,
}

impl False {
    fn new(version: &str, on_quit: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then echo "{version}"; exit; fi
for word; do
    [ "$before" = --cmd-fifo ] && fifo=$word
    [ "$before" = --disk-a ] && echo "Inserted disk '$word' to drive A:."
    before=$word
done
quit() {{ {on_quit}; }}
mkfifo "$fifo"
exec 3<>"$fifo"
while read -r _ word value <&3; do
    [ "$word" = e ] && echo "= #$value (dec)"
    [ "$word" = quit ] && quit
done
"#
        );
        fs::write(folder.path().join("hatari"), script).unwrap();
        fs::write(folder.path().join("tos.img"), "a rom").unwrap();
        fs::write(folder.path().join("disk.st"), "a floppy").unwrap();
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(folder.path().join("hatari"), mode).unwrap();
        False { folder }
    }

    fn sound() -> Self {
        Self::new("Hatari v2.6.1 - the emulator", "exit 0")
    }

    fn path(&self, name: &str) -> String {
        self.folder.path().join(name).to_str().unwrap().into()
    }

    fn server(&self) -> Server {
        let mut server =
            Server::start_with(&[("HATARI", &self.path("hatari")), ("TMPDIR", &self.path(""))]);
        server.handshake();
        server
    }

    fn request(&self) -> Value {
        json!({"tos": self.path("tos.img"), "window": false})
    }

    /// The folders the sessions left behind.
    fn sessions(&self) -> usize {
        let entries = fs::read_dir(self.folder.path()).unwrap();
        entries
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_str().unwrap().starts_with("hatarigato-")
            })
            .count()
    }
}

#[test]
fn one_session_at_a_time_and_nothing_left_of_it() {
    let hatari = False::sound();
    let mut server = hatari.server();
    let started = server.call("start", hatari.request()).unwrap();
    assert_eq!(
        started,
        json!({"hatari": "2.6.1", "machine": "st", "memory_kib": 1024, "window": false})
    );
    let pids = children(server.child.id());
    assert_eq!(pids.len(), 1);
    let refused = server.call("start", hatari.request()).unwrap_err();
    assert_eq!(refused, "a session is already up: stop it first");
    assert_eq!(children(server.child.id()), pids);
    assert_eq!(
        server.call("stop", json!({})).unwrap(),
        json!({"ended": "quit", "status": "exit code 0"})
    );
    assert!(gone(pids[0]));
    assert_eq!(hatari.sessions(), 0);
    assert_eq!(
        server.call("stop", json!({})).unwrap_err(),
        "no session is up"
    );
    server.call("start", hatari.request()).unwrap();
}

#[test]
fn a_version_too_old_or_unreadable_is_refused() {
    for (version, reason) in [
        (
            "Hatari v2.6.0 - the emulator",
            "is Hatari 2.6.0: 2.6.1 or later is needed",
        ),
        (
            "Hatari v2.6 - the emulator",
            "is Hatari 2.6: 2.6.1 or later is needed",
        ),
        ("Hatari devel", "cannot be read in: Hatari devel"),
        ("", "cannot be read in: "),
    ] {
        let hatari = False::new(version, "exit 0");
        let refused = hatari.server().call("start", hatari.request()).unwrap_err();
        assert!(refused.contains(reason), "{version}: {refused}");
    }
    let later = False::new("Hatari v2.10.0 - the emulator", "exit 0");
    let started = later.server().call("start", later.request()).unwrap();
    assert_eq!(started["hatari"], "2.10.0");
}

#[test]
fn a_file_that_is_not_there_is_refused_by_name() {
    let hatari = False::sound();
    let mut server = hatari.server();
    for (key, path) in [("tos", "none.img"), ("floppy", "none.st"), ("tos", "")] {
        let mut request = hatari.request();
        request[key] = json!(hatari.path(path));
        let refused = server.call("start", request).unwrap_err();
        assert!(refused.contains(&hatari.path(path)), "{refused}");
    }
    assert_eq!(hatari.sessions(), 0);
    assert!(children(server.child.id()).is_empty());
}

#[test]
fn a_shown_window_with_no_display_is_refused() {
    let hatari = False::sound();
    let mut server = Server::start_with(&[
        ("HATARI", &hatari.path("hatari")),
        ("DISPLAY", ""),
        ("WAYLAND_DISPLAY", ""),
    ]);
    server.handshake();
    // Shown is what a request that does not say gets.
    let request = json!({"tos": hatari.path("tos.img")});
    let refused = server.call("start", request).unwrap_err();
    assert!(refused.starts_with("no display"), "{refused}");
    server.call("start", hatari.request()).unwrap();
}

#[test]
fn a_hatari_that_will_not_quit_is_ended_and_said_so() {
    let deaf = False::new("Hatari v2.6.1 - the emulator", ":");
    let mut server = deaf.server();
    server.call("start", deaf.request()).unwrap();
    let pid = children(server.child.id())[0];
    assert_eq!(
        server.call("stop", json!({})).unwrap(),
        json!({"ended": "terminated", "status": "signal 15"})
    );
    assert!(gone(pid));
}

#[test]
fn a_hatari_that_ignores_sigterm_is_killed() {
    let deaf = False::new("Hatari v2.6.1 - the emulator", "trap '' TERM");
    let mut server = deaf.server();
    server.call("start", deaf.request()).unwrap();
    assert_eq!(
        server.call("stop", json!({})).unwrap(),
        json!({"ended": "killed", "status": "signal 9"})
    );
}

#[test]
fn a_hatari_that_dies_is_reported_once_with_its_log() {
    let hatari = False::sound();
    let mut server = hatari.server();
    for tool in ["start", "stop"] {
        server.call("start", hatari.request()).unwrap();
        let pid = children(server.child.id())[0];
        // SAFETY: the process is this test's own.
        unsafe { libc::kill(pid as i32, libc::SIGSEGV) };
        std::thread::sleep(Duration::from_millis(200));
        let died = server.call(tool, hatari.request()).unwrap_err();
        assert!(
            died.starts_with("Hatari ended on its own: signal 11. The end of its log:\n"),
            "{died}"
        );
        assert!(died.contains("(dec)"), "{died}");
        assert_eq!(
            server.call("stop", json!({})).unwrap_err(),
            "no session is up"
        );
    }
}

#[test]
fn two_servers_keep_to_themselves() {
    let hatari = False::sound();
    let (mut one, mut two) = (hatari.server(), hatari.server());
    one.call("start", hatari.request()).unwrap();
    two.call("start", hatari.request()).unwrap();
    assert_eq!(hatari.sessions(), 2);
    let kept = children(two.child.id())[0];
    one.call("stop", json!({})).unwrap();
    assert_eq!(hatari.sessions(), 1);
    assert!(Path::new(&format!("/proc/{kept}")).exists());
    assert_eq!(two.call("stop", json!({})).unwrap()["ended"], "quit");
}

#[test]
fn no_hatari_outlives_its_server() {
    let hatari = False::sound();
    let mut left = hatari.server();
    left.call("start", hatari.request()).unwrap();
    let pid = children(left.child.id())[0];
    assert!(left.close_stdin().success());
    assert!(gone(pid));
    assert_eq!(hatari.sessions(), 0);

    let mut killed = hatari.server();
    killed.call("start", hatari.request()).unwrap();
    let pid = children(killed.child.id())[0];
    killed.child.kill().unwrap();
    killed.child.wait().unwrap();
    assert!(gone(pid));
}
