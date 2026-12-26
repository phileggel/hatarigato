//! The built program, driven as an MCP client drives it: JSON lines over stdio.
#![allow(dead_code)]

pub mod floppy;

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long an answer or an exit may take before the test is red: long, for a busy computer.
pub const LIMIT: Duration = Duration::from_secs(120);

pub struct Server {
    pub child: Child,
    pub stdin: Option<ChildStdin>,
    lines: Option<Receiver<String>>,
    last: u32,
}

impl Server {
    pub fn start() -> Self {
        Self::start_with(&[])
    }

    pub fn start_with(env: &[(&str, &str)]) -> Self {
        Self::start_in(".", env)
    }

    pub fn start_in(folder: &str, env: &[(&str, &str)]) -> Self {
        Self::start_by(Self::command(folder, env))
    }

    /// The built program, started by a command of its own.
    pub fn start_by(command: Command) -> Self {
        let (sender, lines) = channel();
        let mut server = Self::read_by(command, |stdout| {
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

    pub fn start_read_by(
        folder: &str,
        env: &[(&str, &str)],
        reader: impl FnOnce(ChildStdout),
    ) -> Self {
        Self::read_by(Self::command(folder, env), reader)
    }

    fn command(folder: &str, env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hatarigato"));
        command.current_dir(folder).envs(env.iter().copied());
        command
    }

    fn read_by(mut command: Command, reader: impl FnOnce(ChildStdout)) -> Self {
        let mut child = command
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
            last: 100,
        }
    }

    pub fn send(&mut self, message: Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    pub fn request(&mut self, id: u32, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.answer(id)
    }

    /// The next answer, which is the one to this request.
    pub fn answer(&mut self, id: u32) -> Value {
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

    pub fn handshake(&mut self) -> Value {
        let client = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"},
        });
        let answer = self.request(1, "initialize", client);
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        answer
    }

    /// Call a tool: what it returned, or the reason it gave for refusing.
    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        self.last += 1;
        let params = json!({"name": tool, "arguments": arguments});
        let result = self.request(self.last, "tools/call", params);
        if result["isError"] == true {
            return Err(result["content"][0]["text"].as_str().unwrap().into());
        }
        assert!(result["structuredContent"].is_object(), "{result}");
        Ok(result["structuredContent"].clone())
    }

    pub fn close_stdin(&mut self) -> ExitStatus {
        drop(self.stdin.take());
        self.wait()
    }

    pub fn stderr(&mut self) -> String {
        let mut text = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut text).unwrap();
        text
    }

    /// Close the reading end of its stdout. The thread that reads it lets go once a line
    /// finds nobody to take it: the answer to one more request.
    pub fn stop_reading(&mut self) {
        self.lines = None;
        self.send(json!({"jsonrpc": "2.0", "id": 0, "method": "ping"}));
    }

    pub fn wait(&mut self) -> ExitStatus {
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
        // Let it clean up after itself, unless it hangs.
        drop(self.stdin.take());
        for _ in 0..500 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The processes started by this one, found by the parent each one names.
pub fn children(pid: u32) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.unwrap().file_name().to_str()?.parse().ok())
        .filter(|child| {
            let stat = std::fs::read_to_string(format!("/proc/{child}/stat")).unwrap_or_default();
            // The name, in brackets, may hold spaces: what follows is state, then parent.
            let after = stat.rsplit(')').next().unwrap();
            after.split_whitespace().nth(1) == Some(&pid.to_string())
        })
        .collect()
}

/// Wait until a process is gone, or say that it is not.
pub fn gone(pid: u32) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = stat.rsplit(')').next().unwrap().trim_start().chars().next();
        if matches!(state, None | Some('Z')) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}
