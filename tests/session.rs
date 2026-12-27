//! The session, against a false Hatari: what no real one does on demand.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use common::{Server, children, gone};
use serde_json::{Value, json};
use tempfile::TempDir;

const SOUND: &str = "Hatari v2.6.1 - the emulator";

/// A shell script that answers as Hatari does: its version, then the command fifo. What
/// differs from a sound one is given: its version line, and what it does when told to
/// quit.
struct False {
    folder: TempDir,
}

impl False {
    fn new(version: &str, on_quit: &str) -> Self {
        Self::with(version, "", on_quit)
    }

    /// `first` runs once the fifo is there, before any command is read.
    fn with(version: &str, first: &str, on_quit: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then echo "{version}"; exit; fi
for word; do
    [ "$before" = --cmd-fifo ] && fifo=$word
    [ "$before" = --disk-a ] && echo "Inserted disk '$word' to drive A:."
    [ "$before" = --auto ] && echo "$word" > "$0.auto"
    [ "$before" = --harddrive ] && echo "GEMDOS HDD emulation, C: <-> $word."
    before=$word
done
quit() {{ {on_quit}; }}
value() {{ printf '= %%1 (bin), #%d (dec), $%x (hex)\n' "$1" "$1"; }}
registers() {{
    echo "  D0 00000001   D1 00000002   D2 00000003   D3 00000004 "
    echo "  D4 00000005   D5 00000006   D6 00000007   D7 FFFFFFFF "
    echo "  A0 00000011   A1 00000012   A2 00000013   A3 00000014 "
    echo "  A4 00000015   A5 00000016   A6 00000017   A7 00000018 "
    echo "USP  00007D22 ISP  0000689E "
    echo "SR=2308 T=00 S=1 M=0 X=0 N=1 Z=0 V=0 C=0 IM=3 STP=0"
    echo "00fc62bc 0801 0005                btst.l #\$0005,d1"
    echo "Next PC: 00fc62c0"
}}
# The state is the memory. It is loaded once the machine moves.
statesave() {{ gzip -nc mem > "$1"; echo "INFO : Memory state file saved: $1"; }}
stateload() {{ gzip -dc "$1" > mem; echo "INFO : Memory state file restored: $1"; }}
step() {{ [ -n "$loading" ] && stateload "$loading"; loading=; }}
event() {{ echo "$1 $2" >> events; }}
profile() {{ :; }}
symbols() {{ echo "Loaded $(grep -c . "$1") symbols (1 for code) from '$1'."; }}
setopt() {{ echo "INFO : Inserted disk '$1' to drive A:."; }}
mfp() {{
    for name in "Active Edge" "Data Direction" "Interrupt A Enable" "Interrupt B Enable" \
        "Interrupt A Pending" "Interrupt B Pending" "Interrupt A In-Service" \
        "Interrupt B In-Service" "Interrupt A Mask" "Interrupt B Mask" "Vector" \
        "Timer A Control" "Timer B Control" "Timer C/D Control" "Timer A Data" \
        "Timer B Data" "Timer C Data" "Timer D Data"; do echo "$name:    0xc0"; done
}}
touch mem && truncate -s 16M mem
# save <file> <address> <length>, and load <file> <address>, both in decimal.
save() {{ tail -c +$(($2 + 1)) mem | head -c "$3" > "$1"; }}
load() {{ dd if="$1" of=mem bs=1 seek="$2" conv=notrunc 2>&1; }}
armed=0
# breakpoint <condition>: taken, unless it is nonsense. `b all` removes them all.
breakpoint() {{
    case $1 in
        all*) armed=0 ;;
        nonsense*) printf "ERROR in tokenized string:\n'%s'\n ^-invalid name\n" "${{1% :once}}" ;;
        *) armed=$((armed + 1)); echo "CPU condition breakpoint $armed with 1 condition(s) added:" ;;
    esac
}}
# What the machine does once let go with breakpoints: stop again, or run on when false.
hit() {{ printf '%s. CPU breakpoint condition(s) matched 1 times.\n' 1; }}
# The debugger, on stdin, until the machine is let go.
debugger() {{
    while read -r word what; do
        case $word in
            e) case $what in pc) value 0xfc62bc ;; VBL) value ${{frame:-100}} ;; *) value "$what" ;; esac ;;
            b) breakpoint "$what" ;;
            r) registers ;;
            info) mfp ;;
            trace) echo "$what" >> "$0.traced" ;;
            history) echo "$what" >> "$0.history" ;;
            profile) echo "$what" >> "$0.profiled"; profile $what ;;
            symbols) echo "$what" >> "$0.symbols"; symbols $what ;;
            statesave) statesave "$what" ;;
            stateload) loading=$what ;;
            s) step ;;
            setopt) case $what in
                --disk-a*) setopt "${{what#--disk-a }}" ;;
                *) echo "$what" >> "$0.speed" ;;
            esac ;;
            savebin | loadbin)
                set -- $(echo "$what" | tr -d '$')
                case $word in
                    savebin) save "$1" $((0x$2)) $((0x$3)) ;;
                    loadbin) load "$1" $((0x$2)) ;;
                esac ;;
            c) if [ $armed = 0 ] || ! hit; then return; fi ;;
            quit) quit ;;
        esac
    done
}}
mkfifo "$fifo"
exec 3<>"$fifo"
{first}
while read -r _ word value <&3; do
    # A frame goes by between two lines.
    [ "$value" = VBL ] && {{ frame=$((${{frame:-100}} + 1)); value=$frame; }}
    [ "$word" = e ] && value "$value"
    [ "$word" = b ] && {{ printf '1. CPU breakpoint condition(s) matched 1 times.\n\t%s\n' "$value"; debugger; }}
    [ "$word" = setopt ] && echo "$value" >> "$0.speed"
    case $word in keydown | keyup) event "$word" "$value" ;; quit) quit ;; esac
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
        Self::new(SOUND, "exit 0")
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
    assert!(refused.contains("`xvfb-run -a hatarigato`"), "{refused}");
    server.call("start", hatari.request()).unwrap();
}

#[test]
fn a_hatari_that_will_not_quit_is_ended_and_said_so() {
    let deaf = False::new(SOUND, ":");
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
    let deaf = False::new(SOUND, "trap '' TERM");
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
        assert!(gone(pid));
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

#[test]
fn a_named_pipe_is_no_image_and_is_not_waited_for() {
    let hatari = False::sound();
    let made = std::process::Command::new("mkfifo")
        .arg(hatari.path("pipe.img"))
        .status();
    assert!(made.unwrap().success());
    let mut server = hatari.server();
    for key in ["tos", "floppy"] {
        let mut request = hatari.request();
        request[key] = json!(hatari.path("pipe.img"));
        let refused = server.call("start", request).unwrap_err();
        assert!(refused.ends_with("pipe.img: not a file"), "{refused}");
    }
}

#[test]
fn a_hatari_that_falls_when_told_to_quit_did_not_quit() {
    let hatari = False::new(SOUND, "kill -SEGV $$");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let fell = server.call("stop", json!({})).unwrap_err();
    assert!(
        fell.starts_with("Hatari ended on its own: signal 11. The end of its log:\n"),
        "{fell}"
    );
}

#[test]
fn the_machine_works_on_a_copy_and_away_from_the_users_settings() {
    let hatari = False::with(
        SOUND,
        r#"echo written >> "${fifo%/*}/floppy/disk.st"; echo "home is $HOME""#,
        "exit 3",
    );
    let mut server = hatari.server();
    let mut request = hatari.request();
    request["floppy"] = json!(hatari.path("disk.st"));
    server.call("start", request).unwrap();
    let log = server.call("stop", json!({})).unwrap_err();
    assert!(log.contains("home is <session>\n"), "{log}");
    assert!(
        log.contains("Inserted disk '<session>/floppy/disk.st'"),
        "{log}"
    );
    let floppy = fs::read_to_string(hatari.path("disk.st")).unwrap();
    assert_eq!(floppy, "a floppy");
}

#[test]
fn a_cancelled_start_leaves_no_session() {
    let slow = False::with(SOUND, "sleep 1", "exit 0");
    let mut server = slow.server();
    let call = json!({"name": "start", "arguments": slow.request()});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(400));
    let pid = children(server.child.id())[0];
    let which = json!({"requestId": 7});
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": which
    }));
    assert!(gone(pid));
    assert_eq!(
        server.call("stop", json!({})).unwrap_err(),
        "no session is up"
    );
    assert_eq!(slow.sessions(), 0);
}

#[test]
fn a_script_that_hides_hatari_is_refused() {
    let hatari = False::sound();
    let script = format!("#!/bin/sh\n'{}' \"$@\"\n", hatari.path("hatari"));
    fs::write(hatari.path("wrapper"), script).unwrap();
    let mode = fs::Permissions::from_mode(0o755);
    fs::set_permissions(hatari.path("wrapper"), mode).unwrap();
    let mut server = Server::start_with(&[("HATARI", &hatari.path("wrapper"))]);
    server.handshake();
    let refused = server.call("start", hatari.request()).unwrap_err();
    assert!(
        refused.starts_with("$HATARI starts Hatari as another"),
        "{refused}"
    );
    assert!(children(server.child.id()).is_empty());
}

#[test]
fn a_hatari_asked_its_version_does_not_outlive_the_server_either() {
    let hatari = False::sound();
    fs::write(hatari.path("hatari"), "#!/bin/sh\nexec sleep 60\n").unwrap();
    let mut server = hatari.server();
    let call = json!({"name": "start", "arguments": hatari.request()});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(300));
    let pid = children(server.child.id())[0];
    server.child.kill().unwrap();
    assert!(gone(pid));
}

#[test]
fn a_client_that_stops_reading_leaves_no_folder() {
    let hatari = False::sound();
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    assert_eq!(hatari.sessions(), 1);
    server.stop_reading();
    assert!(!server.wait().success());
    assert_eq!(hatari.sessions(), 0);
}

#[test]
fn a_server_told_to_end_leaves_no_folder() {
    let hatari = False::sound();
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let mut server = hatari.server();
        server.call("start", hatari.request()).unwrap();
        let pid = children(server.child.id())[0];
        // SAFETY: the server is this test's own.
        unsafe { libc::kill(server.child.id() as i32, signal) };
        assert!(!server.wait().success());
        assert!(gone(pid));
        assert_eq!(hatari.sessions(), 0);
    }
}

#[test]
fn a_machine_other_than_the_one_asked_is_refused() {
    for said in [
        " ==> Switching to ST mode with 68000 now.",
        "unsupported Falcon ST-RAM amount 3, changing to 4 KB",
    ] {
        let hatari = False::with(SOUND, &format!("echo '{said}'"), "exit 0");
        let mut server = hatari.server();
        let refused = server.call("start", hatari.request()).unwrap_err();
        assert!(
            refused.starts_with("Hatari did not take the machine"),
            "{refused}"
        );
        assert!(refused.contains(said.trim()), "{refused}");
    }
}

#[test]
fn a_start_that_fails_tells_the_last_words() {
    // Written once the process is gone, by one it left behind.
    let hatari = False::with(SOUND, "(sleep 0.3; echo last) & exit 1", "exit 0");
    let refused = hatari.server().call("start", hatari.request()).unwrap_err();
    assert_eq!(
        refused,
        "Hatari did not start: exit code 1. The end of its log:\nlast"
    );
}

#[test]
fn the_machine_is_read_only_while_frozen() {
    let hatari = False::sound();
    let mut server = hatari.server();
    let mut call = |tool| server.call(tool, json!({}));
    for tool in ["freeze", "resume", "registers"] {
        assert_eq!(call(tool).unwrap_err(), "no session is up");
    }
    drop(call);
    server.call("start", hatari.request()).unwrap();
    let mut call = |tool| server.call(tool, json!({}));
    for _ in 0..2 {
        for tool in ["resume", "registers"] {
            assert_eq!(call(tool).unwrap_err(), "the machine is running");
        }
        assert_eq!(call("freeze").unwrap(), json!({"state": "frozen"}));
        assert_eq!(call("freeze").unwrap_err(), "the machine is frozen");
        let registers = json!({
            "d": ["0x00000001", "0x00000002", "0x00000003", "0x00000004",
                  "0x00000005", "0x00000006", "0x00000007", "0xffffffff"],
            "a": ["0x00000011", "0x00000012", "0x00000013", "0x00000014",
                  "0x00000015", "0x00000016", "0x00000017", "0x00000018"],
            "pc": "0x00fc62bc",
            "sr": "0x2308",
        });
        assert_eq!(call("registers").unwrap(), registers);
        assert_eq!(call("resume").unwrap(), json!({"state": "running"}));
    }
    call("freeze").unwrap();
    assert_eq!(
        call("stop").unwrap(),
        json!({"ended": "quit", "status": "exit code 0"})
    );
}

#[test]
fn a_slow_answer_is_waited_for_and_not_taken_for_the_next() {
    // The first dump comes late, and is not the same as the second.
    let slow = r#"
count=0
registers() {
    count=$((count + 1))
    [ $count = 1 ] && sleep 1
    for n in 0 1 2 3 4 5 6 7; do echo "D$n $count A$n $count"; done
    echo "SR=2300"
}"#;
    let hatari = False::with(SOUND, slow, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    server.call("freeze", json!({})).unwrap();
    for count in 1..=3 {
        let registers = server.call("registers", json!({})).unwrap();
        assert_eq!(registers["d"][0], format!("0x0000000{count}"));
    }
}

#[test]
fn a_debugger_that_says_nothing_or_nonsense_ends_the_session() {
    for (debugger, said) in [
        (
            "debugger() { sleep 60; }",
            "Hatari does not answer. The session is ended",
        ),
        (
            "registers() { echo 'D0 00000001 SR=2300'; }",
            "the registers cannot be read in:\n",
        ),
    ] {
        let hatari = False::with(SOUND, debugger, "exit 0");
        let mut server = hatari.server();
        server.call("start", hatari.request()).unwrap();
        let pid = children(server.child.id())[0];
        let refused = match server.call("freeze", json!({})) {
            Ok(_) => server.call("registers", json!({})).unwrap_err(),
            Err(why) => why,
        };
        assert!(refused.starts_with(said), "{refused}");
        assert!(gone(pid));
        let next = server.call("registers", json!({})).unwrap_err();
        assert_eq!(next, "no session is up");
    }
}

#[test]
fn a_hatari_that_falls_while_asked_is_told() {
    let hatari = False::with(SOUND, "registers() { kill -SEGV $$; }", "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    server.call("freeze", json!({})).unwrap();
    let fell = server.call("registers", json!({})).unwrap_err();
    assert!(
        fell.starts_with("Hatari ended on its own: signal 11"),
        "{fell}"
    );
}

#[test]
fn an_answer_cut_in_two_is_read_whole() {
    let halves = r#"
value() {
    printf '= %%1 (bin), #%d (dec)' "$1"; sleep 0.05
    printf ', $%x (hex)\n' "$1"
}"#;
    let hatari = False::with(SOUND, halves, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    server.call("freeze", json!({})).unwrap();
    let registers = server.call("registers", json!({})).unwrap();
    assert_eq!(registers["pc"], "0x00fc62bc");
}

#[test]
fn a_debugger_opened_by_hand_is_not_taken_for_a_freeze() {
    // It opens once the machine runs, and leaves the fifo unread.
    let by_hand = r#"
value() {
    printf '= %%1 (bin), #%d (dec), $%x (hex)\n' "$1" "$1"
    [ -z "$opened" ] && { opened=1; debugger; }
}"#;
    let hatari = False::with(SOUND, by_hand, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    for _ in 0..2 {
        server.call("freeze", json!({})).unwrap();
        server.call("registers", json!({})).unwrap();
        assert_eq!(
            server.call("resume", json!({})).unwrap(),
            json!({"state": "running"})
        );
    }
}

/// A server with its machine frozen.
fn frozen(hatari: &False) -> Server {
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    server.call("freeze", json!({})).unwrap();
    server
}

#[test]
fn memory_is_read_and_written_only_while_frozen_and_in_ram() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let write = json!({"address": "0x70000", "bytes": "4e71FF"});
    let read = json!({"address": "0x6ffff", "length": 5});
    assert_eq!(
        server.call("write_memory", write.clone()).unwrap(),
        json!({"address": "0x00070000", "length": 3})
    );
    assert_eq!(
        server.call("read_memory", read.clone()).unwrap(),
        json!({"address": "0x0006ffff", "bytes": "004e71ff00"})
    );
    // The last byte of the memory, and one more.
    let read_at = |address: &str, length| json!({"address": address, "length": length});
    server.call("read_memory", read_at("0xfffff", 1)).unwrap();
    server
        .call("read_memory", read_at("0x0", 0x100000))
        .unwrap();
    for (address, length, why) in [
        ("0xfffff", 2, "0x000fffff to 0x00100001 is not all in RAM"),
        (
            "0xffffffff",
            9,
            "0xffffffff to 0x100000008 is not all in RAM",
        ),
        ("0x70000", usize::MAX, "is not all in RAM"),
        ("0x70000", 0, "the length is 0"),
        ("70000", 1, "\"70000\" is no address"),
        ("0x+7", 1, "\"0x+7\" is no address"),
        ("0x100000000", 1, "is no address"),
    ] {
        let refused = server.call("read_memory", read_at(address, length));
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    for (address, bytes, why) in [
        (
            "0xfffff",
            "0102",
            "is not all in RAM, 0x00000008 to 0x00100000",
        ),
        ("0x7", "0102", "is not all in RAM, 0x00000008 to 0x00100000"),
        ("0x70000", "", "the length is 0"),
        ("0x70000", "012", "are not pairs"),
        ("0x70000", "0é", "are not pairs"),
    ] {
        let write = json!({"address": address, "bytes": bytes});
        let refused = server.call("write_memory", write).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    // None of it cost the session.
    server.call("resume", json!({})).unwrap();
    for (tool, request) in [("read_memory", read), ("write_memory", write)] {
        let refused = server.call(tool, request).unwrap_err();
        assert_eq!(refused, "the machine is running");
    }
}

/// The false Hatari's registers, which hold what is written: `held` is `name=value` words.
const HELD: &str = r#"
registers() {
    eval "$written"
    for n in 0 1 2 3 4 5 6 7; do
        eval "echo D$n \${d$n:-00000000} A$n \${a$n:-00000000}"
    done
    echo "SR=${sr:-2300} STP=0"
}
debugger() {
    while read -r word what; do
        case "$word $what" in
            "e pc") value $((0x${pc:-fc62bc})) ;;
            "e "*) value "${what#e }" ;;
            "r "?*) echo "$what" >> "$0.written"; land "$(echo "$what" | tr -d '$')" ;;
            "r ") registers ;;
            "c ") return ;;
            "quit "*) quit ;;
        esac
    done
}
land() { eval "$(printf '%s=%08x' "${1%=*}" "0x${1#*=}")"; sr=$(printf %s "${sr:-2300}" | tail -c 4); }
"#;

#[test]
fn registers_are_written_only_while_frozen_and_none_when_one_is_refused() {
    let hatari = False::with(SOUND, HELD, "exit 0");
    let mut server = frozen(&hatari);
    let write = |values: Value| json!({"values": values});
    let all = json!({"a7": "0x60000", "d0": "0x12", "pc": "0x70000", "sr": "0x2700"});
    let now = server.call("write_registers", write(all.clone())).unwrap();
    assert_eq!(now["d"][0], "0x00000012");
    assert_eq!(now["d"][1], "0x00000000");
    assert_eq!(now["a"][7], "0x00060000");
    assert_eq!(now["pc"], "0x00070000");
    assert_eq!(now["sr"], "0x2700");
    // SR first: it says which stack pointer A7 is.
    let order = "sr=$2700\na7=$60000\nd0=$12\npc=$70000\n";
    assert_eq!(
        fs::read_to_string(hatari.path("hatari.written")).unwrap(),
        order
    );
    for (name, value, why) in [
        ("pc", "0x70001", "0x00070001 is odd"),
        ("pc", "0x800000", "is not all in"),
        ("sr", "0x12700", "sr has no bit for all of 0x00012700"),
        ("sr", "0x3300", "sr has no bit for all of 0x00003300"),
        ("d1", "0x100000000", "d1: \"0x100000000\" is no value"),
        ("d1", "12", "d1: \"12\" is no value"),
        ("d8", "0x0", "\"d8\" is no register"),
        ("usp", "0x0", "\"usp\" is no register"),
        ("D0", "0x0", "\"D0\" is no register"),
    ] {
        let refused = server.call("write_registers", write(json!({"d0": "0x1", name: value})));
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    let refused = server.call("write_registers", write(json!({})));
    assert_eq!(refused.unwrap_err(), "no register is given");
    assert_eq!(
        fs::read_to_string(hatari.path("hatari.written")).unwrap(),
        order
    );
    server.call("resume", json!({})).unwrap();
    let refused = server.call("write_registers", write(all)).unwrap_err();
    assert_eq!(refused, "the machine is running");
}

#[test]
fn a_register_that_did_not_take_its_value_is_named() {
    for (name, value, why) in [
        ("d3", "0x1", "d3 holds 0x00000004, and not 0x00000001"),
        ("a7", "0x1", "a7 holds 0x00000018, and not 0x00000001"),
        ("pc", "0x70000", "pc holds 0x00fc62bc, and not 0x00070000"),
        ("sr", "0x2700", "sr holds 0x2308, and not 0x2700"),
    ] {
        // The sound one takes no value.
        let hatari = False::sound();
        let mut server = frozen(&hatari);
        let refused = server.call("write_registers", json!({"values": {name: value}}));
        assert_eq!(
            refused.unwrap_err(),
            format!("the write did not land: {why}. The others were written.")
        );
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_read_that_fell_short_or_a_write_that_did_not_land_is_told() {
    let read = ("read_memory", json!({"address": "0x70000", "length": 3}));
    let write = (
        "write_memory",
        json!({"address": "0x70000", "bytes": "000001"}),
    );
    for (fault, (tool, request), why) in [
        (
            "save() { echo > \"$1\"; }",
            &read,
            "1 bytes were read, and not 3",
        ),
        ("save() { echo Cannot open; }", &read, "nothing was read: "),
        (
            "load() { :; }",
            &write,
            "0x00070002 holds 0x00, and not 0x01",
        ),
    ] {
        let hatari = False::with(SOUND, fault, "exit 0");
        let mut server = frozen(&hatari);
        let refused = server.call(tool, request.clone()).unwrap_err();
        assert!(refused.contains(why), "{refused}");
        // Hatari is sound, and still there.
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn an_earlier_read_is_not_taken_for_a_new_one() {
    let once = "save() { [ -z \"$saved\" ] && saved=1 && echo > \"$1\"; }";
    let hatari = False::with(SOUND, once, "exit 0");
    let mut server = frozen(&hatari);
    let read = json!({"address": "0x70000", "length": 1});
    assert_eq!(
        server.call("read_memory", read.clone()).unwrap()["bytes"],
        "0a"
    );
    let refused = server.call("read_memory", read).unwrap_err();
    assert!(refused.starts_with("nothing was read"), "{refused}");
}

#[test]
fn hatari_is_found_from_where_the_server_was_started() {
    // A path, then an entry of $PATH, both relative.
    for (key, value) in [("HATARI", "./hatari"), ("PATH", ".:/usr/bin:/bin")] {
        let hatari = False::sound();
        let mut server = Server::start_in(&hatari.path(""), &[(key, value)]);
        server.handshake();
        server.call("start", hatari.request()).unwrap();
    }
}

#[test]
fn the_machine_runs_until_its_condition_or_its_limit() {
    let until = json!({"condition": "pc = $fc62bc", "frames": 5});
    let second = "hit() { printf '%s. CPU breakpoint condition(s) matched 1 times.\\n' 2; }";
    let both = "hit() { for n in 1 2; do printf '%s. CPU breakpoint condition(s) matched 1 times.\\n' $n; done; }";
    for (hit, met) in [("", true), (second, false), (both, true)] {
        let hatari = False::with(SOUND, hit, "exit 0");
        let mut server = hatari.server();
        let refused = server.call("run_until", until.clone()).unwrap_err();
        assert_eq!(refused, "no session is up");
        server.call("start", hatari.request()).unwrap();
        let refused = server.call("run_until", until.clone()).unwrap_err();
        assert_eq!(refused, "the machine is running");
        server.call("freeze", json!({})).unwrap();
        for _ in 0..2 {
            assert_eq!(
                server.call("run_until", until.clone()).unwrap(),
                json!({"state": "frozen", "met": met})
            );
            server.call("registers", json!({})).unwrap();
        }
        server.call("resume", json!({})).unwrap();
    }
}

#[test]
fn a_condition_that_is_none_is_refused_and_the_machine_stays() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    for (condition, frames, why) in [
        (
            "nonsense = 1",
            5,
            "Hatari refuses the condition:\nERROR in tokenized string:\n'nonsense = 1'\n ^-invalid name",
        ),
        // Commands of the debugger, and not conditions.
        ("all", 5, "Hatari refuses the condition"),
        ("pc = 1 :trace", 5, "the condition holds ':'"),
        ("pc = 1\nquit", 5, "the condition holds '\\n'"),
        ("pc = 1", 0, "frames: 0"),
    ] {
        let request = json!({"condition": condition, "frames": frames});
        let refused = server.call("run_until", request).unwrap_err();
        assert!(refused.starts_with(why), "{condition}: {refused}");
        server.call("registers", json!({})).unwrap();
    }
}

/// What a `hit` that is not met tells first, for `begun`.
const BEGUN: &str = ": > \"$0.ran\"";

/// Wait until the machine runs for a call that was sent.
fn begun(hatari: &False) {
    let start = Instant::now();
    while !fs::exists(hatari.path("hatari.ran")).unwrap() {
        assert!(start.elapsed() < common::LIMIT, "the call never began");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Send a run whose condition is not met before the test does something else.
fn run_on(server: &mut Server, hatari: &False) {
    let call = json!({"name": "run_until", "arguments": {"condition": "pc = 1", "frames": 9}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    begun(hatari);
}

#[test]
fn a_call_cancelled_while_it_waits_for_another_is_not_carried_out() {
    let held = format!(
        "hit() {{ {BEGUN}; while [ ! -e \"$0.go\" ]; do sleep 0.05; done; \
         echo '1. CPU breakpoint condition(s) matched 1 times.'; }}"
    );
    let hatari = False::with(SOUND, &held, "exit 0");
    let mut server = frozen(&hatari);
    run_on(&mut server, &hatari);
    let calls = [
        (
            "write_memory",
            json!({"address": "0x1000", "bytes": "4e71"}),
        ),
        ("save_state", json!({"file": hatari.path("state")})),
        ("press_key", json!({"scancode": "0x39"})),
        ("resume", json!({})),
        ("stop", json!({})),
    ];
    for (id, (tool, arguments)) in (8..).zip(calls) {
        let call = json!({"name": tool, "arguments": arguments});
        server.send(json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": call}));
        server.send(json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}
        }));
    }
    // Once this is answered, all that was sent before is read.
    server.request(20, "ping", json!({}));
    fs::write(hatari.path("hatari.go"), "").unwrap();
    assert_eq!(server.answer(7)["structuredContent"]["met"], true);
    let kept = json!({"address": "0x1000", "length": 2});
    assert_eq!(server.call("read_memory", kept).unwrap()["bytes"], "0000");
    let refused = server.call("freeze", json!({})).unwrap_err();
    assert_eq!(refused, "the machine is frozen");
    assert!(!fs::exists(hatari.path("state")).unwrap());
}

#[test]
fn a_cancelled_run_leaves_the_machine_frozen_with_no_breakpoint() {
    // Left armed, a breakpoint would stop the machine that `resume` lets go.
    let once = format!("hit() {{ [ -n \"$ran\" ] && kill -SEGV $$; ran=1; {BEGUN}; false; }}");
    let hatari = False::with(SOUND, &once, "exit 0");
    let mut server = frozen(&hatari);
    run_on(&mut server, &hatari);
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert_eq!(
        server.call("freeze", json!({})).unwrap_err(),
        "the machine is frozen"
    );
    server.call("registers", json!({})).unwrap();
    server.call("resume", json!({})).unwrap();
}

#[test]
fn a_client_that_leaves_during_a_run_leaves_no_hatari() {
    let hatari = False::with(SOUND, &format!("hit() {{ {BEGUN}; false; }}"), "exit 0");
    let mut server = frozen(&hatari);
    let pid = children(server.child.id())[0];
    run_on(&mut server, &hatari);
    server.close_stdin();
    assert!(gone(pid));
    assert_eq!(hatari.sessions(), 0);
}

#[test]
fn a_run_longer_than_an_answer_is_waited_for() {
    // The running machine answers its fifo; the breakpoint matches after 12 seconds.
    let late = r#"
hit() {
    while :; do
        started=${started:-$(date +%s)}
        [ $(($(date +%s) - started)) -ge 12 ] && break
        [ -n "$asked" ] || { read -r _ _ asked <&3; value "$asked"; }
    done
    echo "1. CPU breakpoint condition(s) matched 1 times."
}"#;
    let hatari = False::with(SOUND, late, "exit 0");
    let mut server = frozen(&hatari);
    let until = json!({"condition": "pc = 1", "frames": 9});
    assert_eq!(
        server.call("run_until", until).unwrap(),
        json!({"state": "frozen", "met": true})
    );
}

#[test]
fn a_run_stopped_by_hand_or_by_a_dead_machine_is_told() {
    for (hit, why, left) in [
        ("hit() { :; }", "the debugger was opened by hand", true),
        (
            "hit() { sleep 60; }",
            "Hatari does not answer. The session is ended",
            false,
        ),
        (
            "hit() { kill -SEGV $$; }",
            "Hatari ended on its own: signal 11",
            false,
        ),
    ] {
        let hatari = False::with(SOUND, hit, "exit 0");
        let mut server = frozen(&hatari);
        let until = json!({"condition": "pc = 1", "frames": 9});
        let refused = server.call("run_until", until).unwrap_err();
        assert!(refused.starts_with(why), "{refused}");
        assert_eq!(server.call("registers", json!({})).is_ok(), left);
    }
}

#[test]
fn the_hardware_is_read_only_while_frozen_and_on_a_machine_it_is_known_for() {
    let hatari = False::sound();
    let mut server = hatari.server();
    let mut hardware = |request: Value, freeze: bool| {
        server.call("start", request).unwrap();
        if freeze {
            server.call("freeze", json!({})).unwrap();
        }
        let read = server.call("hardware", json!({}));
        server.call("stop", json!({})).unwrap();
        read
    };
    let mut request = hatari.request();
    assert_eq!(
        hardware(request.clone(), false).unwrap_err(),
        "the machine is running"
    );
    for machine in ["st", "megast"] {
        request["machine"] = json!(machine);
        let read = hardware(request.clone(), true).unwrap();
        let read = read["registers"].as_array().unwrap();
        assert_eq!(read.len(), 39);
        let last = json!({"address": "0x00fffa25", "name": "timer D reload", "value": "0xc0"});
        assert_eq!(read[38], last);
    }
    for machine in ["ste", "megaste", "tt", "falcon"] {
        request["machine"] = json!(machine);
        let refused = hardware(request.clone(), true).unwrap_err();
        assert!(refused.contains("only on an ST or a Mega ST"), "{refused}");
    }
}

#[test]
fn hardware_that_hatari_does_not_tell_whole_is_refused() {
    for (fault, why) in [
        (
            "mfp() { echo 'Active Edge: 0x00'; }",
            "\"Data Direction\" cannot be read in:",
        ),
        (
            "mfp() { echo 'Active Edge: 0x100'; }",
            "\"Active Edge\" cannot be read in:",
        ),
        ("save() { :; }", "nothing was read"),
    ] {
        let hatari = False::with(SOUND, fault, "exit 0");
        let mut server = frozen(&hatari);
        let refused = server.call("hardware", json!({})).unwrap_err();
        assert!(refused.starts_with(why), "{refused}");
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_saved_state_comes_back_in_this_session_and_in_a_later_one() {
    let hatari = False::sound();
    let file = json!({"file": hatari.path("a state.sav")});
    let write = |bytes| json!({"address": "0x70000", "bytes": bytes});
    let read = json!({"address": "0x70000", "length": 2});
    let mut server = hatari.server();
    for tool in ["save_state", "load_state"] {
        let refused = server.call(tool, file.clone()).unwrap_err();
        assert_eq!(refused, "no session is up");
    }
    server.call("start", hatari.request()).unwrap();
    for tool in ["save_state", "load_state"] {
        let refused = server.call(tool, file.clone()).unwrap_err();
        assert_eq!(refused, "the machine is running");
    }
    server.call("freeze", json!({})).unwrap();
    server.call("write_memory", write("1234")).unwrap();
    let done = json!({"file": file["file"], "state": "frozen"});
    assert_eq!(server.call("save_state", file.clone()).unwrap(), done);
    let kept = fs::read(hatari.path("a state.sav")).unwrap();
    // One that is there is never written over.
    let refused = server.call("save_state", file.clone()).unwrap_err();
    assert!(refused.contains("is already there"), "{refused}");
    assert_eq!(fs::read(hatari.path("a state.sav")).unwrap(), kept);

    server.call("write_memory", write("ffff")).unwrap();
    assert_eq!(server.call("load_state", file.clone()).unwrap(), done);
    let back = server.call("read_memory", read.clone()).unwrap();
    assert_eq!(back["bytes"], "1234");
    server.call("stop", json!({})).unwrap();

    let mut server = frozen(&hatari);
    server.call("load_state", file).unwrap();
    assert_eq!(server.call("read_memory", read).unwrap()["bytes"], "1234");
}

#[test]
fn a_state_of_another_machine_or_a_damaged_one_is_refused_and_costs_nothing() {
    let hatari = False::sound();
    let good = hatari.path("good.sav");
    let mut server = frozen(&hatari);
    server.call("save_state", json!({"file": good})).unwrap();
    let whole = fs::read(&good).unwrap();
    let mut flipped = whole.clone();
    let middle = whole.len() / 2;
    flipped[middle] ^= 0xff;
    // As Hatari writes it, with nothing to say of which machine it is.
    let bare = std::process::Command::new("sh")
        .args(["-c", "gzip -dc \"$0\" | gzip -nc", &good])
        .output()
        .unwrap()
        .stdout;
    for (bytes, why) in [
        (&b"no state"[..], "not a state that save_state wrote"),
        (&bare, "not a state that save_state wrote"),
        (&whole[..middle], "is damaged"),
        (&flipped, "is damaged"),
    ] {
        let file = hatari.path("bad.sav");
        fs::write(&file, bytes).unwrap();
        let refused = server
            .call("load_state", json!({"file": file}))
            .unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert!(refused.contains(&file), "{refused}");
    }
    let none = json!({"file": hatari.path("none.sav")});
    let refused = server.call("load_state", none).unwrap_err();
    assert!(refused.contains("none.sav: No such file"), "{refused}");
    let nowhere = json!({"file": hatari.path("nowhere/a.sav")});
    let refused = server.call("save_state", nowhere).unwrap_err();
    assert!(refused.contains("nowhere/a.sav: not written"), "{refused}");
    server.call("registers", json!({})).unwrap();

    fs::write(hatari.path("tos.img"), "another rom").unwrap();
    for (key, value) in [
        ("tos", json!(hatari.path("tos.img"))),
        ("machine", json!("ste")),
        ("memory_kib", json!(512)),
    ] {
        let mut request = hatari.request();
        request[key] = value;
        let mut server = hatari.server();
        server.call("start", request).unwrap();
        server.call("freeze", json!({})).unwrap();
        let refused = server
            .call("load_state", json!({"file": good}))
            .unwrap_err();
        assert!(
            refused.contains("is of another machine: hatari 2.6.1, st, 1024 KiB"),
            "{refused}"
        );
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_state_that_hatari_does_not_save_or_load_is_no_success() {
    for (fault, tool, why, left) in [
        (
            "statesave() { echo 'ERROR: Unable to save'; }",
            "save_state",
            "Hatari did not save the state:\nERROR: Unable to save",
            true,
        ),
        (
            "stateload() { echo 'ERROR: Unable to restore'; }",
            "load_state",
            "Hatari did not load the state:\nERROR: Unable to restore",
            false,
        ),
        (
            "stateload() { kill -ABRT $$; }",
            "load_state",
            "Hatari ended on its own: signal 6",
            false,
        ),
    ] {
        let hatari = False::with(SOUND, fault, "exit 0");
        let mut server = frozen(&hatari);
        let file = json!({"file": hatari.path("a.sav")});
        if tool == "load_state" {
            server.call("save_state", file.clone()).unwrap();
        }
        let refused = server.call(tool, file).unwrap_err();
        assert!(refused.starts_with(why), "{refused}");
        assert_eq!(server.call("registers", json!({})).is_ok(), left);
        assert_eq!(
            Path::new(&hatari.path("a.sav")).exists(),
            tool == "load_state"
        );
    }
}

#[test]
fn a_script_does_what_the_tools_do_and_answers_what_it_returns() {
    let hatari = False::sound();
    let run = |text: &str| json!({ "script": text });
    let mut server = hatari.server();
    let refused = server.call("script", run("return 1")).unwrap_err();
    assert_eq!(refused, "no session is up");
    server.call("start", hatari.request()).unwrap();
    let done = server
        .call(
            "script",
            run(r#"freeze()
           local sum = 0
           for i = 0, 3 do write_memory(0x70000 + i, string.char(i * 16)) end
           for i = 0, 3 do sum = sum + read_memory(0x70000 + i, 1):byte() end
           return {sum = sum, word = string.unpack(">I2", read_memory(0x70002, 2)),
                   met = run_until("pc = 0", 1), list = {1, 2.5, "x"}, pc = registers().pc,
                   video = hardware()[0xff8201]}"#),
        )
        .unwrap();
    let registers = server.call("registers", json!({})).unwrap();
    let pc = u32::from_str_radix(&registers["pc"].as_str().unwrap()[2..], 16).unwrap();
    let hardware = server.call("hardware", json!({})).unwrap();
    let video = hardware["registers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|one| one["address"] == "0x00ff8201")
        .unwrap();
    let video = u32::from_str_radix(&video["value"].as_str().unwrap()[2..], 16).unwrap();
    let returned = json!({"sum": 0x60, "word": 0x2030, "met": done["returned"]["met"],
        "list": [1, 2.5, "x"], "pc": pc, "video": video});
    assert_eq!(done, json!({ "returned": returned }));
    assert!(returned["met"].is_boolean());
    // What it wrote is there for the tools, and the machine as it left it.
    let read = json!({"address": "0x70000", "length": 4});
    assert_eq!(
        server.call("read_memory", read.clone()).unwrap()["bytes"],
        "00102030"
    );
    assert_eq!(
        server.call("script", run("resume()")).unwrap(),
        json!({"returned": null})
    );
    assert_eq!(
        server.call("read_memory", read).unwrap_err(),
        "the machine is running"
    );
}

#[test]
fn a_script_plays_a_scenario_with_keys_floppy_states_and_captures() {
    let plays = "hit() { echo 'ym write data reg=0x7 val=0x38 pc=70038'; \
                 echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, plays, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let folder = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{folder}/cwd")).unwrap();
    let text = format!(
        r#"local here = "{}"
        insert_floppy(here .. "disk.st")
        assert(press_key(0x39) == nil)
        freeze()
        insert_floppy(here .. "disk.st")
        write_memory(0x70000, "a")
        save_state(here .. "a.sav")
        write_memory(0x70000, "b")
        load_state(here .. "a.sav")
        capture(here .. "a.png")
        return {{held = read_memory(0x70000, 1), pictures = capture_frames(here .. "frames", 3),
                 writes = capture_sound(here .. "a.txt", 2)}}"#,
        hatari.path("")
    );
    let done = server.call("script", json!({"script": text})).unwrap();
    let pictures = json!([{"file": "0001.png", "first": 1, "frames": 3}]);
    let returned = json!({"held": "a", "pictures": pictures, "writes": 2});
    assert_eq!(done, json!({"returned": returned}));
    let events = fs::read_to_string(folder.join("events")).unwrap();
    assert_eq!(events, "keydown 0x39\nkeyup 0x39\n");
    let sound = fs::read_to_string(hatari.path("a.txt")).unwrap();
    assert_eq!(sound, "1 7 0x38\n2 7 0x38\n");
    for png in ["a.png", "frames/0001.png"] {
        let png = fs::read(hatari.path(png)).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }
}

#[test]
fn a_script_is_refused_what_the_tools_are_and_for_the_same_reason() {
    let hatari = False::sound();
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let (there, none) = (hatari.path("disk.st"), hatari.path("none/a"));
    let at = json!({"x": 1, "y": 1, "x_address": "0x70000", "y_address": "0x70002"});
    let of = |file: &str| json!({ "file": file });
    let sound = |frames: u32| json!({"file": hatari.path("new"), "frames": frames});
    let code = |address: &str, frames: u32| json!({"file": hatari.path("new"), "address": address, "length": 2, "frames": frames});
    let frames = |folder: &str, frames: u32| json!({"folder": folder, "frames": frames});
    let new = hatari.path("new");
    let calls = [
        (
            "press_key",
            json!({"scancode": "0x39", "frames": 501}),
            "(0x39, 501)".into(),
        ),
        (
            "capture_code",
            code("0x70000", 0),
            format!("('{new}', 0x70000, 2, 0)"),
        ),
        (
            "capture_code",
            code("0xa00000", 1),
            format!("('{new}', 0xa00000, 2, 1)"),
        ),
        (
            "load_symbols",
            json!({"file": new, "bss": "0x10"}),
            format!("('{new}', nil, nil, 16)"),
        ),
        (
            "capture_calls",
            json!({"file": new, "frames": 0}),
            format!("('{new}', 0)"),
        ),
        (
            "capture_calls",
            json!({"file": new, "frames": 1}),
            format!("('{new}', 1)"),
        ),
        ("press_key", json!({"scancode": "0x45"}), "(0x45)".into()),
        ("move_mouse", json!({"x": 1, "y": 0}), "(1, 0)".into()),
        ("move_mouse", json!({"x": 0, "y": 3201}), "(0, 3201)".into()),
        ("point_mouse", at, "(1, 1, 0x70000, 0x70002)".into()),
        (
            "mouse_button",
            json!({"button": "right", "action": "release"}),
            "('right', 'release')".into(),
        ),
        ("insert_floppy", of(&none), format!("('{none}')")),
        ("save_state", of(&there), format!("('{there}')")),
        ("load_state", of(&there), format!("('{there}')")),
        ("capture", of(&there), format!("('{there}')")),
        (
            "capture_frames",
            frames(&there, 1),
            format!("('{there}', 1)"),
        ),
        (
            "capture_frames",
            frames(&none, 1501),
            format!("('{none}', 1501)"),
        ),
        (
            "capture_sound",
            sound(0),
            format!("('{}', 0)", hatari.path("new")),
        ),
    ];
    let mut both = 0;
    for state in ["running", "frozen"] {
        for (tool, request, call) in &calls {
            let refused = server.call(tool, request.clone()).unwrap_err();
            let text = json!({"script": format!("\n{tool}{call}")});
            let why = server.call("script", text).unwrap_err();
            assert_eq!(why, format!("script:2: {refused}\nThe machine is {state}."));
            both += 1;
        }
        if state == "running" {
            server.call("freeze", json!({})).unwrap();
        }
    }
    assert_eq!(both, 2 * calls.len());
    let middle = json!({"script": "mouse_button('middle', 'click')"});
    let refused = server.call("script", middle).unwrap_err();
    assert!(refused.contains("unknown variant `middle`"), "{refused}");
}

#[test]
fn a_script_writes_so_many_files_and_runs_so_many_frames_and_no_more() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let file = hatari.path("");
    let ever = format!("for i = 1, 200 do capture('{file}' .. i .. '.png') end");
    let refused = server.call("script", json!({"script": ever})).unwrap_err();
    let why = "script:1: the script makes more than 100 calls that write a file";
    assert_eq!(refused, format!("{why}\nThe machine is frozen."));
    assert!(fs::exists(hatari.path("100.png")).unwrap());
    assert!(!fs::exists(hatari.path("101.png")).unwrap());

    let long = format!("capture_sound('{file}a.txt', 65535)");
    let refused = server.call("script", json!({"script": long})).unwrap_err();
    let why = "script:1: the script asks for more than 65535 frames";
    assert_eq!(refused, format!("{why}\nThe machine is frozen."));
}

#[test]
fn a_script_uses_the_keys_and_the_mouse_so_many_times_and_no_more() {
    let hatari = False::sound();
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let ever = json!({"script": "\nfor i = 1, 2000 do press_key(0x39) end"});
    let refused = server.call("script", ever).unwrap_err();
    let why = "script:2: the script uses the keys and the mouse more than 1000 times";
    assert_eq!(refused, format!("{why}\nThe machine is running."));
}

#[test]
fn a_script_cancelled_in_a_capture_keeps_no_picture() {
    let hatari = False::with(SOUND, "hit() { false; }", "exit 0");
    let mut server = frozen(&hatari);
    let folder = hatari.path("new");
    let text = format!("capture_frames('{folder}', 5)");
    let call = json!({"name": "script", "arguments": {"script": text}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(500));
    assert!(fs::exists(&folder).unwrap());
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    let refused = server.call("freeze", json!({})).unwrap_err();
    assert_eq!(refused, "the machine is frozen");
    assert!(!fs::exists(&folder).unwrap());
}

#[test]
fn a_script_that_fails_says_at_which_line_and_why() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let every = "local t = {} for i = 1, 60 do t = {t, t} end return t";
    for (text, why) in [
        (
            "\nreturn x.y",
            "script:2: attempt to index a nil value (global 'x')",
        ),
        ("\n\nreturn (", "script:3: unexpected symbol near <eof>"),
        ("\nfreeze()", "script:2: the machine is frozen"),
        (
            "local function f()\nreturn 1 end\nreturn f() + read_memory(0xa00000, 2)",
            "script:3: 0x00a00000",
        ),
        ("\nread_memory()", "script:2: bad argument #1"),
        ("\nerror('mine')", "script:2: mine"),
        (
            "return 0/0",
            "script:1: the script returns a number that is not finite",
        ),
        (
            "return '\\xff'",
            "script:1: the script returns bytes that are no text",
        ),
        (
            "return {1, x = 2}",
            "script:1: the script returns a table that is neither",
        ),
        ("return freeze", "script:1: the script returns a function"),
        (
            "return 1, 2",
            "script:1: the script returns more than one value",
        ),
        (every, "script:1: the script returns "),
        (
            "local t = {} t.t = t return t",
            "script:1: the script returns tables in one another",
        ),
        (
            "\nrun_until('pc = 0\\nquit', 1)",
            "script:2: the condition holds '\\n'",
        ),
        (
            "\nwrite_memory(0x70000, 0x4e71)",
            "script:2: write_memory takes a string of bytes, and this is of type integer",
        ),
        (
            "\nwrite_registers({d9 = 1})",
            "script:2: \"d9\" is no register: there are d0 to d7, a0 to a7, pc and sr",
        ),
        ("\nreturn tostring({})", "script:2: a table has no text"),
        (
            "\nreturn ('%s'):format(freeze)",
            "script:2: a function has no text",
        ),
        (
            "\nreturn ('%5p'):format('a')",
            "script:2: %p gives an address of this process",
        ),
        ("\nerror({})", "script:2: a table has no text"),
        ("\nassert(nil, {})", "script:2: a table has no text"),
        ("\nassert(1 == 2)", "script:2: assertion failed!"),
        ("\nassert(false, 'mine')", "script:2: mine"),
        (
            "\npairs({[{}] = 1})",
            "script:2: pairs has no order for a key that is a table",
        ),
        (
            "return {a = freeze, b = 0/0, c = '\\xff', d = freeze}",
            "script:1: the script returns a function",
        ),
        (
            "return {b = freeze, a = 0/0, c = '\\xff', d = freeze}",
            "script:1: the script returns a number that",
        ),
        (
            "return ('\\1'):rep(400000)",
            "script:1: the script returns more than 1048576 characters",
        ),
    ] {
        let run = json!({ "script": text });
        let refused = server.call("script", run.clone()).unwrap_err();
        assert!(refused.starts_with(why), "{text}: {refused}");
        assert!(refused.ends_with("\nThe machine is frozen."), "{refused}");
        assert!(!refused.contains("traceback"), "{refused}");
        assert_eq!(server.call("script", run).unwrap_err(), refused);
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_script_that_never_ends_is_stopped() {
    let hatari = False::sound();
    std::thread::scope(|all| {
        for (text, why) in [
            ("\nwhile true do end", "script:2: the script takes too long"),
            (
                "\ntable.sort({3, 1, 2}, function(a, b) while true do end end)",
                "script:2: the script takes too long",
            ),
            (
                "\nreturn ('a'):rep(60):find(('a*'):rep(30) .. 'b')",
                "script:2: the script takes too long",
            ),
            (
                "\ntable.move({}, 1, 1 << 62, 2)",
                "script:2: the script takes too long",
            ),
            (
                "local t = {}\nwhile true do t[#t + 1] = ('x'):rep(1000) .. #t end",
                "script:2: the script takes too much memory",
            ),
        ] {
            let hatari = &hatari;
            all.spawn(move || {
                let mut server = frozen(hatari);
                let refused = server
                    .call("script", json!({ "script": text }))
                    .unwrap_err();
                assert_eq!(refused, format!("{why}\nThe machine is frozen."));
                server.call("registers", json!({})).unwrap();
            });
        }
    });
}

#[test]
fn a_script_reaches_nothing_but_the_session_and_is_the_same_each_time() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let names =
        "local names = {} for name in pairs(_G) do names[#names + 1] = name end return names";
    let there = server.call("script", json!({ "script": names })).unwrap();
    assert_eq!(
        there,
        json!({"returned": [
        "_G", "_VERSION", "assert", "capture", "capture_calls", "capture_changes", "capture_code", "capture_frames",
        "capture_sound", "error", "fast_forward", "freeze", "hardware", "insert_floppy", "ipairs", "load_state", "load_symbols", "math", "mouse_button",
        "move_mouse", "pairs", "point_mouse", "press_key", "rawequal", "rawget", "rawlen",
        "rawset", "read_memory", "registers", "resume", "run_until", "save_state", "select",
        "string", "table", "tonumber", "tostring", "type", "write_memory", "write_registers"]})
    );
}

#[test]
fn a_script_runs_the_machine_for_so_many_frames_and_no_more() {
    let far = "hit() { frame=$((${frame:-100} + 25000)); echo '2. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, far, "exit 0");
    let mut server = frozen(&hatari);
    let twice = "return {run_until('pc = 0', 25000), run_until('pc = 0', 25000)}";
    let done = server.call("script", json!({ "script": twice })).unwrap();
    assert_eq!(done["returned"], json!([false, false]));
    let ever = json!({"script": "while true do run_until('pc = 0', 25000) end"});
    let refused = server.call("script", ever).unwrap_err();
    let why = "script:1: the script asks for more than 65535 frames\nThe machine is frozen.";
    assert_eq!(refused, why);
}

#[test]
fn a_cancelled_script_is_stopped_and_the_next_call_is_answered() {
    let hatari = False::with(SOUND, "hit() { false; }", "exit 0");
    for text in ["while true do end", "run_until('pc = 0', 9)"] {
        let mut server = frozen(&hatari);
        let held = children(server.child.id());
        let call = json!({"name": "script", "arguments": {"script": text}});
        server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
        std::thread::sleep(Duration::from_millis(500));
        let script = children(server.child.id())
            .into_iter()
            .find(|pid| !held.contains(pid))
            .unwrap();
        server.send(json!({
            "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
        }));
        assert!(gone(script));
        server.call("registers", json!({})).unwrap();
        server.call("resume", json!({})).unwrap();
        server.call("stop", json!({})).unwrap();
    }
}

#[test]
fn a_client_that_leaves_during_a_script_leaves_nothing() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let ever = "return ('a'):rep(60):find(('a*'):rep(30) .. 'b')";
    let call = json!({"name": "script", "arguments": {"script": ever}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(500));
    let held = children(server.child.id());
    assert_eq!(held.len(), 2);
    let left = Instant::now();
    server.close_stdin();
    assert!(held.into_iter().all(gone));
    // After the 5 seconds the SDK leaves to a call, and before the script's own limit.
    assert!(left.elapsed() < Duration::from_secs(8));
    assert_eq!(hatari.sessions(), 0);
}

#[test]
fn a_hatari_that_falls_during_a_script_is_told_as_such() {
    let hatari = False::with(SOUND, "registers() { kill -SEGV $$; }", "exit 0");
    let mut server = frozen(&hatari);
    let text = "\nregisters()";
    let refused = server
        .call("script", json!({ "script": text }))
        .unwrap_err();
    assert!(
        refused.starts_with("script:2: Hatari ended on its own: signal 11"),
        "{refused}"
    );
    assert!(!refused.contains("The machine is"), "{refused}");
    let refused = server.call("registers", json!({})).unwrap_err();
    assert_eq!(refused, "no session is up");
}

#[test]
fn a_script_gives_a_number_as_it_is() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let text = "local t = {} for i = 1, 200 do t[i] = 1 / i end return t";
    let done = server.call("script", json!({ "script": text })).unwrap();
    for (n, one) in done["returned"].as_array().unwrap().iter().enumerate() {
        assert_eq!(one.to_string().parse(), Ok(1.0 / (n + 1) as f64));
    }
    let same = "return tostring(1) .. tostring(nil) .. ('%d%%p%s'):format(2, true)";
    let done = server.call("script", json!({ "script": same })).unwrap();
    assert_eq!(done["returned"], "1nil2%ptrue");
}

#[test]
fn a_script_sorts_a_list_the_same_each_time() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let run = |server: &mut Server, text: &str| server.call("script", json!({"script": text}));
    // The first, the 250th and the last are the least: Lua's own sort splits such a list badly,
    // and then looks at the clock.
    let text = r#"
        local list = {}
        for i = 1, 1000 do
            local least = i == 1 or i == 250 or i == 1000
            list[i] = {key = least and 0 or i % 5 + 1, id = i}
        end
        table.sort(list, function(a, b) return a.key < b.key end)
        local ids = {}
        for i, one in ipairs(list) do ids[i] = one.id end
        return ids"#;
    let mut sorted: Vec<u32> = (1..=1000).collect();
    sorted.sort_by_key(|id| match id {
        1 | 250 | 1000 => 0,
        id => id % 5 + 1,
    });
    for _ in 0..3 {
        assert_eq!(run(&mut server, text).unwrap()["returned"], json!(sorted));
    }

    for (text, returned) in [
        (
            "local t = {3, 1.5, -2, 2^63, 9007199254740993, 9007199254740992.0, 1} \
             table.sort(t) return t",
            json!([
                -2,
                1,
                1.5,
                3,
                9007199254740992.0,
                9007199254740993u64,
                2f64.powi(63)
            ]),
        ),
        (
            "local t = {'b', 'a\\0b', 'B', 'a'} table.sort(t) return {t[1], t[3], t[4], #t[2]}",
            json!(["B", "a\0b", "b", 1]),
        ),
        (
            "local t = {1, 3, 2} table.sort(t, function(a, b) return a > b end) return t",
            json!([3, 2, 1]),
        ),
        ("local t = {} table.sort(t) return t", json!([])),
        (
            "local t = {} for i = 1, 100000 do t[i] = 'x' end t[100000] = 'a' \
             table.sort(t) return {t[1], t[2], #t}",
            json!(["a", "x", 100000]),
        ),
    ] {
        let done = run(&mut server, text).unwrap_or_else(|why| panic!("{text}: {why}"));
        assert_eq!(done["returned"], returned, "{text}");
    }

    for (text, why) in [
        (
            "\nlocal t = {1, 2, 3}\ntable.sort(t, function(a, b)\nreturn a.x < b.x end)",
            "script:4: attempt to index a number value (local 'a')",
        ),
        (
            "\ntable.sort({3, 1, 2}, function(a, b) error('no order') end)",
            "script:2: no order",
        ),
        (
            "\ntable.sort({1, 'a'})",
            "script:2: attempt to compare string with number",
        ),
        (
            "\ntable.sort({{}, {}})",
            "script:2: attempt to compare two table values",
        ),
        (
            "\ntable.sort({1, 0/0, 0})",
            "script:2: a value that is not a number has no order",
        ),
        (
            "\ntable.sort({1, 2, 3}, function(a, b) return true end)",
            "script:2: the comparison of a sort contradicts itself",
        ),
    ] {
        for _ in 0..2 {
            let refused = run(&mut server, text).unwrap_err();
            assert_eq!(refused, format!("{why}\nThe machine is frozen."), "{text}");
        }
    }
}

#[test]
fn a_hatari_that_falls_while_a_script_computes_is_not_told_as_running() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let pid = children(server.child.id())[0];
    let call = json!({"name": "script", "arguments": {"script": "resume() while true do end"}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(500));
    unsafe { libc::kill(pid as i32, libc::SIGSEGV) };
    let answer = server.answer(7);
    let refused = answer["content"][0]["text"].as_str().unwrap();
    assert!(
        refused.starts_with("script:1: the script takes too long\nHatari ended on its own"),
        "{refused}"
    );
}

#[test]
fn a_capture_is_an_image_kept_in_a_new_file() {
    let hatari = False::sound();
    let file = hatari.path("a.png");
    let capture = |server: &mut Server, file: &str| {
        let params = json!({"name": "capture", "arguments": {"file": file}});
        let result = server.request(50, "tools/call", params);
        let one = result["content"][0].clone();
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
        match result["isError"] == true {
            true => Err(one["text"].as_str().unwrap().to_owned()),
            false => Ok(one),
        }
    };
    let mut server = hatari.server();
    let refused = capture(&mut server, &file).unwrap_err();
    assert_eq!(refused, "no session is up");
    server.call("start", hatari.request()).unwrap();
    let refused = capture(&mut server, &file).unwrap_err();
    assert_eq!(refused, "the machine is running");
    server.call("freeze", json!({})).unwrap();

    // What the machine holds, set where the false one keeps it.
    let memory = children(server.child.id())[0];
    let memory = fs::read_link(format!("/proc/{memory}/cwd"))
        .unwrap()
        .join("mem");
    let memory = fs::File::options().write(true).open(memory).unwrap();
    let set = |at: u64, bytes: &[u8]| memory.write_all_at(bytes, at).unwrap();
    set(0xff8201, &[7, 0xff, 0]);
    let first = capture(&mut server, &file).unwrap();
    assert_eq!(first["mimeType"], "image/png");
    let kept = fs::read(&file).unwrap();
    assert!(kept.starts_with(b"\x89PNG\r\n\x1a\n"));
    let same = base64::prelude::BASE64_STANDARD.encode(&kept);
    assert_eq!(first["data"], json!(same));
    let refused = capture(&mut server, &file).unwrap_err();
    assert!(refused.contains("is already there"), "{refused}");
    assert_eq!(fs::read(&file).unwrap(), kept);

    let none = hatari.path("none.png");
    // Only two bits of the byte are the resolution.
    for (mode, name) in [(0xfd, "medium"), (2, "high"), (3, "unknown")] {
        set(0xff8260, &[mode]);
        let refused = capture(&mut server, &none).unwrap_err();
        assert!(
            refused.contains(&format!("in {name} resolution")),
            "{refused}"
        );
    }
    set(0xff8260, &[0xfc]);
    set(0xff8201, &[0x0f, 0xff, 0xff]);
    let refused = capture(&mut server, &none).unwrap_err();
    assert!(
        refused.starts_with("the video memory cannot be read: 0x000fff00"),
        "{refused}"
    );
    server.call("stop", json!({})).unwrap();

    let mut request = hatari.request();
    request["machine"] = json!("ste");
    server.call("start", request).unwrap();
    server.call("freeze", json!({})).unwrap();
    let refused = capture(&mut server, &none).unwrap_err();
    assert!(refused.contains("only on an ST or a Mega ST"), "{refused}");
    assert!(!Path::new(&none).exists());
}

#[test]
fn a_read_kept_as_a_file_holds_the_bytes_and_answers_none() {
    let hatari = False::sound();
    let file = hatari.path("a read.bin");
    let read = json!({"address": "0x70000", "length": 3, "file": file});
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let refused = server.call("read_memory", read.clone()).unwrap_err();
    assert_eq!(refused, "the machine is running");
    server.call("freeze", json!({})).unwrap();
    let write = json!({"address": "0x70000", "bytes": "00ff41"});
    server.call("write_memory", write).unwrap();
    let done = server.call("read_memory", read.clone()).unwrap();
    assert_eq!(done, json!({"address": "0x00070000", "length": 3}));
    assert_eq!(fs::read(&file).unwrap(), [0, 0xff, 0x41]);

    let write = json!({"address": "0x70000", "bytes": "000000"});
    server.call("write_memory", write).unwrap();
    let refused = server.call("read_memory", read).unwrap_err();
    assert!(refused.contains("is already there"), "{refused}");
    assert_eq!(fs::read(&file).unwrap(), [0, 0xff, 0x41]);
    let nowhere = json!({"address": "0x70000", "length": 3, "file": hatari.path("nowhere/a")});
    let refused = server.call("read_memory", nowhere).unwrap_err();
    assert!(refused.contains("nowhere/a: not written"), "{refused}");

    let hatari = False::with(SOUND, "save() { echo > \"$1\"; }", "exit 0");
    let file = hatari.path("short.bin");
    let read = json!({"address": "0x70000", "length": 3, "file": file});
    let refused = frozen(&hatari).call("read_memory", read).unwrap_err();
    assert!(
        refused.contains("1 bytes were read, and not 3"),
        "{refused}"
    );
    assert!(!Path::new(&file).exists());
}

#[test]
fn a_floppy_is_changed_on_a_running_or_a_frozen_machine_which_stays_so() {
    let keeps = "setopt() { cp \"$1\" seen; echo \"INFO : Inserted disk '$1' to drive A:.\"; }";
    let hatari = False::with(SOUND, keeps, "exit 0");
    let file = hatari.path("the second.st");
    fs::write(&file, "second").unwrap();
    let request = json!({ "file": file });
    let mut server = hatari.server();
    let refused = server.call("insert_floppy", request.clone()).unwrap_err();
    assert_eq!(refused, "no session is up");
    server.call("start", hatari.request()).unwrap();
    let folder = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{folder}/cwd")).unwrap();
    for state in ["running", "frozen"] {
        let done = server.call("insert_floppy", request.clone()).unwrap();
        assert_eq!(done, json!({"file": file, "state": state}));
        assert_eq!(fs::read(folder.join("seen")).unwrap(), b"second");
        fs::remove_file(folder.join("seen")).unwrap();
        // The Hatari that tried it is gone.
        assert_eq!(children(server.child.id()).len(), 1);
        assert_eq!(hatari.sessions(), 1);
        if state == "running" {
            server.call("freeze", json!({})).unwrap();
        }
    }
    let none = json!({"file": hatari.path("none.st")});
    let refused = server.call("insert_floppy", none).unwrap_err();
    assert!(refused.contains("none.st: No such file"), "{refused}");
    server.call("registers", json!({})).unwrap();
}

#[test]
fn a_floppy_that_hatari_does_not_take_is_no_success() {
    let hatari = False::with(
        SOUND,
        "setopt() { echo 'INFO : content unrecognized'; }",
        "exit 0",
    );
    let file = hatari.path("a.st");
    fs::write(&file, "a").unwrap();
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let refused = server
        .call("insert_floppy", json!({ "file": file }))
        .unwrap_err();
    assert!(
        refused.starts_with("Hatari did not take the floppy image"),
        "{refused}"
    );
    // The machine still runs.
    server.call("freeze", json!({})).unwrap();
}

#[test]
fn a_cancelled_change_of_floppy_changes_nothing() {
    let slow = "setopt() { echo > changed; }; [ -e ../slow ] && sleep 2";
    let hatari = False::with(SOUND, slow, "exit 0");
    let file = hatari.path("a.st");
    fs::write(&file, "a").unwrap();
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let pid = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
    fs::write(folder.join("../slow"), "").unwrap();
    let call = json!({"name": "insert_floppy", "arguments": {"file": file}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(500));
    let other = children(server.child.id())
        .into_iter()
        .find(|one| *one != pid)
        .unwrap();
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert!(gone(other));
    server.call("freeze", json!({})).unwrap();
    assert!(!folder.join("changed").exists());
    assert_eq!(hatari.sessions(), 1);
}

#[test]
fn a_floppy_that_could_not_be_tried_is_not_called_a_bad_one() {
    let hatari = False::sound();
    let file = hatari.path("a.st");
    fs::write(&file, "a").unwrap();
    let mut server = frozen(&hatari);
    fs::remove_file(hatari.path("tos.img")).unwrap();
    let refused = server
        .call("insert_floppy", json!({ "file": file }))
        .unwrap_err();
    assert!(
        refused.starts_with("the floppy image could not be tried: "),
        "{refused}"
    );
    assert!(refused.contains("tos.img: No such file"), "{refused}");
    server.call("registers", json!({})).unwrap();
}

#[test]
fn a_hatari_that_hangs_on_a_trial_does_not_end_the_session() {
    let hatari = False::with(
        SOUND,
        "[ -e ../hangs ] && debugger() { exec sleep 60; }",
        "exit 0",
    );
    let file = hatari.path("a.st");
    fs::write(&file, "a").unwrap();
    let mut server = frozen(&hatari);
    let pid = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
    fs::write(folder.join("../hangs"), "").unwrap();
    let refused = server
        .call("insert_floppy", json!({ "file": file }))
        .unwrap_err();
    assert!(!refused.contains("The session is ended"), "{refused}");
    assert!(refused.contains("the session is as it was"), "{refused}");
    server.call("registers", json!({})).unwrap();
}

#[test]
fn a_key_is_pressed_and_released_on_a_running_machine() {
    let hatari = False::sound();
    let press = |code: &str| json!({ "scancode": code });
    let mut server = hatari.server();
    let refused = server.call("press_key", press("0x39")).unwrap_err();
    assert_eq!(refused, "no session is up");
    server.call("start", hatari.request()).unwrap();
    let folder = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{folder}/cwd")).unwrap();
    let done = server.call("press_key", press("0x5")).unwrap();
    assert_eq!(
        done,
        json!({"scancode": "0x05", "frames": 5, "state": "running"})
    );
    // Hatari takes a lone digit for a character.
    let events = fs::read_to_string(folder.join("events")).unwrap();
    assert_eq!(events, "keydown 0x05\nkeyup 0x05\n");
    for none in [
        "0x00", "0x45", "0x5f", "0x73", "0x80", "0x139", "57", "a", "",
    ] {
        let refused = server.call("press_key", press(none)).unwrap_err();
        assert!(refused.contains("is no key of an ST"), "{none}: {refused}");
    }
    for frames in [0, 501] {
        let long = json!({"scancode": "0x39", "frames": frames});
        let refused = server.call("press_key", long).unwrap_err();
        assert_eq!(refused, "frames: a key is held for 1 to 500");
    }
    assert_eq!(fs::read_to_string(folder.join("events")).unwrap(), events);

    let hatari = False::with(
        SOUND,
        "event() { echo \"ERROR: unrecognized event: '$1'\"; }",
        "exit 0",
    );
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let refused = server.call("press_key", press("0x39")).unwrap_err();
    assert!(
        refused.starts_with("Hatari did not take the key:\nERROR: unrecognized"),
        "{refused}"
    );
    server.call("freeze", json!({})).unwrap();
}

#[test]
fn a_key_is_held_for_frames_and_never_left_down() {
    // An error of another matter is no refusal of the key.
    let noisy = "event() { echo \"$1 $2 ${frame:-100}\" >> events; echo 'ERROR: another matter'; }";
    let hatari = False::with(SOUND, noisy, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let folder = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{folder}/cwd")).unwrap();
    server
        .call("press_key", json!({"scancode": "0x39"}))
        .unwrap();
    let events = fs::read_to_string(folder.join("events")).unwrap();
    assert_eq!(events, "keydown 0x39 100\nkeyup 0x39 106\n");

    // A machine that makes no frame.
    let still = "event() { echo \"$1 $2\" >> events; }
        value() { case $value in $frame) set -- 100 ;; esac; printf '= %%1 (bin), #%d (dec), $%x (hex)\\n' \"$1\" \"$1\"; }";
    let hatari = False::with(SOUND, still, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let folder = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{folder}/cwd")).unwrap();
    let refused = server
        .call("press_key", json!({"scancode": "0x39"}))
        .unwrap_err();
    assert_eq!(refused, "the machine did not make 5 frames");
    let events = fs::read_to_string(folder.join("events")).unwrap();
    assert_eq!(events, "keydown 0x39\nkeyup 0x39\n");
}

/// What the machine does at each frame it makes: it reads its fifo, which the test fills.
const READS: &str = r#"hit() {
        while [ -e "$0.reads" ] && [ ${lines:-0} -lt 2 ]; do
            read -r _ word value <&3; lines=$((${lines:-0} + 1))
            case $word in keydown | keyup) event "$word" "$value" ;; e) value "$value" ;; esac
        done
        lines=0; turn=$((${turn:-0} + 1))
        # The frames between the press and the release have nothing to read.
        case $turn in 1) mv "$0.reads" "$0.kept" ;; 2) mv "$0.kept" "$0.reads" ;; esac
        echo '2. CPU breakpoint condition(s) matched 1 times.'
    }"#;

#[test]
fn a_frozen_machine_has_the_key_and_stays_frozen() {
    let hatari = False::with(SOUND, READS, "exit 0");
    let mut server = frozen(&hatari);
    let folder = children(server.child.id())[0];
    let folder = fs::read_link(format!("/proc/{folder}/cwd")).unwrap();
    fs::write(hatari.path("hatari.reads"), "").unwrap();
    let key = json!({"scancode": "0x39", "frames": 7});
    let done = server.call("press_key", key).unwrap();
    assert_eq!(
        done,
        json!({"scancode": "0x39", "frames": 7, "made": 0, "state": "frozen"})
    );
    let events = fs::read_to_string(folder.join("events")).unwrap();
    assert_eq!(events, "keydown 0x39\nkeyup 0x39\n");
    server.call("registers", json!({})).unwrap();
}

#[test]
fn a_key_that_hatari_does_not_take_at_the_next_frame_ends_the_session() {
    // It makes the frame and leaves its fifo unread.
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let refused = server
        .call("press_key", json!({"scancode": "0x39"}))
        .unwrap_err();
    let why = "Hatari did not take what it was given. The session is ended";
    assert!(refused.starts_with(why), "{refused}");
    let refused = server.call("registers", json!({})).unwrap_err();
    assert_eq!(refused, "no session is up");
}

#[test]
fn a_debugger_opened_by_hand_as_a_key_is_pressed_costs_no_session() {
    // As the machine has the key, or later, while it is held.
    let opens = "open() { [ -n \"$once\" ] || { once=1; debugger; }; }
        hit() { echo ran >> \"$0.did\"; echo '2. CPU breakpoint condition(s) matched 1 times.'; }";
    let at_once = "event() { echo \"$1\" >> \"$0.did\"; open; }";
    let held = "event() { echo \"$1\" >> \"$0.did\"; down=1; }
        value() { printf '= %%1 (bin), #%d (dec), $%x (hex)\\n' \"$1\" \"$1\"; [ -z \"$down\" ] || open; }";
    for by_hand in [at_once, held] {
        let hatari = False::with(SOUND, &format!("{opens}\n{by_hand}"), "exit 0");
        let mut server = hatari.server();
        server.call("start", hatari.request()).unwrap();
        let refused = server
            .call("press_key", json!({"scancode": "0x39"}))
            .unwrap_err();
        assert!(
            refused.starts_with("the debugger was opened by hand"),
            "{refused}"
        );
        server.call("registers", json!({})).unwrap();
        // It stays where it was stopped, and has the release once it runs.
        let did = || fs::read_to_string(hatari.path("hatari.did")).unwrap();
        assert_eq!(did(), "keydown\n");
        server.call("resume", json!({})).unwrap();
        assert_eq!(did(), "keydown\nkeyup\n");
    }
}

#[test]
fn what_stops_the_machine_as_it_gets_its_speed_back_is_told_before_a_refused_key() {
    // The third time that it is told its speed: fast, then held back for the key, then fast.
    for (stops, why, then) in [
        ("kill -SEGV $$", "Hatari ended", "no session is up"),
        (
            "[ -n \"$once\" ] || { once=1; debugger; }",
            "the debugger was opened by hand",
            "the machine is frozen",
        ),
    ] {
        let first = format!(
            "event() {{ echo 'unrecognized event'; }}
            value() {{
                [ \"$(grep -c . \"$0.speed\" 2> /dev/null)\" != 3 ] || {{ {stops}; }}
                printf '= %%1 (bin), #%d (dec), $%x (hex)\\n' \"$1\" \"$1\"
            }}"
        );
        let hatari = False::with(SOUND, &first, "exit 0");
        let mut server = hatari.server();
        server.call("start", hatari.request()).unwrap();
        server.call("fast_forward", json!({"on": true})).unwrap();
        let key = json!({"scancode": "0x39"});
        let refused = server.call("press_key", key).unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert_eq!(server.call("freeze", json!({})).unwrap_err(), then);
    }
}

#[test]
fn a_key_is_released_when_the_frame_of_its_press_is_cut_short() {
    // The machine reads the press and its marker, and is reset.
    let reset = "event() { echo \"$1\" >> \"$0.did\"; }
        hit() {
            read -r _ word value <&3; event \"$word\"; read -r _ word value <&3; value \"$value\"
            echo '3. CPU breakpoint condition(s) matched 1 times.'
        }";
    let hatari = False::with(SOUND, reset, "exit 0");
    let mut server = frozen(&hatari);
    let refused = server
        .call("press_key", json!({"scancode": "0x39"}))
        .unwrap_err();
    assert!(refused.starts_with("the machine was reset"), "{refused}");
    server.call("resume", json!({})).unwrap();
    let did = fs::read_to_string(hatari.path("hatari.did")).unwrap();
    assert_eq!(did, "keydown\nkeyup\n");
}

#[test]
fn the_mouse_is_refused_where_it_cannot_be_moved() {
    let hatari = False::sound();
    let mut server = hatari.server();
    let to = |x: i32| json!({"x": x, "y": 0});
    let kept = json!({"x": 1, "y": 1, "x_address": "0x70000", "y_address": "0x70002"});
    let click = |button: &str| json!({"button": button, "action": "click"});
    let calls = [
        ("move_mouse", to(1)),
        ("point_mouse", kept),
        ("mouse_button", click("left")),
        (
            "mouse_button",
            json!({"button": "left", "action": "double"}),
        ),
    ];
    for (tool, call) in &calls {
        let refused = server.call(tool, call.clone()).unwrap_err();
        assert_eq!(refused, "no session is up");
    }
    server.call("start", hatari.request()).unwrap();
    for (tool, call) in &calls {
        let refused = server.call(tool, call.clone()).unwrap_err();
        assert!(refused.contains("this session has none"), "{refused}");
        assert!(refused.contains("`xvfb-run -a hatarigato`"), "{refused}");
    }
    for far in [3201, i32::MIN] {
        let refused = server.call("move_mouse", to(far)).unwrap_err();
        assert_eq!(refused, "a move is of 3200 pixels at most each way");
    }
    server.call("mouse_button", click("middle")).unwrap_err();
    let right = json!({"button": "right", "action": "double"});
    let refused = server.call("mouse_button", right).unwrap_err();
    assert_eq!(refused, "only the left button is clicked twice");
    server.call("freeze", json!({})).unwrap();
    for (tool, call) in &calls {
        let refused = server.call(tool, call.clone()).unwrap_err();
        assert!(refused.contains("this session has none"), "{refused}");
    }
}

#[test]
fn successive_frames_are_kept_in_an_empty_folder_only() {
    // The screen changes as the third frame ends.
    let changes = "hit() {
            turn=$((${turn:-0} + 1))
            [ $turn = 4 ] && printf 'a' | dd of=mem bs=1 conv=notrunc 2>&1
            echo '2. CPU breakpoint condition(s) matched 1 times.'
        }";
    let hatari = False::with(SOUND, changes, "exit 0");
    let mut server = frozen(&hatari);
    let ask = |folder: &str, frames: u32| json!({"folder": hatari.path(folder), "frames": frames});

    fs::create_dir(hatari.path("full")).unwrap();
    fs::write(hatari.path("full/a"), "").unwrap();
    fs::create_dir(hatari.path("locked")).unwrap();
    fs::set_permissions(hatari.path("locked"), fs::Permissions::from_mode(0o555)).unwrap();
    for (folder, frames, why) in [
        ("full", 5, "full: it already holds something"),
        ("disk.st", 5, "disk.st: Not a directory"),
        ("locked", 5, "locked: Permission denied"),
        ("none/new", 5, "none/new: No such file"),
        ("new", 0, "frames: 1 to 1500 are captured"),
        ("new", 1501, "frames: 1 to 1500 are captured"),
    ] {
        let refused = server
            .call("capture_frames", ask(folder, frames))
            .unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    assert!(!fs::exists(hatari.path("new")).unwrap());

    let shown = server.call("capture_frames", ask("new", 5)).unwrap();
    let pictures = json!([
        {"file": "0001.png", "first": 1, "frames": 2},
        {"file": "0003.png", "first": 3, "frames": 3},
    ]);
    assert_eq!(shown, json!({"pictures": pictures, "state": "frozen"}));
    assert_eq!(fs::read_dir(hatari.path("new")).unwrap().count(), 2);
    let first = fs::read(hatari.path("new/0001.png")).unwrap();
    assert!(first.starts_with(b"\x89PNG"));
    assert_ne!(first, fs::read(hatari.path("new/0003.png")).unwrap());

    server.call("resume", json!({})).unwrap();
    let refused = server.call("capture_frames", ask("b", 5)).unwrap_err();
    assert_eq!(refused, "the machine is running");
}

#[test]
fn a_cancelled_capture_of_frames_keeps_nothing_and_leaves_the_machine_frozen() {
    let hatari = False::with(SOUND, &format!("hit() {{ {BEGUN}; false; }}"), "exit 0");
    let mut server = frozen(&hatari);
    let folder = hatari.path("new");
    let call = json!({"name": "capture_frames", "arguments": {"folder": folder, "frames": 5}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    begun(&hatari);
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert_eq!(
        server.call("freeze", json!({})).unwrap_err(),
        "the machine is frozen"
    );
    assert!(!fs::exists(folder).unwrap());
}

fn ask_sound(hatari: &False, file: &str, frames: u32) -> Value {
    json!({"file": hatari.path(file), "frames": frames})
}

#[test]
fn each_write_to_the_sound_chip_is_kept_with_its_frame() {
    // The first run goes to the next frame. The two writes of a frame are the same.
    let plays = r#"
hit() {
    n=$((${n:-0} + 1))
    for _ in 1 2; do
        printf 'ym write ff8802=0x%x video_cyc=148 148@0 pc=70038 instr_cycle 12\n' $n
        printf 'ym write data reg=0xa val=0x%x video_cyc=148 148@0 pc=70038 instr_cycle 12\n' $n
    done
    echo "ym write ignored ff8803=0x0 video_cyc=180 180@0 pc=70040 instr_cycle 24"
    echo "1. CPU breakpoint condition(s) matched 1 times."
}"#;
    let hatari = False::with(SOUND, plays, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let running = server.call("capture_sound", ask_sound(&hatari, "a", 2));
    assert_eq!(running.unwrap_err(), "the machine is running");
    server.call("freeze", json!({})).unwrap();
    for (file, frames, why) in [
        ("a", 0, "frames: 0"),
        ("disk.st", 2, "already there"),
        ("nowhere/a", 2, "not written"),
    ] {
        let refused = server.call("capture_sound", ask_sound(&hatari, file, frames));
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    assert!(!fs::exists(hatari.path("hatari.traced")).unwrap());

    let done = server.call("capture_sound", ask_sound(&hatari, "a", 2));
    assert_eq!(
        done.unwrap(),
        json!({"file": hatari.path("a"), "writes": 4, "state": "frozen"})
    );
    let kept = fs::read_to_string(hatari.path("a")).unwrap();
    assert_eq!(kept, "1 10 0x02\n1 10 0x02\n2 10 0x03\n2 10 0x03\n");
    let traced = fs::read_to_string(hatari.path("hatari.traced")).unwrap();
    assert_eq!(traced, "psg_write\nnone\n");
}

#[test]
fn sounds_that_are_not_whole_are_refused() {
    let matched = r#"echo "1. CPU breakpoint condition(s) matched 1 times.""#;
    for (plays, why) in [
        // More than the server keeps of what Hatari writes.
        (
            "yes 'ym write data reg=0x7 val=0x38 pc=70038' | head -n 20000",
            "frame 1 has more writes",
        ),
        // It can still be there whole, but would not be after other calls.
        (
            "yes 'ym write data reg=0x7 val=0x38 pc=70038' | head -n 7000",
            "frame 1 has more writes",
        ),
        ("echo 'ym reset video_cyc=240'", "resets the sound chip"),
        ("echo 'ym write data reg=0x7 val='", "cannot be read in"),
    ] {
        let hatari = False::with(SOUND, &format!("hit() {{ {plays}; {matched}; }}"), "exit 0");
        let mut server = frozen(&hatari);
        let refused = server.call("capture_sound", ask_sound(&hatari, "a", 2));
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert!(!fs::exists(hatari.path("a")).unwrap());
        let traced = fs::read_to_string(hatari.path("hatari.traced")).unwrap();
        assert_eq!(traced, "psg_write\nnone\n");
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_cancelled_capture_of_sound_keeps_nothing_and_leaves_no_trace() {
    // The first run ends, and the one that is traced does not.
    let once = "hit() { [ -z \"$ran\" ] || return 1; ran=1; \
                echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, once, "exit 0");
    let mut server = frozen(&hatari);
    let call = json!({"name": "capture_sound", "arguments": ask_sound(&hatari, "a", 5)});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert_eq!(
        server.call("freeze", json!({})).unwrap_err(),
        "the machine is frozen"
    );
    assert!(!fs::exists(hatari.path("a")).unwrap());
    let traced = fs::read_to_string(hatari.path("hatari.traced")).unwrap();
    assert_eq!(traced, "psg_write\nnone\n");
}

fn ask_code(hatari: &False, address: &str, length: u32) -> Value {
    json!({"file": hatari.path("a"), "address": address, "length": length, "frames": 2})
}

/// A profile of two pages, in the words of Hatari.
const PROFILE: &str = r##"
profile() {
    case $2 in
        \$6fff8) echo "# disassembly with profile data"
            echo "0006fffe 203c 1234 5678           move.l #\$12345678,d0               0.00% (1, 12, 0, 0)"
            echo "a_name:"
            echo "00070004 4e71                     nop                                0.00% (1, 4, 0, 0)"
            echo "[...]"
            echo "Disassembled 2 (of active 4) CPU addresses." ;;
        \$70006) echo "00070008 23fc 1234 5678 0001 0000 move.l #\$12345678,\$00010000 [12345678] 0.00% (1, 28, 0, 0)"
            echo "00070012 60fe                     bra.b #\$fe == \$00070012 (T)       62.43% (435579, 5226948, 0, 0)"
            echo "Disassembled last 2 (of active 4) CPU addresses, wrapping..." ;;
    esac
}"##;

#[test]
fn the_code_that_ran_is_kept_by_ranges() {
    let hatari = False::with(SOUND, PROFILE, "exit 0");
    let mut server = frozen(&hatari);
    let done = server.call("capture_code", ask_code(&hatari, "0x70000", 0x13));
    assert_eq!(
        done.unwrap(),
        json!({"file": hatari.path("a"), "ranges": 2, "state": "frozen"})
    );
    let kept = fs::read_to_string(hatari.path("a")).unwrap();
    assert_eq!(kept, "0x00070000 0x00070006\n0x00070008 0x00070013\n");
    let asked = fs::read_to_string(hatari.path("hatari.profiled")).unwrap();
    assert_eq!(asked, "on\noff\naddresses $6fff8\naddresses $70006\n");
    let again = server.call("capture_code", ask_code(&hatari, "0x70000", 2));
    assert!(again.unwrap_err().contains("already there"));
}

#[test]
fn code_is_looked_for_in_the_rom_from_its_start_on() {
    let empty = "profile() { [ $1 != addresses ] || echo 'Disassembled last 0 (of active 4)'; }";
    let hatari = False::with(SOUND, empty, "exit 0");
    // Below $e00000 there is nothing: Hatari would take it for the end.
    let mut image = vec![0; 0x40000];
    image[..12].copy_from_slice(&[0x60, 0x2e, 1, 6, 0, 0xe0, 0, 0x30, 0, 0xe0, 0, 0]);
    fs::write(hatari.path("tos.img"), image).unwrap();
    let mut server = frozen(&hatari);
    let request = ask_code(&hatari, "0xe00004", 0x100);
    server.call("capture_code", request).unwrap();
    let asked = fs::read_to_string(hatari.path("hatari.profiled")).unwrap();
    assert_eq!(asked, "on\noff\naddresses $e00000\n");
}

#[test]
fn code_is_not_told_on_a_machine_whose_instructions_are_longer() {
    let hatari = False::with(SOUND, PROFILE, "exit 0");
    for machine in ["tt", "falcon"] {
        let mut server = hatari.server();
        let mut request = hatari.request();
        request["machine"] = json!(machine);
        server.call("start", request).unwrap();
        server.call("freeze", json!({})).unwrap();
        let refused = server.call("capture_code", ask_code(&hatari, "0x70000", 2));
        assert!(refused.unwrap_err().contains("not on a TT or a Falcon"));
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_profile_that_is_not_whole_is_refused() {
    for said in [
        "",
        "Disassembled 2 (of active 4) CPU addresses.",
        "Disassembled last nothing",
    ] {
        let short = format!("profile() {{ [ $1 = on ] || echo '{said}'; }}");
        let hatari = False::with(SOUND, &short, "exit 0");
        let mut server = frozen(&hatari);
        let refused = server.call("capture_code", ask_code(&hatari, "0x70000", 2));
        let refused = refused.unwrap_err();
        assert!(refused.starts_with("the profile cannot be read in:"));
        assert!(!fs::exists(hatari.path("a")).unwrap());
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_cancelled_capture_of_code_keeps_nothing_and_leaves_no_profile() {
    let once = "hit() { [ -z \"$ran\" ] || return 1; ran=1; \
                echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, once, "exit 0");
    let mut server = frozen(&hatari);
    let call = json!({"name": "capture_code", "arguments": ask_code(&hatari, "0x70000", 2)});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert_eq!(
        server.call("freeze", json!({})).unwrap_err(),
        "the machine is frozen"
    );
    assert!(!fs::exists(hatari.path("a")).unwrap());
    let asked = fs::read_to_string(hatari.path("hatari.profiled")).unwrap();
    assert_eq!(asked, "on\noff\n");
}

/// The machine is frozen at $fc62bc, which is the start of `here`.
const NAMES: &str =
    "# as nm writes it\n62bc T here\n\n0006f000 t play_music\n20 D table\n4 b left\n7 A seven\n";

fn load(server: &mut Server, hatari: &False, text: &str) -> Result<Value, String> {
    fs::write(hatari.path("names"), text).unwrap();
    let request = json!({"file": hatari.path("names"), "text": "0xfc0000", "data": "0x20000",
        "bss": "0x30000"});
    server.call("load_symbols", request)
}

#[test]
fn symbols_are_moved_by_the_offset_of_their_section() {
    let keep = "symbols() { cp $1 \"$0.given\"; echo \"Loaded $(grep -c . $1) symbols (1 for code) from '$1'.\"; }";
    let hatari = False::with(SOUND, keep, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let running = load(&mut server, &hatari, NAMES).unwrap_err();
    assert_eq!(running, "the machine is running");
    server.call("freeze", json!({})).unwrap();
    // Above the 24 bits of an address.
    let above = load(&mut server, &hatari, NAMES).unwrap_err();
    assert!(above.contains("line 4: the address is above"), "{above}");
    let names = NAMES.replace("0006f000", "00000ffe");
    assert_eq!(
        load(&mut server, &hatari, &names).unwrap(),
        json!({"file": hatari.path("names"), "symbols": 5, "state": "frozen"})
    );
    assert_eq!(
        fs::read_to_string(hatari.path("hatari.given")).unwrap(),
        "7 A seven\n20020 D table\n30004 b left\nfc0ffe t play_music\nfc62bc T here\n"
    );
}

#[test]
fn a_file_of_symbols_that_would_not_be_whole_is_refused() {
    let hatari = False::with(SOUND, "", "exit 0");
    let mut server = frozen(&hatari);
    let long = format!("10 T {}", "a".repeat(129));
    for (text, why) in [
        ("", "it holds no symbol"),
        ("10 T a\n10", "line 2: an address, a type and a name"),
        ("10 T two words", "line 1: an address, a type and a name"),
        ("$10 T a", "\"$10\" is no hexadecimal address"),
        ("10 X a", "\"X\" is no type"),
        // Hatari would cut each of them there, and say that it is loaded.
        ("10 T a$1", "\"a$1\" holds one of $ ? @ ;"),
        ("10 T a?1", "\"a?1\" holds one of $ ? @ ;"),
        ("10 T a@1", "\"a@1\" holds one of $ ? @ ;"),
        ("10 T a;1", "\"a;1\" holds one of $ ? @ ;"),
        ("10 T a\n20 T a", "line 2: \"a\" is there twice"),
        ("10 T a\n10 T b", "line 2: \"b\" has the address of \"a\""),
        (&long, "a name has 128 ASCII characters at most"),
        ("10 T \u{e9}", "a name has 128 ASCII characters at most"),
    ] {
        let refused = load(&mut server, &hatari, text).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    let request = json!({"file": hatari.path("nowhere")});
    let refused = server.call("load_symbols", request).unwrap_err();
    assert!(refused.contains("No such file"), "{refused}");
    // Hatari was asked for none of them.
    assert!(!fs::exists(hatari.path("hatari.symbols")).unwrap());
}

#[test]
fn symbols_that_hatari_does_not_all_take_leave_the_ones_before() {
    let part =
        "symbols() { [ -e \"$0.all\" ] || echo \"Loaded 2 symbols (2 for code) from '$1'.\"; }";
    let hatari = False::with(SOUND, part, "exit 0");
    let mut server = frozen(&hatari);
    let refused = load(&mut server, &hatari, "10 T a").unwrap_err();
    assert!(refused.contains("does not take all of it"), "{refused}");
    load(&mut server, &hatari, "10 T a\n20 T b").unwrap();
    fs::write(hatari.path("hatari.all"), "").unwrap();
    let refused = load(&mut server, &hatari, "10 T c\n20 T d").unwrap_err();
    assert!(refused.contains("does not take all of it"), "{refused}");
    let asked = fs::read_to_string(hatari.path("hatari.symbols")).unwrap();
    assert_eq!(asked, "new\nfree\nnew\nnew\nsymbols\n");
}

fn ask_calls(hatari: &False, file: &str, frames: u32) -> Value {
    json!({"file": hatari.path(file), "frames": frames})
}

#[test]
fn each_start_of_a_routine_is_kept_with_its_frame() {
    // Hatari tells `here` as it stops there, and not again as it goes on.
    let plays = "hit() { printf 'play\\nplayer\\nplay it\\nplay\\nhere\\n'; \
                 echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, plays, "exit 0");
    let mut server = frozen(&hatari);
    let none = server.call("capture_calls", ask_calls(&hatari, "a", 2));
    assert!(none.unwrap_err().contains("no routine has a name"));
    load(&mut server, &hatari, "62bc T here\n10 T play").unwrap();
    for (file, frames, why) in [
        ("a", 0, "frames: 0"),
        ("disk.st", 2, "already there"),
        ("nowhere/a", 2, "not written"),
    ] {
        let refused = server.call("capture_calls", ask_calls(&hatari, file, frames));
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    assert!(!fs::exists(hatari.path("hatari.traced")).unwrap());

    let done = server.call("capture_calls", ask_calls(&hatari, "a", 2));
    assert_eq!(
        done.unwrap(),
        json!({"file": hatari.path("a"), "starts": 6, "state": "frozen"})
    );
    let kept = fs::read_to_string(hatari.path("a")).unwrap();
    assert_eq!(kept, "1 here\n1 play\n1 play\n2 here\n2 play\n2 play\n");
    let traced = fs::read_to_string(hatari.path("hatari.traced")).unwrap();
    assert_eq!(traced, "cpu_symbols\nnone\n");
}

#[test]
fn starts_that_cannot_all_be_told_are_refused() {
    for (plays, why) in [
        ("yes here | head -n 60000", "frame 1 has more starts"),
        ("echo play", "frame 1 cannot be told apart"),
    ] {
        let hit =
            format!("hit() {{ {plays}; echo '1. CPU breakpoint condition(s) matched 1 times.'; }}");
        let hatari = False::with(SOUND, &hit, "exit 0");
        let mut server = frozen(&hatari);
        load(&mut server, &hatari, "62bc T here\n10 T play").unwrap();
        let refused = server.call("capture_calls", ask_calls(&hatari, "a", 2));
        let refused = refused.unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert!(!fs::exists(hatari.path("a")).unwrap());
        let traced = fs::read_to_string(hatari.path("hatari.traced")).unwrap();
        assert_eq!(traced, "cpu_symbols\nnone\n");
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_cancelled_capture_of_calls_keeps_nothing_and_leaves_no_trace() {
    let once = "hit() { [ -z \"$ran\" ] || return 1; ran=1; \
                echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, once, "exit 0");
    let mut server = frozen(&hatari);
    load(&mut server, &hatari, "10 T play").unwrap();
    let call = json!({"name": "capture_calls", "arguments": ask_calls(&hatari, "a", 5)});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert_eq!(
        server.call("freeze", json!({})).unwrap_err(),
        "the machine is frozen"
    );
    assert!(!fs::exists(hatari.path("a")).unwrap());
    let traced = fs::read_to_string(hatari.path("hatari.traced")).unwrap();
    assert_eq!(traced, "cpu_symbols\nnone\n");
}

fn ask_changes(hatari: &False, file: &str, address: &str, size: u32, frames: u32) -> Value {
    json!({"file": hatari.path(file), "address": address, "size": size, "frames": frames})
}

#[test]
fn each_change_of_a_value_is_kept_with_its_instruction() {
    // The value goes 0, 1, 2 in the first frame, and stays there. Hatari can tell of the last
    // change once it has told that the machine stops.
    let changes = r#"
hit() {
    [ -z "$ran" ] || { ran=$((ran + 1)); }
    if [ "${ran:=1}" = 2 ]; then
        printf '  $70000 = $1\n00000010 5279 0007 0000 addq.w #$01,$00070000.l [0001]\n'
        echo '1. CPU breakpoint condition(s) matched 1 times.'
        printf '  $70000 = $2\nplay:\n00000020 5279 0007 0000 addq.w #$01,$00070000.l [0002]\n'
        printf '\0\2' | dd of=mem bs=1 seek=$((0x70000)) conv=notrunc 2>&1
    else
        echo '1. CPU breakpoint condition(s) matched 1 times.'
    fi
}
breakpoint() {
    case $1 in
        all*) armed=0 ;;
        *:quiet*) echo "$1" >> "$0.broken"; echo "-> Track value changes, show value(s) when matched." ;;
        *) armed=$((armed + 1)); echo "CPU condition breakpoint $armed with 1 condition(s) added:" ;;
    esac
}"#;
    let hatari = False::with(SOUND, changes, "exit 0");
    let mut server = frozen(&hatari);
    for (request, why) in [
        (
            ask_changes(&hatari, "a", "0x70000", 3, 2),
            "1, 2 or 4 bytes",
        ),
        (
            ask_changes(&hatari, "a", "0x70001", 2, 2),
            "0x00070001 is odd",
        ),
        (
            ask_changes(&hatari, "a", "0xfc0000", 2, 2),
            "not all in RAM",
        ),
        (ask_changes(&hatari, "a", "0x70000", 2, 0), "frames: 0"),
        (
            ask_changes(&hatari, "disk.st", "0x70000", 2, 2),
            "already there",
        ),
    ] {
        let refused = server.call("capture_changes", request).unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    assert!(!fs::exists(hatari.path("hatari.history")).unwrap());
    load(&mut server, &hatari, "20 A play").unwrap();
    let request = ask_changes(&hatari, "a", "0x70000", 2, 2);
    assert_eq!(
        server.call("capture_changes", request).unwrap(),
        json!({"file": hatari.path("a"), "changes": 2, "state": "frozen"})
    );
    assert_eq!(
        fs::read_to_string(hatari.path("a")).unwrap(),
        "1 0x00000010 0x0000 0x0001\n1 0x00000020 0x0001 0x0002 play\n"
    );
    let asked = fs::read_to_string(hatari.path("hatari.broken")).unwrap();
    let teller = "( $70000 ).w ! ( $70000 ).w :trace :quiet :noinit :file changed\n";
    assert_eq!(asked.matches(teller).count(), 2, "{asked}");
    let history = fs::read_to_string(hatari.path("hatari.history")).unwrap();
    assert_eq!(history, "cpu\noff\n");
}

#[test]
fn changes_that_are_not_whole_are_refused() {
    let line = "00000010 5279 0007 0000 addq.w";
    for (told, why) in [
        (r"  $70000 = $1\n".to_string(), "in frame 1 cannot be read"),
        (
            r"  $70000 = $1\n1\n2\n".to_string() + line,
            "in frame 1 cannot be read",
        ),
        // The memory holds 0.
        (r"  $70000 = $1\n".to_string() + line, "is 0x0, and not 0x1"),
    ] {
        let hit = format!(
            "hit() {{ [ -z \"$ran\" ] || printf '{told}\\n'; ran=1; \
             echo '1. CPU breakpoint condition(s) matched 1 times.'; }}"
        );
        let hatari = False::with(SOUND, &hit, "exit 0");
        let mut server = frozen(&hatari);
        let request = ask_changes(&hatari, "a", "0x70000", 2, 2);
        let refused = server.call("capture_changes", request).unwrap_err();
        assert!(refused.contains(why), "{refused}");
        assert!(!fs::exists(hatari.path("a")).unwrap());
        let history = fs::read_to_string(hatari.path("hatari.history")).unwrap();
        assert_eq!(history, "cpu\noff\n");
        server.call("registers", json!({})).unwrap();
    }
}

#[test]
fn a_cancelled_capture_of_changes_keeps_nothing_and_leaves_no_history() {
    let once = "hit() { [ -z \"$ran\" ] || return 1; ran=1; \
                echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, once, "exit 0");
    let mut server = frozen(&hatari);
    let request = ask_changes(&hatari, "a", "0x70000", 2, 5);
    let call = json!({"name": "capture_changes", "arguments": request});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    assert_eq!(
        server.call("freeze", json!({})).unwrap_err(),
        "the machine is frozen"
    );
    assert!(!fs::exists(hatari.path("a")).unwrap());
    let history = fs::read_to_string(hatari.path("hatari.history")).unwrap();
    assert_eq!(history, "cpu\noff\n");
}

#[test]
fn code_that_ran_is_kept_without_the_symbols_which_are_there_again_after() {
    // With names, Hatari's profiler also follows each call, for as long as it runs.
    let order = "profile() { echo \"profile $1\" >> \"$0.symbols\"; \
                 [ $1 != addresses ] || echo 'Disassembled last 0 (of active 4)'; }";
    let hatari = False::with(SOUND, order, "exit 0");
    let mut server = frozen(&hatari);
    load(&mut server, &hatari, "10 T play").unwrap();
    server
        .call("capture_code", ask_code(&hatari, "0x70000", 2))
        .unwrap();
    let asked = fs::read_to_string(hatari.path("hatari.symbols")).unwrap();
    assert_eq!(
        asked,
        "new\nfree\nprofile on\nprofile off\nsymbols\nprofile addresses\n"
    );
}

#[test]
fn a_cancelled_capture_of_code_leaves_the_symbols() {
    let once = "hit() { [ -z \"$ran\" ] || return 1; ran=1; \
                echo '1. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, once, "exit 0");
    let mut server = frozen(&hatari);
    load(&mut server, &hatari, "10 T play").unwrap();
    let call = json!({"name": "capture_code", "arguments": ask_code(&hatari, "0x70000", 2)});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    server.call("registers", json!({})).unwrap();
    let asked = fs::read_to_string(hatari.path("hatari.symbols")).unwrap();
    assert_eq!(asked, "new\nfree\nsymbols\n");
}

#[test]
fn a_run_goes_at_full_speed_and_a_resumed_machine_at_its_own() {
    // The third run does not end.
    let twice = "hit() { ran=$((${ran:-0} + 1)); [ $ran -lt 3 ] || return 1; \
                 echo '2. CPU breakpoint condition(s) matched 1 times.'; }";
    let hatari = False::with(SOUND, twice, "exit 0");
    let mut server = frozen(&hatari);
    let speed = || fs::read_to_string(hatari.path("hatari.speed")).unwrap_or_default();
    assert_eq!(speed(), "");
    let run = json!({"condition": "pc = 0", "frames": 5});
    server.call("run_until", run.clone()).unwrap();
    server.call("run_until", run.clone()).unwrap();
    // Told each time: it can be changed by hand, from the window.
    let told = "--fast-forward yes\n".repeat(2);
    assert_eq!(speed(), told);
    server.call("resume", json!({})).unwrap();
    let told = told + "--fast-forward no\n";
    assert_eq!(speed(), told);

    // One that is cancelled leaves nothing of it to the machine that is resumed.
    server.call("freeze", json!({})).unwrap();
    let call = json!({"name": "run_until", "arguments": run});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    server.call("resume", json!({})).unwrap();
    assert_eq!(speed(), told + "--fast-forward yes\n--fast-forward no\n");
}

#[test]
fn a_machine_keeps_the_speed_it_was_told() {
    let hatari = False::with(SOUND, "", "exit 0");
    let mut server = hatari.server();
    let on = json!({"on": true});
    server.call("fast_forward", on.clone()).unwrap_err();
    server.call("start", hatari.request()).unwrap();
    let speed = || {
        let told = fs::read_to_string(hatari.path("hatari.speed")).unwrap_or_default();
        let _ = fs::remove_file(hatari.path("hatari.speed"));
        told.replace("--fast-forward ", "")
    };
    assert_eq!(
        server.call("fast_forward", on.clone()).unwrap(),
        json!({"fast_forward": true, "state": "running"})
    );
    assert_eq!(speed(), "yes\n");

    // What freezes it for an instant, or for a run, leaves it that speed.
    let floppy = json!({"file": hatari.path("disk.st")});
    server.call("insert_floppy", floppy).unwrap();
    // The first is of the other Hatari that tries the floppy.
    assert_eq!(speed(), "yes\nyes\n");
    server.call("freeze", json!({})).unwrap();
    server.call("resume", json!({})).unwrap();
    assert_eq!(speed(), "yes\n");

    // Frozen, it has it once it runs, from a script too.
    server.call("freeze", json!({})).unwrap();
    assert_eq!(
        server.call("fast_forward", json!({"on": false})).unwrap(),
        json!({"fast_forward": false, "state": "frozen"})
    );
    server.call("resume", json!({})).unwrap();
    assert_eq!(speed(), "no\n");
    let script = json!({"script": "fast_forward(true) freeze() fast_forward(false) resume()"});
    server.call("script", script).unwrap();
    assert_eq!(speed(), "yes\nno\n");
}

#[test]
fn a_key_is_held_at_the_machines_own_speed() {
    let heard = "event() { echo \"$1\" >> \"$0.speed\"; }";
    let hatari = False::with(SOUND, heard, "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    server.call("fast_forward", json!({"on": true})).unwrap();
    let key = json!({"scancode": "0x39"});
    server.call("press_key", key).unwrap();
    let told = fs::read_to_string(hatari.path("hatari.speed")).unwrap();
    assert_eq!(
        told.replace("--fast-forward ", ""),
        "yes\nno\nkeydown\nkeyup\nyes\n"
    );
}

#[test]
fn the_speed_is_what_was_told_last_after_a_debugger_opened_by_hand() {
    // Once the file is there, the debugger opens behind the server's back, after an answer by
    // the fifo.
    let by_hand = "value() { printf '= %%1 (bin), #%d (dec), $%x (hex)\\n' \"$1\" \"$1\"; \
                   [ \"$value\" != \"$1\" ] || [ ! -e \"$0.open\" ] || { rm \"$0.open\"; debugger; }; }";
    let hatari = False::with(SOUND, by_hand, "exit 0");
    let mut server = frozen(&hatari);
    fs::write(hatari.path("hatari.open"), "").unwrap();
    server.call("resume", json!({})).unwrap();
    let on = |on: bool| json!({"on": on});
    let refused = server.call("fast_forward", on(true)).unwrap_err();
    assert!(refused.starts_with("the debugger was opened by hand"));
    server.call("fast_forward", on(false)).unwrap();
    server.call("resume", json!({})).unwrap();
    let told = fs::read_to_string(hatari.path("hatari.speed")).unwrap();
    assert!(told.ends_with("yes\n--fast-forward no\n"), "{told}");
}

#[test]
fn a_cancelled_script_leaves_the_speed_there_was() {
    let hatari = False::with(SOUND, "hit() { false; }", "exit 0");
    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let text = "fast_forward(true) freeze() run_until('pc = 0', 9)";
    let call = json!({"name": "script", "arguments": {"script": text}});
    server.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": call}));
    std::thread::sleep(Duration::from_millis(600));
    server.send(json!({
        "jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}
    }));
    server.call("resume", json!({})).unwrap();
    let told = fs::read_to_string(hatari.path("hatari.speed")).unwrap();
    assert!(told.ends_with("yes\n--fast-forward no\n"), "{told}");
}

#[test]
fn a_script_gives_a_speed_as_true_or_false_only() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    for (given, kind) in [
        ("0", "integer"),
        ("'off'", "string"),
        ("", "nil"),
        ("of", "nil"),
    ] {
        let script = json!({"script": format!("fast_forward({given})")});
        let refused = server.call("script", script).unwrap_err();
        let why = format!("fast_forward takes true or false, and this is of type {kind}");
        assert!(refused.contains(&why), "{refused}");
    }
}

#[test]
fn a_program_that_is_not_on_the_floppy_is_refused() {
    let hatari = False::sound();
    let mut server = hatari.server();
    let disk = common::floppy::made();
    let mut round = disk.clone();
    // The folder comes back to itself: cluster 5 says that 3 follows.
    round[512 + 7..512 + 9].copy_from_slice(&[0x3f, 0]);
    // Or it goes on in a cluster that is free.
    let mut lost = disk.clone();
    lost[512 + 4..512 + 6].copy_from_slice(&[0x0f, 0]);
    // The machine takes it that there are two tables, whatever is said of them.
    let mut said = disk.clone();
    said[16] = 1;
    // Folders and tracks of far more bytes than there are.
    let mut vast = disk.clone();
    vast[13] = 255;
    vast[512 + 4..512 + 6].copy_from_slice(&[0x3f, 0]);
    let mut burst = common::floppy::packed(&disk)[..10].to_vec();
    burst.extend([0xff, 0xfc]);
    burst.extend([0xe5, 0, 0xff, 0xff].repeat(0x3fff));
    // A program of more bytes than its clusters have.
    let mut short = disk.clone();
    short[7 * 512 + 4 * 32 + 29] = 8;
    let stx = common::floppy::tracks(&disk);
    // The third track is the first that says where its sectors are, and the third of them has
    // the end of the folder.
    let place = 16 + 2 * (16 + 9 * 512) + 16;
    let sector = |n: usize| place + n * 16;
    let changed = |at: usize, byte: u8| {
        let mut held = stx.clone();
        held[at] = byte;
        held
    };
    // Two sectors of one number, that do not hold the same.
    let twice = changed(sector(8) + 10, 3);
    // The same, where the machine asks for neither.
    let other = changed(sector(8) + 10, 8);
    let images = [
        ("disk.stx", stx.clone()),
        ("other.stx", other),
        ("twice.stx", twice),
        // The first has the program itself, and the second is of its cluster, after its end.
        ("holed.stx", changed(sector(0) + 14, 0x08)),
        ("beside.stx", changed(sector(1) + 14, 0x08)),
        ("short.st", short),
        ("wrong.stx", changed(sector(2) + 14, 0x08)),
        ("absent.stx", changed(sector(2) + 14, 0x10)),
        ("fuzzy.stx", changed(sector(2) + 14, 0x80)),
        ("elsewhere.stx", changed(sector(2) + 8, 7)),
        ("long.stx", changed(sector(2) + 11, 3)),
        ("outside.stx", changed(sector(2) + 2, 0xff)),
        ("version.stx", changed(4, 4)),
        ("endless.stx", changed(16, 0)),
        ("cut.stx", stx[..stx.len() - 1].to_vec()),
        ("lost.st", lost),
        ("said.st", said),
        ("vast.st", vast),
        ("burst.msa", burst),
        ("disk.st", disk.clone()),
        ("disk.msa", common::floppy::packed(&disk)),
        ("round.st", round),
        ("blank.st", vec![0; 737_280]),
        ("cut.msa", common::floppy::packed(&disk)[..600].to_vec()),
        ("none.st", Vec::new()),
    ];
    for (name, bytes) in &images {
        fs::write(hatari.path(name), bytes).unwrap();
    }
    let pid = server.child.id();
    let mut start = |floppy: Option<&str>, program: &str| {
        let mut request = hatari.request();
        request["program"] = json!(program);
        if let Some(floppy) = floppy {
            request["floppy"] = json!(hatari.path(floppy));
        }
        let started = server.call("start", request);
        if started.is_ok() {
            server.call("stop", json!({})).unwrap();
        }
        let told = fs::read_to_string(hatari.path("hatari.auto")).unwrap_or_default();
        let _ = fs::remove_file(hatari.path("hatari.auto"));
        started.map(|_| told)
    };
    for floppy in ["disk.st", "disk.msa", "disk.stx"] {
        for (asked, told) in [
            (r"A:\PROG.PRG", "A:\\PROG.PRG\n"),
            (r"a:\games\play.tos", "A:\\GAMES\\PLAY.TOS\n"),
        ] {
            assert_eq!(start(Some(floppy), asked).unwrap(), told);
        }
        for (asked, why) in [
            (r"A:\NONE.PRG", "not on the floppy"),
            (r"A:\PLAY.TOS", "not on the floppy"),
            (r"A:\GAMES\PROG.PRG", "not on the floppy"),
            (r"A:\PROG.PRG\PLAY.TOS", "not on the floppy"),
            (r"A:\EMPTY.PRG", "not on the floppy"),
            (r"A:\GAMES", "not a .PRG, .APP, .TOS or .TTP"),
            (r"A:\GAMES\FILE1.DAT", "not a .PRG, .APP, .TOS or .TTP"),
            ("PROG.PRG", "not a path of a drive"),
            (r"A:\\PROG.PRG", "not a path of a drive"),
            (r"A:\LONGNAMES.PRG", "not a path of a drive"),
            (r"A:\PRÖG.PRG", "not a path of a drive"),
            ("", "not a path of a drive"),
            (
                r"A:\PR@G.PRG",
                "the desktop starts no name that holds @, { or }",
            ),
            (
                r"A:\{X\PROG.PRG",
                "the desktop starts no name that holds @, { or }",
            ),
            (
                &format!("A:\\{}A.PRG", "FOLDER12\\".repeat(13)),
                "longer than the 123 characters that the desktop takes",
            ),
        ] {
            let refused = start(Some(floppy), asked).unwrap_err();
            let told = format!("program: {asked}: {why}");
            assert!(refused.starts_with(&told), "{refused}");
        }
    }
    start(Some("said.st"), r"A:\GAMES\PLAY.TOS").unwrap();
    start(Some("other.stx"), r"A:\GAMES\PLAY.TOS").unwrap();
    start(Some("beside.stx"), r"A:\GAMES\PLAY.TOS").unwrap();
    start(Some("holed.stx"), r"A:\PROG.PRG").unwrap();
    for (floppy, program) in [
        ("holed.stx", r"A:\GAMES\PLAY.TOS"),
        ("short.st", r"A:\PROG.PRG"),
    ] {
        let refused = start(Some(floppy), program).unwrap_err();
        assert!(refused.contains("cannot be read"), "{floppy}: {refused}");
    }
    // A folder that is not read whole does not say what is not in it.
    for floppy in [
        "round.st",
        "lost.st",
        "vast.st",
        "burst.msa",
        "blank.st",
        "cut.msa",
        "none.st",
        "twice.stx",
        "wrong.stx",
        "absent.stx",
        "fuzzy.stx",
        "elsewhere.stx",
        "long.stx",
        "outside.stx",
        "version.stx",
        "endless.stx",
        "cut.stx",
    ] {
        let refused = start(Some(floppy), r"A:\GAMES\NONE.TOS").unwrap_err();
        assert!(refused.contains("cannot be read"), "{floppy}: {refused}");
    }
    let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let most = status
        .lines()
        .find(|line| line.starts_with("VmHWM"))
        .unwrap();
    let most: u64 = most.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!(most < 100_000, "it took {most} KiB");
    let refused = start(None, r"A:\PROG.PRG").unwrap_err();
    assert_eq!(refused, "program: there is no floppy to start it from");
    let refused = start(Some("disk.st"), r"C:\PROG.PRG").unwrap_err();
    assert_eq!(refused, "program: there is no hard drive to start it from");

    // The version of the ROM is in its header.
    fs::write(hatari.path("tos.img"), [0x60, 0x2e, 1, 2, 0, 0]).unwrap();
    let refused = start(Some("disk.st"), r"A:\PROG.PRG").unwrap_err();
    let why = "program: Hatari starts one by itself from TOS 1.04 on, and this ROM is 1.02";
    assert_eq!(refused, why);
    assert_eq!(hatari.sessions(), 0);
}

#[test]
fn the_machine_runs_for_so_many_frames_with_no_condition() {
    let limit = "hit() { echo '2. CPU breakpoint condition(s) matched 1 times.'; }
        breakpoint() { echo \"$1\" >> \"$0.breaks\"; armed=1; echo 'CPU condition breakpoint 1 with 1 condition(s) added:'; }";
    let hatari = False::with(SOUND, limit, "exit 0");
    let mut server = frozen(&hatari);
    assert_eq!(
        server.call("run_until", json!({"frames": 80})).unwrap(),
        json!({"state": "frozen", "met": false})
    );
    // The bound is that of 80 frames, and the condition one that is never met.
    let breaks = || fs::read_to_string(hatari.path("hatari.breaks")).unwrap();
    let told = "all\npc = 1 :once\nVBL > 179 :once\nVBL < 100 :once\nall\n";
    assert_eq!(breaks(), told);
    let script = json!({"script": "return run_until(80)"});
    let done = server.call("script", script).unwrap();
    assert_eq!(done, json!({"returned": false}));
    assert_eq!(breaks(), told.repeat(2));

    // A condition that a script lost is not one left out.
    for lost in [
        "run_until(nil, 80)",
        "run_until(codnition, 80)",
        "run_until()",
    ] {
        let refused = server.call("script", json!({"script": lost})).unwrap_err();
        assert!(refused.contains("run_until takes"), "{refused}");
    }
    let null = json!({"condition": null, "frames": 80});
    let refused = server.call("run_until", null).unwrap_err();
    assert!(refused.contains("invalid type: null"), "{refused}");
    server.call("run_until", json!({"frames": 0})).unwrap_err();
    assert_eq!(breaks(), told.repeat(2));
}

/// The command `run`, with a file for its script. What goes before the file is given.
fn command(hatari: &False, text: &str, settings: &[&str]) -> Command {
    let file = hatari.path("scenario.lua");
    fs::write(&file, text).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_hatarigato"));
    command
        .env("HATARI", hatari.path("hatari"))
        .env("TMPDIR", hatari.path(""))
        .arg("run")
        .args(["--tos", &hatari.path("tos.img"), "--window", "false"])
        .args(settings)
        .arg(file)
        .stdin(Stdio::null());
    command
}

#[test]
fn a_script_runs_from_its_file_by_the_command_as_by_the_tool() {
    let hatari = False::sound();
    let text = "freeze()\nwrite_memory(0x70000, 'ab')\n\
                return {held = read_memory(0x70000, 2), pc = registers().pc, half = 0.5}";
    let done = command(&hatari, text, &[]).output().unwrap();
    let told = String::from_utf8(done.stderr).unwrap();
    assert_eq!((done.status.code(), &*told), (Some(0), ""));
    let written = String::from_utf8(done.stdout).unwrap();
    assert_eq!(written, "{\"half\":0.5,\"held\":\"ab\",\"pc\":16540348}\n");
    assert_eq!(hatari.sessions(), 0);

    let mut server = hatari.server();
    server.call("start", hatari.request()).unwrap();
    let file = json!({"file": hatari.path("scenario.lua")});
    let by_file = server.call("script", file).unwrap();
    server.call("resume", json!({})).unwrap();
    let by_text = server.call("script", json!({"script": text})).unwrap();
    assert_eq!(by_file, by_text);
    let written: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(by_file["returned"], written);
}

#[test]
fn the_command_starts_the_machine_it_is_asked_for() {
    let asked = "echo \"$@\" > \"$0.asked\"";
    let hatari = False::with(SOUND, asked, "exit 0");
    let disk = hatari.path("disk.st");
    let drive = hatari.path("a drive");
    fs::create_dir(&drive).unwrap();
    let settings = [
        "--hard-drive",
        &drive,
        "--machine",
        "megaste",
        "--memory-kib",
        "2048",
        "--floppy",
        &disk,
    ];
    let done = command(&hatari, "", &settings).output().unwrap();
    assert!(done.status.success(), "{done:?}");
    assert_eq!(done.stdout, b"null\n");
    let asked = fs::read_to_string(hatari.path("hatari.asked")).unwrap();
    for sign in [
        "--machine megaste ",
        "--memsize 2048 ",
        "/disk.st",
        "--harddrive ",
    ] {
        assert!(asked.contains(sign), "{sign}: {asked}");
    }
    let done = command(&hatari, "", &[]).output().unwrap();
    assert!(done.status.success(), "{done:?}");
    let asked = fs::read_to_string(hatari.path("hatari.asked")).unwrap();
    for sign in ["--machine st ", "--memsize 1024 "] {
        assert!(asked.contains(sign), "{sign}: {asked}");
    }
    assert!(!asked.contains("--disk-a"), "{asked}");
    assert!(!asked.contains("--harddrive"), "{asked}");
}

#[test]
fn a_script_that_does_not_end_well_fails_the_command_with_the_reason() {
    let hatari = False::sound();
    for (text, why) in [
        ("freeze()\nerror('no luck')", "script:2: no luck\n"),
        ("\nregisters()", "script:2: the machine is running\n"),
        ("return +", "script:1: unexpected symbol near '+'\n"),
        (
            "\nwhile true do end",
            "script:2: the script takes too long\n",
        ),
    ] {
        let done = command(&hatari, text, &[]).output().unwrap();
        assert_eq!(done.status.code(), Some(1), "{text}");
        assert_eq!(String::from_utf8(done.stderr).unwrap(), why, "{text}");
        assert!(done.stdout.is_empty(), "{text}");
        assert_eq!(hatari.sessions(), 0);
    }
    let falls = False::with(SOUND, "registers() { kill -SEGV $$; }", "exit 0");
    let done = command(&falls, "freeze() registers()", &[]).output();
    let done = done.unwrap();
    assert_eq!(done.status.code(), Some(1));
    let told = String::from_utf8(done.stderr).unwrap();
    let why = "script:1: Hatari ended on its own: signal 11";
    assert!(told.starts_with(why), "{told}");
    // What it returned is written, or the command fails.
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let done = command(&hatari, "return 1", &[]).stdout(full).output();
    let done = done.unwrap();
    assert_eq!(done.status.code(), Some(1));
    let told = String::from_utf8(done.stderr).unwrap();
    assert!(told.starts_with("the answer was not written: "), "{told}");
}

#[test]
fn the_command_refuses_what_it_cannot_run_before_hatari_starts() {
    let hatari = False::with(SOUND, "touch \"$0.started\"", "exit 0");
    let latin = hatari.path("latin.lua");
    fs::write(&latin, b"return '\xe9'").unwrap();
    let absent = hatari.path("absent.lua");
    let folder = hatari.path("");
    let (tos, lua) = (hatari.path("tos.img"), hatari.path("scenario.lua"));
    fs::write(&lua, "return 1").unwrap();
    let cases: &[(&[&str], &str)] = &[
        (&[], "no script is named\nusage: "),
        (&["--tos", &tos], "no script is named\nusage: "),
        (&["--tos"], "--tos has no value\nusage: "),
        (&[&lua], "missing field `tos`\nusage: "),
        (&["--tos", &tos, "--rom", "x", &lua], "unknown field `rom`"),
        (
            &["--tos", &tos, "--tos", &tos, &lua],
            "--tos is given twice\nusage: ",
        ),
        (
            &["--window", "no", &lua],
            "--window: no is no value for it\nusage: ",
        ),
        (
            &["--memory-kib", "1M", &lua],
            "--memory-kib: 1M is no value for it\nusage: ",
        ),
        (
            &["--tos", &tos, "--machine", "amiga", &lua],
            "unknown variant `amiga`",
        ),
        (
            &["--tos", &tos, "--memory-kib", "14", &lua],
            "memory_kib: 14 KiB is no size",
        ),
        (
            &["--tos", &tos, &absent],
            &format!("{absent}: No such file"),
        ),
        (&["--tos", &tos, &folder], &format!("{folder}: not a file")),
        (
            &["--tos", &tos, &latin],
            &format!("{latin}: stream did not contain valid UTF-8"),
        ),
    ];
    for (given, why) in cases {
        let done = Command::new(env!("CARGO_BIN_EXE_hatarigato"))
            .env("HATARI", hatari.path("hatari"))
            .arg("run")
            .args(*given)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(done.status.code(), Some(1), "{given:?}");
        let told = String::from_utf8(done.stderr).unwrap();
        assert!(told.starts_with(why), "{given:?}: {told}");
        assert!(done.stdout.is_empty(), "{given:?}");
    }
    assert!(!Path::new(&hatari.path("hatari.started")).exists());
}

/// Hatari and the script of a command, once both are there.
fn both(command: &Child) -> Vec<u32> {
    let started = Instant::now();
    loop {
        let held = children(command.id());
        if held.len() == 2 {
            return held;
        }
        assert!(started.elapsed() < common::LIMIT, "no script runs");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn send(command: &Child, signal: i32) {
    // SAFETY: the child is not reaped yet, so its pid is still its own.
    unsafe { libc::kill(command.id() as i32, signal) };
}

#[test]
fn an_interrupted_command_leaves_nothing() {
    let hatari = False::with(SOUND, "hit() { false; }", "exit 0");
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGPIPE] {
        for text in ["while true do end", "freeze() run_until('pc = 0', 9)"] {
            let mut child = command(&hatari, text, &[])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let held = both(&child);
            let why = match signal {
                // Whoever reads the answer is gone.
                libc::SIGPIPE => {
                    drop(child.stdout.take());
                    "no longer reads"
                }
                _ => {
                    send(&child, signal);
                    "ended by SIG"
                }
            };
            let done = child.wait_with_output().unwrap();
            assert_eq!(done.status.code(), Some(1), "{text}");
            let told = String::from_utf8(done.stderr).unwrap();
            assert!(told.contains(why), "{told}");
            assert!(held.into_iter().all(gone), "{text}");
            assert_eq!(hatari.sessions(), 0);
        }
    }
}

#[test]
fn a_script_is_given_as_a_text_or_as_a_file_and_not_both() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let (lua, latin) = (hatari.path("a.lua"), hatari.path("latin.lua"));
    fs::write(&lua, "return 1").unwrap();
    fs::write(&latin, b"return '\xe9'").unwrap();
    let absent = hatari.path("absent.lua");
    for (given, why) in [
        (
            json!({"script": "return 1", "file": lua}),
            "script and file are both given",
        ),
        (json!({}), "neither script nor file is given"),
        (json!({"file": absent}), &*format!("{absent}: No such file")),
        (
            json!({"file": latin}),
            &*format!("{latin}: stream did not contain valid UTF-8"),
        ),
    ] {
        let refused = server.call("script", given).unwrap_err();
        assert!(refused.starts_with(why), "{refused}");
    }
    let done = server.call("script", json!({"file": lua})).unwrap();
    assert_eq!(done, json!({"returned": 1}));
    // It is read again at each call.
    fs::write(&lua, "\nerror('changed')").unwrap();
    let refused = server.call("script", json!({"file": lua})).unwrap_err();
    assert_eq!(refused, "script:2: changed\nThe machine is frozen.");
}

#[test]
fn a_command_told_to_outlive_its_terminal_does() {
    let hatari = False::sound();
    let ever = command(&hatari, "while true do end", &[]);
    let mut nohup = Command::new("nohup");
    nohup.arg(ever.get_program()).args(ever.get_args());
    for (name, value) in ever.get_envs() {
        nohup.env(name, value.unwrap());
    }
    let nohup = nohup.stdin(Stdio::null()).stdout(Stdio::piped());
    let child = nohup.stderr(Stdio::piped()).spawn().unwrap();
    both(&child);
    send(&child, libc::SIGHUP);
    std::thread::sleep(Duration::from_millis(300));
    send(&child, libc::SIGTERM);
    let told = String::from_utf8(child.wait_with_output().unwrap().stderr).unwrap();
    assert!(told.contains("ended by SIGTERM"), "{told}");
}

#[test]
fn a_command_whose_answer_is_not_read_can_be_interrupted() {
    let hatari = False::sound();
    let text = "for i = 1, 1000000 do end return ('x'):rep(500000)";
    let mut command = command(&hatari, text, &[]);
    let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
    both(&child);
    let started = Instant::now();
    while !children(child.id()).is_empty() {
        assert!(started.elapsed() < common::LIMIT, "Hatari does not end");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(300));
    send(&child, libc::SIGINT);
    let sent = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if sent.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            panic!("still running");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn a_hatari_that_falls_after_the_last_call_of_a_command_is_told() {
    let hatari = False::sound();
    let mut command = command(&hatari, "for i = 1, 6000000 do end return 1", &[]);
    let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = command.spawn().unwrap();
    let falls = both(&child).into_iter().find(|pid| {
        let words = fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap();
        words.contains("--tos")
    });
    // SAFETY: it falls while the script computes, so its pid is still its own.
    unsafe { libc::kill(falls.unwrap() as i32, libc::SIGSEGV) };
    let done = child.wait_with_output().unwrap();
    let told = String::from_utf8(done.stderr).unwrap();
    assert!(
        told.starts_with("Hatari ended on its own: signal 11"),
        "{told}"
    );
    // What the script returned is right all the same.
    assert_eq!((done.status.code(), &*done.stdout), (Some(1), &b"1\n"[..]));
    // So is one that falls as it is told to quit.
    let hatari = False::new(SOUND, "kill -SEGV $$");
    let done = self::command(&hatari, "return 1", &[]).output().unwrap();
    assert_eq!((done.status.code(), &*done.stdout), (Some(1), &b"1\n"[..]));
}

#[test]
fn a_script_is_given_values() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let text = "local kinds = {} for i, one in ipairs({...}) do kinds[i] = math.type(one) or type(one) end \
                return {kinds = kinds, all = {...}, count = select('#', ...)}";
    let given = json!([
        3,
        -2,
        2.5,
        3.0,
        "3",
        "",
        "\u{e9} \0 --tos",
        9223372036854775807i64
    ]);
    let kinds = json!([
        "integer", "integer", "float", "float", "string", "string", "string", "integer"
    ]);
    let done = server.call("script", json!({"script": text, "values": given}));
    let returned = json!({"kinds": kinds, "all": given, "count": 8});
    assert_eq!(done.unwrap(), json!({"returned": returned}));
    // An expression is a script, with values or not.
    let done = server.call("script", json!({"script": "... + 1", "values": [1]}));
    assert_eq!(done.unwrap()["returned"], 2);
    for none in [
        json!({"script": "select('#', ...)"}),
        json!({"script": "return select('#', ...)", "values": []}),
    ] {
        assert_eq!(server.call("script", none).unwrap()["returned"], 0);
    }
    for other in [json!(true), json!(null), json!([1]), json!({"a": 1})] {
        let call = json!({"script": "write_memory(0x70000, 'a')", "values": ["x", other]});
        let refused = server.call("script", call).unwrap_err();
        let why = "values: number 2 is no number and no text\nThe machine is frozen.";
        assert_eq!(refused, why);
    }
    let read = json!({"address": "0x70000", "length": 1});
    assert_eq!(server.call("read_memory", read).unwrap()["bytes"], "00");
    // Lua would hold another number.
    for long in [
        "9223372036854775808",
        "-9223372036854775809",
        "18446744073709551616",
    ] {
        let long: Value = serde_json::from_str(long).unwrap();
        let call = json!({"script": "return ...", "values": [long]});
        let refused = server.call("script", call).unwrap_err();
        let why = "values: number 1 is too large to arrive as it is\nThe machine is frozen.";
        assert_eq!(refused, why);
    }
    // More than a call of Lua takes.
    let many = vec![1; 2_000_000];
    let refused = server.call("script", json!({"script": "return 1", "values": many}));
    let refused = refused.unwrap_err();
    assert!(
        refused.contains("stack") || refused.contains("memory"),
        "{refused}"
    );
    assert!(refused.ends_with("The machine is frozen."), "{refused}");
}

#[test]
fn the_command_gives_what_follows_its_script_as_texts() {
    let hatari = False::sound();
    let given = ["400", "0x4ba", "--window", "", "run"];
    let raw = command(&hatari, "return {...}", &[]).args(given).output();
    let raw: Value = serde_json::from_slice(&raw.unwrap().stdout).unwrap();
    assert_eq!(raw, json!(given));

    let text = "local a, b = ... return {tonumber(a) + 1, tonumber(b)}";
    let done = command(&hatari, text, &[]).args(["400", "2.5"]).output();
    let by_command: Value = serde_json::from_slice(&done.unwrap().stdout).unwrap();
    assert_eq!(by_command, json!([401, 2.5]));
    let mut server = frozen(&hatari);
    let call = json!({"file": hatari.path("scenario.lua"), "values": [400, 2.5]});
    assert_eq!(server.call("script", call).unwrap()["returned"], by_command);

    let bad = OsStr::from_bytes(b"\xe9");
    let done = command(&hatari, text, &[]).arg(bad).output().unwrap();
    assert_eq!(done.status.code(), Some(1));
    assert!(
        String::from_utf8(done.stderr)
            .unwrap()
            .contains(": not UTF-8\nusage: ")
    );
}

#[test]
fn a_value_refused_once_hatari_fell_does_not_hide_it() {
    let hatari = False::sound();
    let mut server = frozen(&hatari);
    let pid = children(server.child.id())[0];
    // SAFETY: the server has not reaped it, so its pid is still its own.
    unsafe { libc::kill(pid as i32, libc::SIGSEGV) };
    assert!(gone(pid));
    let call = json!({"script": "return 1", "values": [true]});
    let refused = server.call("script", call).unwrap_err();
    assert!(
        refused.starts_with("Hatari ended on its own: signal 11"),
        "{refused}"
    );
    assert!(!refused.contains("The machine is"), "{refused}");
}

#[test]
fn a_hatari_that_falls_slowly_as_it_quits_is_told() {
    // It is told to end again meanwhile, and falls all the same.
    let hatari = False::new(SOUND, "trap '' TERM; sleep 6; kill -SEGV $$");
    let done = command(&hatari, "return 1", &[]).output().unwrap();
    assert_eq!((done.status.code(), &*done.stdout), (Some(1), &b"1\n"[..]));
    let told = String::from_utf8(done.stderr).unwrap();
    assert!(
        told.starts_with("Hatari ended on its own: signal 11"),
        "{told}"
    );
}

#[test]
fn a_hatari_that_fell_is_told_when_the_answer_is_not_written() {
    let hatari = False::new(SOUND, "kill -SEGV $$");
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let done = command(&hatari, "return 1", &[]).stdout(full).output();
    let done = done.unwrap();
    assert_eq!(done.status.code(), Some(1));
    let told = String::from_utf8(done.stderr).unwrap();
    assert!(
        told.starts_with("Hatari ended on its own: signal 11"),
        "{told}"
    );
    assert!(told.contains("the answer was not written: "), "{told}");
}

#[test]
fn a_hard_drive_that_cannot_be_copied_whole_is_refused() {
    let hatari = False::new("Hatari v2.6.1", "exit 0");
    let mut server = hatari.server();
    let path = |name: &str| std::path::PathBuf::from(hatari.path(name));
    let folder = path("drive");
    fs::create_dir_all(folder.join("GAMES")).unwrap();
    fs::write(folder.join("prog.prg"), "a program").unwrap();
    fs::write(folder.join("GAMES/PLAY.TOS"), "a program").unwrap();
    fs::write(folder.join("EMPTY.PRG"), "").unwrap();
    let mut start = |drive: &std::path::Path, program: Option<&str>| {
        let mut request = hatari.request();
        request["hard_drive"] = json!(drive);
        if let Some(program) = program {
            request["program"] = json!(program);
        }
        let started = server.call("start", request);
        if started.is_ok() {
            server.call("stop", json!({})).unwrap();
        }
        let told = fs::read_to_string(hatari.path("hatari.auto")).unwrap_or_default();
        let _ = fs::remove_file(hatari.path("hatari.auto"));
        started.map(|_| told)
    };
    assert_eq!(start(&folder, None).unwrap(), "");
    for (asked, told) in [
        (r"c:\PROG.PRG", "C:\\PROG.PRG\n"),
        (r"C:\GAMES\PLAY.TOS", "C:\\GAMES\\PLAY.TOS\n"),
    ] {
        assert_eq!(start(&folder, Some(asked)).unwrap(), told);
    }
    for asked in [r"C:\NONE.PRG", r"D:\PROG.PRG", r"C:\EMPTY.PRG"] {
        let refused = start(&folder, Some(asked)).unwrap_err();
        let told = format!("program: {asked}: not on the hard drive");
        assert_eq!(refused, told);
    }
    let refused = start(&folder, Some(r"A:\PROG.PRG")).unwrap_err();
    assert_eq!(refused, "program: there is no floppy to start it from");

    // Folders named by a letter, and nothing else: as many drives.
    let drives = path("drives");
    fs::create_dir_all(drives.join("C")).unwrap();
    fs::create_dir(drives.join("D")).unwrap();
    fs::write(drives.join("D/PROG.PRG"), "a program").unwrap();
    start(&drives, Some(r"D:\PROG.PRG")).unwrap();
    start(&drives, Some(r"C:\PROG.PRG")).unwrap_err();
    // Hatari passes over a hidden name, and counts a file named by a letter as a drive.
    for beside in [".DS_Store", "E"] {
        fs::write(drives.join(beside), "").unwrap();
        start(&drives, Some(r"D:\PROG.PRG")).unwrap();
        for asked in [r"C:\PROG.PRG", r"C:\D\PROG.PRG", r"E:\PROG.PRG"] {
            let refused = start(&drives, Some(asked)).unwrap_err();
            assert!(refused.contains("not on the hard drive"), "{refused}");
        }
        fs::remove_file(drives.join(beside)).unwrap();
    }

    let refused = start(&path("none"), None).unwrap_err();
    assert!(refused.contains("No such file"), "{refused}");
    let refused = start(&path("tos.img"), None).unwrap_err();
    assert!(refused.contains("not a folder"), "{refused}");
    std::os::unix::fs::symlink(&folder, folder.join("ROUND")).unwrap();
    let refused = start(&folder, None).unwrap_err();
    assert!(refused.contains("a link to a folder"), "{refused}");
    fs::remove_file(folder.join("ROUND")).unwrap();
    std::os::unix::fs::symlink("nowhere", folder.join("LOST")).unwrap();
    let refused = start(&folder, None).unwrap_err();
    assert!(refused.contains("LOST"), "{refused}");
    fs::remove_file(folder.join("LOST")).unwrap();
    fs::write(folder.join("PROG.PRG"), "another").unwrap();
    let refused = start(&folder, None).unwrap_err();
    assert!(refused.contains("have the same name"), "{refused}");
    fs::remove_file(folder.join("PROG.PRG")).unwrap();
    fs::write(hatari.path("tos.img"), [0x60, 0x2e, 1, 2, 0, 0]).unwrap();
    let refused = start(&folder, None).unwrap_err();
    let why = "hard_drive: a folder works as one from TOS 1.04 on, and this ROM is 1.02";
    assert_eq!(refused, why);
    fs::write(hatari.path("tos.img"), "a rom").unwrap();
    let vast = fs::File::create(folder.join("VAST")).unwrap();
    vast.set_len((512 << 20) + 1).unwrap();
    let refused = start(&folder, None).unwrap_err();
    assert!(refused.contains("more than 512 MiB"), "{refused}");
}
