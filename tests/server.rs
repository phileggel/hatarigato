//! The built program, driven as an MCP client drives it: JSON lines over stdio.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long an answer or an exit may take before the test is red.
const LIMIT: Duration = Duration::from_secs(10);

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Option<Receiver<String>>,
}

impl Server {
    fn start() -> Self {
        let (sender, lines) = channel();
        let mut server = Self::start_read_by(|stdout| {
            thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            });
        });
        server.lines = Some(lines);
        server
    }

    fn start_read_by(reader: impl FnOnce(ChildStdout)) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hatarigato"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        reader(child.stdout.take().unwrap());
        let stdin = child.stdin.take();
        Server {
            child,
            stdin,
            lines: None,
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn request(&mut self, id: u32, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let line = self
            .lines
            .as_ref()
            .unwrap()
            .recv_timeout(LIMIT)
            .expect("no answer");
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], id, "{answer}");
        answer["result"].clone()
    }

    fn handshake(&mut self) -> Value {
        let client = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"},
        });
        let answer = self.request(1, "initialize", client);
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        answer
    }

    fn close_stdin(&mut self) -> ExitStatus {
        drop(self.stdin.take());
        self.wait()
    }

    fn stderr(&mut self) -> String {
        let mut text = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut text).unwrap();
        text
    }

    fn wait(&mut self) -> ExitStatus {
        let start = Instant::now();
        while start.elapsed() < LIMIT {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("still running after {LIMIT:?}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_client_completes_the_handshake_and_reads_an_empty_list_of_tools() {
    let mut server = Server::start();
    let hello = server.handshake();
    assert_eq!(hello["serverInfo"]["name"], "hatarigato");
    assert_eq!(hello["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(hello["capabilities"]["tools"].is_object(), "{hello}");
    assert_eq!(
        server.request(2, "tools/list", json!({}))["tools"],
        json!([])
    );
}

#[test]
fn the_program_ends_when_its_client_closes_stdin() {
    let mut server = Server::start();
    server.handshake();
    assert!(server.close_stdin().success());
}

#[test]
fn a_start_that_failed_is_told() {
    for sent in ["", "garbage\n", "{\"jsonrpc\": \"2.0\""] {
        let mut server = Server::start();
        write!(server.stdin.as_mut().unwrap(), "{sent}").unwrap();
        assert!(!server.close_stdin().success(), "{sent}");
        assert!(server.stderr().contains("connection closed"), "{sent}");
    }
}

#[test]
fn a_message_that_cannot_be_read_is_told_and_the_next_is_answered() {
    let mut server = Server::start();
    server.handshake();
    writeln!(server.stdin.as_mut().unwrap(), "{{\"id\": 8").unwrap();
    server.request(9, "ping", json!({}));
    server.close_stdin();
    assert!(server.stderr().contains("unparsable"));
}

#[test]
fn the_program_ends_when_nobody_reads_its_answers() {
    let mut server = Server::start_read_by(drop);
    assert!(!server.wait().success());
    assert!(server.stderr().contains("no longer reads"));
}
