//! One Hatari process: started, asked, ended.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{env, path};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

/// The oldest Hatari this is known to drive.
const OLDEST: [u32; 3] = [2, 6, 1];

/// How long Hatari may take to answer. It answers a command in a few milliseconds and is
/// up in a fifth of a second. One stopped at an error of its own never answers.
const ANSWER: Duration = Duration::from_secs(10);

/// How long Hatari may take to end once asked, before it is made to.
const END: Duration = Duration::from_secs(5);

/// How much of Hatari's output is kept, and how much of it a refusal shows.
const KEPT: usize = 256 * 1024;
const SHOWN_LINES: usize = 20;

/// What Hatari writes when it goes on with another machine, or another memory size, than
/// the one asked.
const CHANGED: [&str; 2] = [" ==> Switching to ", "ST-RAM amount"];

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Machine {
    #[default]
    St,
    MegaSt,
    Ste,
    MegaSte,
    Tt,
    Falcon,
}

pub struct Settings {
    pub tos: PathBuf,
    pub floppy: Option<PathBuf>,
    pub machine: Machine,
    pub memory_kib: u32,
    pub window: bool,
}

/// How a Hatari that was told to end did so.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    /// It quit when asked.
    Quit,
    /// It ignored the request, and ended on SIGTERM.
    Terminated,
    /// It ignored both, and was killed.
    Killed,
}

/// What Hatari has written so far, on stdout and stderr alike, in the order it did.
#[derive(Default)]
struct Output {
    text: Mutex<String>,
    more: Notify,
}

pub struct Hatari {
    child: Child,
    /// Held open: a Hatari whose stdin is closed can no longer be asked anything once its
    /// debugger is up.
    _stdin: ChildStdin,
    output: Arc<Output>,
    /// Ends once Hatari can write nothing more.
    collected: JoinHandle<()>,
    fifo: PathBuf,
    folder: TempDir,
    pub version: String,
    marker: u32,
}

impl Hatari {
    pub async fn start(settings: &Settings) -> Result<Self, String> {
        let exe = env::var_os("HATARI").unwrap_or_else(|| "hatari".into());
        let version = version(&exe).await?;
        let tos = readable(&settings.tos)?;
        if settings.window && !has_display() {
            return Err("no display to show Hatari's window on: \
                        neither $DISPLAY nor $WAYLAND_DISPLAY is set"
                .into());
        }

        let folder = tempfile::Builder::new()
            .prefix("hatarigato-")
            .tempdir()
            .map_err(|why| format!("no folder for the session: {why}"))?;
        let fifo = folder.path().join("fifo");
        let (reader, writer) = io::pipe().map_err(|why| format!("no pipe: {why}"))?;
        let stderr = writer
            .try_clone()
            .map_err(|why| format!("no pipe: {why}"))?;

        let mut command = Command::new(&exe);
        command
            .arg("--tos")
            .arg(&tos)
            .args(["--machine", settings.machine.name()])
            .args(["--memsize", &settings.memory_kib.to_string()])
            .args(["--fast-boot", "on", "--sound", "off"])
            .args(["--confirm-quit", "off", "--statusbar", "off"])
            .arg("--cmd-fifo")
            .arg(&fifo)
            // The user's own Hatari settings would change the machine unseen. X finds its
            // key through HOME too, unless told where it is.
            .env("HOME", folder.path())
            .env("XAUTHORITY", xauthority())
            // Named, because SDL left to itself runs with no window and says nothing when
            // the display cannot be opened.
            .env(
                "SDL_VIDEODRIVER",
                if settings.window {
                    "x11,wayland"
                } else {
                    "dummy"
                },
            )
            .stdin(Stdio::piped())
            .stdout(writer)
            .stderr(stderr)
            .kill_on_drop(true);
        if let Some(floppy) = &settings.floppy {
            command.arg("--disk-a").arg(copied(floppy, folder.path())?);
        }
        die_with_this_process(&mut command);

        let mut child = command
            .spawn()
            .map_err(|why| format!("{} does not start: {why}", exe.display()))?;
        // It holds the write end of the pipe, which would then never close.
        drop(command);
        let output = Arc::new(Output::default());
        let reader = pipe::Receiver::from_owned_fd(OwnedFd::from(reader))
            .map_err(|why| format!("no pipe: {why}"))?;
        let collected = tokio::spawn(collect(reader, output.clone()));
        let mut hatari = Hatari {
            _stdin: child.stdin.take().expect("stdin is piped"),
            child,
            output,
            collected,
            fifo,
            folder,
            version,
            marker: 0,
        };
        if let Err(why) = hatari.ready(settings.floppy.is_some()).await {
            let _ = hatari.end().await;
            hatari.last_words().await;
            return Err(format!("{why}{}", hatari.log()));
        }
        Ok(hatari)
    }

    /// Wait until the machine runs: Hatari answers a command only from inside its loop.
    async fn ready(&mut self, floppy: bool) -> Result<(), String> {
        self.marker += 1;
        let marker = 1_000_000 + self.marker;
        let answer = format!("#{marker} (dec)");
        let answered = async {
            while !self.send(&format!("hatari-debug e {marker}"))? {
                if let Ok(Some(status)) = self.child.try_wait() {
                    return Err(format!("Hatari did not start: {}", told(status)));
                }
                sleep(Duration::from_millis(10)).await;
            }
            loop {
                let more = self.output.more.notified();
                if self.output.text.lock().unwrap().contains(&answer) {
                    return Ok(());
                }
                tokio::select! {
                    _ = more => {}
                    status = self.child.wait() => {
                        let status = status.map_err(|why| why.to_string())?;
                        return Err(format!("Hatari did not start: {}", told(status)));
                    }
                }
            }
        };
        timeout(ANSWER, answered)
            .await
            .unwrap_or_else(|_| Err("Hatari does not answer".into()))?;
        // A script that starts Hatari and waits for it would hide it: what ends the script
        // leaves Hatari running.
        if !self.child.id().is_some_and(|pid| holds(pid, &self.fifo)) {
            return Err("$HATARI starts Hatari as another process: \
                        name Hatari itself, or a script that ends in `exec`"
                .into());
        }
        let output = self.output.text.lock().unwrap();
        if CHANGED.iter().any(|sign| output.contains(sign)) {
            return Err("Hatari did not take the machine or its memory as asked".into());
        }
        // Hatari starts all the same with a floppy image it could not take.
        if floppy && !output.contains("Inserted disk '") {
            return Err("Hatari did not take the floppy image".into());
        }
        Ok(())
    }

    /// Write one line to the command fifo. False when nothing reads it, which is a Hatari
    /// not there yet, or gone.
    fn send(&self, line: &str) -> Result<bool, String> {
        let opened = File::options()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.fifo);
        let mut fifo = match opened {
            Ok(fifo) => fifo,
            Err(why) if why.kind() == ErrorKind::NotFound => return Ok(false),
            Err(why) if why.raw_os_error() == Some(libc::ENXIO) => return Ok(false),
            Err(why) => return Err(format!("the command fifo: {why}")),
        };
        // One write, and shorter than a pipe takes at once: it lands whole or fails.
        match fifo.write_all(format!("{line}\n").as_bytes()) {
            Ok(()) => Ok(true),
            Err(why) if why.kind() == ErrorKind::BrokenPipe => Ok(false),
            Err(why) => Err(format!("the command fifo: {why}")),
        }
    }

    /// If Hatari ended on its own, how it did, with the end of its log.
    pub async fn died(&mut self) -> Option<String> {
        let status = self.child.try_wait().ok()??;
        Some(self.fell(status).await)
    }

    /// Hatari is gone, and what it wrote last may still be in the pipe. The wait is
    /// bounded: a process it left behind would hold the pipe open.
    async fn last_words(&mut self) {
        // Awaited twice, a task that has ended panics.
        if !self.collected.is_finished() {
            let _ = timeout(Duration::from_secs(1), &mut self.collected).await;
        }
    }

    async fn fell(&mut self, status: ExitStatus) -> String {
        self.last_words().await;
        let status = told(status);
        format!("Hatari ended on its own: {status}{}", self.log())
    }

    /// End Hatari: asked first, then made to. An error is a Hatari that fell instead.
    pub async fn end(&mut self) -> Result<(Ended, String), String> {
        let asked = self.send("hatari-debug quit").unwrap_or(false);
        if asked && let Ok(Ok(status)) = timeout(END, self.child.wait()).await {
            if status.success() {
                return Ok((Ended::Quit, told(status)));
            }
            return Err(self.fell(status).await);
        }
        if let Some(pid) = self.child.id() {
            // SAFETY: the child is not reaped yet, so its pid is still its own.
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        }
        if let Ok(Ok(status)) = timeout(END, self.child.wait()).await {
            return Ok((Ended::Terminated, told(status)));
        }
        let _ = self.child.start_kill();
        let status = self.child.wait().await;
        Ok((Ended::Killed, status.map_or_else(|e| e.to_string(), told)))
    }

    /// The end of what Hatari wrote, ready to close a message. The session's folder has a
    /// new name each time: it is taken out.
    fn log(&self) -> String {
        let text = self.output.text.lock().unwrap();
        let text = text.replace(&*self.folder.path().to_string_lossy(), "<session>");
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if lines.is_empty() {
            return ". Its log is empty".into();
        }
        let from = lines.len().saturating_sub(SHOWN_LINES);
        format!(". The end of its log:\n{}", lines[from..].join("\n"))
    }
}

impl Machine {
    fn name(self) -> &'static str {
        match self {
            Machine::St => "st",
            Machine::MegaSt => "megast",
            Machine::Ste => "ste",
            Machine::MegaSte => "megaste",
            Machine::Tt => "tt",
            Machine::Falcon => "falcon",
        }
    }
}

async fn collect(mut reader: pipe::Receiver, output: Arc<Output>) {
    let mut bytes = [0; 4096];
    while let Ok(n @ 1..) = reader.read(&mut bytes).await {
        let mut text = output.text.lock().unwrap();
        text.push_str(&String::from_utf8_lossy(&bytes[..n]));
        if text.len() > 2 * KEPT {
            let cut = text.ceil_char_boundary(text.len() - KEPT);
            text.drain(..cut);
        }
        drop(text);
        output.more.notify_one();
    }
}

/// The version `exe` gives of itself, if it is recent enough.
async fn version(exe: &std::ffi::OsStr) -> Result<String, String> {
    let name = exe.display();
    let mut command = Command::new(exe);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    die_with_this_process(&mut command);
    let told = timeout(ANSWER, command.output())
        .await
        .map_err(|_| format!("{name} --version does not end"))?
        .map_err(|why| format!("{name} does not start: {why}"))?;
    let told = String::from_utf8_lossy(&told.stdout).into_owned();
    let version = told
        .split_whitespace()
        .skip_while(|word| *word != "Hatari")
        .nth(1)
        .and_then(|word| word.strip_prefix('v'));
    let numbers: Option<Vec<u32>> =
        version.and_then(|v| v.split('.').map(|n| n.parse().ok()).collect());
    match (version, numbers) {
        (Some(version), Some(numbers)) if numbers.as_slice() >= OLDEST.as_slice() => {
            Ok(version.into())
        }
        (Some(version), Some(_)) => Err(format!(
            "{name} is Hatari {version}: 2.6.1 or later is needed"
        )),
        _ => Err(format!(
            "the version of {name} cannot be read in: {}",
            told.trim()
        )),
    }
}

/// The absolute path of a file that is there and can be read.
fn readable(file: &Path) -> Result<PathBuf, String> {
    let refused = |why| format!("{}: {why}", file.display());
    // Asked before it is opened: opening a named pipe waits for its writer.
    if !fs::metadata(file).map_err(refused)?.is_file() {
        return Err(format!("{}: not a file", file.display()));
    }
    File::open(file).map_err(refused)?;
    path::absolute(file).map_err(refused)
}

/// A copy for the session: Hatari writes what the machine changes back to the image.
fn copied(floppy: &Path, folder: &Path) -> Result<PathBuf, String> {
    let from = readable(floppy)?;
    let to = folder.join("floppy").join(from.file_name().unwrap());
    fs::create_dir(to.parent().unwrap())
        .and_then(|()| fs::copy(&from, &to))
        .map_err(|why| format!("{}: not copied: {why}", floppy.display()))?;
    Ok(to)
}

/// Whether a process has this file open.
fn holds(pid: u32, file: &Path) -> bool {
    // The kernel names a file with no link left in its path.
    let (Ok(open), Ok(file)) = (
        fs::read_dir(format!("/proc/{pid}/fd")),
        fs::canonicalize(file),
    ) else {
        return false;
    };
    open.flatten()
        .any(|fd| fs::read_link(fd.path()).is_ok_and(|held| held == file))
}

fn has_display() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn xauthority() -> PathBuf {
    env::var_os("XAUTHORITY").map_or_else(
        || PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".Xauthority"),
        PathBuf::from,
    )
}

/// Hatari is killed when this process ends, however it ends.
fn die_with_this_process(command: &mut Command) {
    let parent = std::process::id();
    // SAFETY: prctl and getppid are async-signal-safe, and nothing is allocated.
    unsafe {
        command.pre_exec(move || {
            // The signal is sent when the *thread* that forked ends: this runs on the
            // main thread, the only one of the runtime.
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            // It ended before the line above.
            if libc::getppid() as u32 != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

fn told(status: ExitStatus) -> String {
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(signal)) => format!("signal {signal}"),
        (None, None) => status.to_string(),
    }
}
