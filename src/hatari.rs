//! One Hatari process: started, asked, ended.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::ops::Range;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{env, path};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::{Compression, Crc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

use crate::drive;
use crate::floppy;
use crate::mouse::Mouse;
use crate::screen;
use crate::state;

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

/// What Hatari writes when a breakpoint opens its debugger.
const MATCHED: &str = "CPU breakpoint condition(s) matched";

/// What it writes when it takes a breakpoint, and a quiet one that tells each change of a value.
const TAKEN: &str = "condition(s) added:";
const TRACKED: &str = "-> Track value changes";

/// What it writes, traced, for each value that a register of the sound chip takes.
const WRITTEN: &str = "ym write data reg=";

/// What it writes when the program resets that chip, whose registers then lose their values.
const RESET: &str = "ym reset";

/// What it writes when it takes a floppy image.
const INSERTED: &str = "Inserted disk '";

/// What it writes when it takes a folder as a hard drive.
const MOUNTED: &str = "GEMDOS HDD emulation, ";

const NOT_TAKEN: &str = "Hatari did not take the floppy image";

/// How many frames a drive has to answer: a disk turns five times a second, and the
/// controller gives up after five turns.
const TURNS: u16 = 150;

/// How many frames a key is held for: a program that looks at its keys once in a few must see
/// it down, and the ROM must not repeat it.
pub const HELD_FOR: u16 = 5;

/// How far the mouse goes in one frame, in pixels: a screen's width takes a fifth of a second.
const STEP: i32 = 32;
const FRAME: Duration = Duration::from_millis(20);

/// The trace of each byte the keyboard chip sends.
const MOUSE: &str = "ikbd_acia";

const UNTOLD: &str = "the machine was told nothing: its program may read the mouse in another way";

/// What the mark of a state has before the sum of the files of its hard drive.
const DRIVE: &str = ", hard drive ";

/// What the mark of a state has before the buttons that are down in it.
const BUTTONS: &str = ", buttons ";

/// The buttons of the mouse, as the keyboard chip tells them.
pub const LEFT: u8 = 2;
pub const RIGHT: u8 = 1;

/// How many frames the machine has to be told of the mouse, and how many times a program has to
/// bring its pointer where it is asked.
const SETTLED: u32 = 25;

/// Hatari reads what it is given every 150000 cycles of the machine, 18.7 ms. A frame at 50 Hz is
/// longer and has one such time at least; at 60 or 71 Hz, or from the middle of a frame, it can be
/// in the frame after.
const READ: u32 = 2;

/// How many frames more a frozen machine makes, once it has a button, to be told of it whole.
const TOLD: u16 = 2;
const TRIES: u32 = 8;

/// Hatari's own settings. It gives a profile by pages of so many lines, which are to fit in what
/// is kept of its output.
const CONFIGURED: &str = "[Debugger]\nnDisasmLines = 1000\n";

/// The most bytes that an instruction of the 68000 takes.
const LONGEST: u32 = 10;

/// The most characters a file of sounds or of calls holds: more than a million sounds.
const LISTED: usize = 16 << 20;

/// A condition that is never met: the processor is at no odd address.
pub const NEVER: &str = "pc = 1";

/// The longest name of a symbol.
const NAME: usize = 128;

/// The pixels of the window for one of the machine's, the size of its screen, and a position.
type Look = ((i32, i32), (i32, i32), (i32, i32));

/// What is said of a Hatari that could no longer be trusted.
const ENDED: &str = "The session is ended";

/// The same, said of the Hatari that tries a file for the session.
fn elsewhere(why: &str) -> String {
    let ended = "The Hatari that tried it is ended, and the session is as it was";
    why.replace(ENDED, ended)
}

/// The most bytes that a state takes: 14 MiB of memory, two floppies, and what Hatari adds.
const LARGEST: u64 = 64 << 20;

/// A state that Hatari saved by itself, once it was tried.
pub struct Import {
    bytes: Vec<u8>,
    taken: state::Taken,
}

/// A picture that stays for some frames.
pub struct Picture {
    pub png: Vec<u8>,
    pub first: u16,
    pub frames: u16,
}

pub struct Settings {
    pub tos: PathBuf,
    pub floppy: Option<PathBuf>,
    /// The folder that is its hard drive.
    pub hard_drive: Option<PathBuf>,
    /// Path of a program on the floppy or on the hard drive, that starts by itself.
    pub program: Option<String>,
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
    kept: Mutex<Kept>,
    more: Notify,
}

#[derive(Default)]
struct Kept {
    text: String,
    /// How much was written before `text`, and let go.
    dropped: usize,
}

/// Why no answer came.
enum Silence {
    Ended(ExitStatus),
    /// It is there, and does not answer.
    Mute,
}

/// The registers of the 68000, in hexadecimal.
#[derive(Serialize, JsonSchema)]
pub struct Registers {
    /// D0 to D7.
    d: Vec<String>,
    /// A0 to A7. A7 is the stack pointer in use.
    a: Vec<String>,
    /// The address of the next instruction to run.
    pc: String,
    /// The status register.
    sr: String,
}

/// How the hardware is set, by address.
#[derive(Serialize, JsonSchema)]
pub struct Hardware {
    registers: Vec<Register>,
}

#[derive(Serialize, JsonSchema)]
struct Register {
    address: String,
    /// What the register is for. A timer's `reload` is the value it counts down from. The
    /// machine itself reads the count there, which Hatari does not give.
    name: String,
    /// Its value in hexadecimal, a byte or a word. A bit the register does not have is 0.
    value: String,
}

/// The registers that Hatari's memory holds as the machine set them: the address, the size,
/// the bits there are, the name. Others, such as the video address counter, hold what was
/// last read or written there, and not what the machine would read.
const HELD: [(u32, usize, u16, &str); 5] = [
    (0xff8001, 1, 0x0f, "memory configuration"),
    (0xff8201, 1, 0xff, "video base, high byte"),
    (0xff8203, 1, 0xff, "video base, middle byte"),
    (0xff820a, 1, 0x03, "synchronisation mode"),
    (0xff8260, 1, 0x03, "resolution"),
];
const PALETTE: u32 = 0xff8240;

/// The registers of the MFP: the address, the bits there are, what `info mfp`
/// calls it, the name. Hatari's memory is out of date for some.
const MFP: [(u32, u8, &str, &str); 18] = [
    (0xfffa03, 0xff, "Active Edge", "active edge"),
    (0xfffa05, 0xff, "Data Direction", "data direction"),
    (0xfffa07, 0xff, "Interrupt A Enable", "interrupt enable A"),
    (0xfffa09, 0xff, "Interrupt B Enable", "interrupt enable B"),
    (0xfffa0b, 0xff, "Interrupt A Pending", "interrupt pending A"),
    (0xfffa0d, 0xff, "Interrupt B Pending", "interrupt pending B"),
    (
        0xfffa0f,
        0xff,
        "Interrupt A In-Service",
        "interrupt in service A",
    ),
    (
        0xfffa11,
        0xff,
        "Interrupt B In-Service",
        "interrupt in service B",
    ),
    (0xfffa13, 0xff, "Interrupt A Mask", "interrupt mask A"),
    (0xfffa15, 0xff, "Interrupt B Mask", "interrupt mask B"),
    (0xfffa17, 0xf8, "Vector", "vector"),
    (0xfffa19, 0x0f, "Timer A Control", "timer A control"),
    (0xfffa1b, 0x0f, "Timer B Control", "timer B control"),
    (
        0xfffa1d,
        0x77,
        "Timer C/D Control",
        "timers C and D control",
    ),
    (0xfffa1f, 0xff, "Timer A Data", "timer A reload"),
    (0xfffa21, 0xff, "Timer B Data", "timer B reload"),
    (0xfffa23, 0xff, "Timer C Data", "timer C reload"),
    (0xfffa25, 0xff, "Timer D Data", "timer D reload"),
];

pub struct Hatari {
    child: Child,
    /// Where its debugger reads, once the machine is frozen.
    stdin: ChildStdin,
    output: Arc<Output>,
    /// Ends once Hatari can write nothing more.
    collected: JoinHandle<()>,
    fifo: PathBuf,
    folder: TempDir,
    /// The copy of the folder that is its hard drive.
    drive: Option<PathBuf>,
    pub version: String,
    machine: Machine,
    /// What a state must have been saved on to be loaded here.
    kind: String,
    tos: PathBuf,
    memory_kib: u32,
    window: bool,
    /// The buttons of the mouse that are down.
    pub held: u8,
    pub frozen: bool,
    marker: u32,
    /// Whether it runs as fast as the computer allows once resumed.
    pub fast: bool,
    /// The names of the routines, by address.
    symbols: BTreeMap<u32, String>,
    /// The addresses of its RAM and, when the image says where it goes, of its ROM.
    ram: Range<u64>,
    rom: Option<Range<u64>>,
}

impl Hatari {
    pub async fn start(settings: &Settings) -> Result<Self, String> {
        let exe = env::var_os("HATARI").unwrap_or_else(|| "hatari".into());
        let version = version(&exe).await?;
        let tos = readable(&settings.tos)?;
        let image = fs::read(&tos).map_err(|why| format!("{}: {why}", tos.display()))?;
        let rom = rom(&image);
        let kind = format!(
            "hatari {version}, {}, {} KiB, rom {:08x}",
            settings.machine.name(),
            settings.memory_kib,
            sum(&image)
        );
        if settings.window && !has_display() {
            return Err("no display to show Hatari's window on: \
                        neither $DISPLAY nor $WAYLAND_DISPLAY is set. \
                        A virtual one does, when this server is started by \
                        `xvfb-run -a hatarigato`"
                .into());
        }

        let folder = tempfile::Builder::new()
            .prefix("hatarigato-")
            .tempdir()
            .map_err(|why| format!("no folder for the session: {why}"))?;
        // Its HOME, below, is the session's folder.
        let settled = folder.path().join(".config/hatari");
        fs::create_dir_all(&settled)
            .and_then(|()| fs::write(settled.join("hatari.cfg"), CONFIGURED))
            .map_err(|why| format!("no settings for the session: {why}"))?;
        let fifo = folder.path().join("fifo");
        let (reader, writer) = io::pipe().map_err(|why| format!("no pipe: {why}"))?;
        let stderr = writer
            .try_clone()
            .map_err(|why| format!("no pipe: {why}"))?;

        let mut command = Command::new(from_here(Path::new(&exe)));
        command
            .arg("--tos")
            .arg(&tos)
            .args(["--machine", settings.machine.name()])
            .args(["--memsize", &settings.memory_kib.to_string()])
            .args(["--fast-boot", "on", "--sound", "off"])
            .args(["--confirm-quit", "off", "--statusbar", "off"])
            // It would else keep to itself a message that is the same as the one before.
            .arg("--msg-repeat")
            .arg("--cmd-fifo")
            .arg(&fifo)
            // The user's own Hatari settings would change the machine unseen. X finds its
            // key through HOME too, unless told where it is.
            .env("HOME", folder.path())
            // Its debugger takes no file name with a space: the session's files are named
            // from here.
            .current_dir(folder.path())
            .env("XAUTHORITY", from_here(&xauthority()))
            .env("PATH", path_from_here())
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
            // A button held in its window would else keep the pointer of whoever is there.
            .env("SDL_MOUSE_AUTO_CAPTURE", "0")
            .stdin(Stdio::piped())
            .stdout(writer)
            .stderr(stderr)
            .kill_on_drop(true);
        if let Some(&[major @ ..=1, minor]) = image.get(2..4)
            && (major, minor) < (1, 4)
        {
            let rom = format!("from TOS 1.04 on, and this ROM is {major}.{minor:02x}");
            // Hatari only warns of it, and starts nothing.
            if settings.program.is_some() {
                return Err(format!("program: Hatari starts one by itself {rom}"));
            }
            // Its manual says that it does not work well, and Hatari says nothing.
            if settings.hard_drive.is_some() {
                return Err(format!("hard_drive: a folder works as one {rom}"));
            }
        }
        let mut drive = None;
        if let Some(from) = &settings.hard_drive {
            let copy = folder.path().join("drive");
            let (from, to) = (from.clone(), copy.clone());
            aside(move |stop| drive::copied(&from, &to, stop)).await?;
            // As the kernel names it, and so as it is found again among the open files.
            let copy = fs::canonicalize(copy).map_err(|why| format!("the hard drive: {why}"))?;
            command.arg("--harddrive").arg(&copy);
            drive = Some(copy);
        }
        // After the hard drive: Hatari has the machine start from the last one it is given.
        let mut floppy = None;
        if let Some(from) = &settings.floppy {
            let copy = copied(from, &folder.path().join("floppy"))?;
            command.arg("--disk-a").arg(&copy);
            floppy = Some(copy);
        }
        if let Some(program) = &settings.program {
            // Neither Hatari nor the machine says anything of a program that is not there.
            let on_floppy = floppy::startable(program)?.0 == 'A';
            let program = match (&floppy, &drive) {
                (Some(floppy), _) if on_floppy => {
                    let held = fs::read(floppy).map_err(|why| format!("the floppy: {why}"))?;
                    floppy::program(&held, program)?
                }
                (_, Some(drive)) if !on_floppy => drive::program(drive, program)?,
                _ if on_floppy => {
                    return Err("program: there is no floppy to start it from".into());
                }
                _ => return Err("program: there is no hard drive to start it from".into()),
            };
            command.args(["--auto", &program]);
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
            stdin: child.stdin.take().expect("stdin is piped"),
            child,
            output,
            collected,
            fifo,
            folder,
            drive,
            version,
            machine: settings.machine,
            kind,
            tos: tos.clone(),
            memory_kib: settings.memory_kib,
            window: settings.window,
            held: 0,
            frozen: false,
            marker: 0,
            fast: false,
            symbols: BTreeMap::new(),
            ram: 0..u64::from(settings.memory_kib) * 1024,
            rom,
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
        let marker = self.marker();
        let from = self.output.end();
        let answered = async {
            while !self.send(&format!("hatari-debug e {marker}"))? {
                if let Ok(Some(status)) = self.child.try_wait() {
                    return Err(format!("Hatari did not start: {}", told(status)));
                }
                sleep(Duration::from_millis(10)).await;
            }
            match self.answer(from, marker).await {
                Ok(_) => Ok(()),
                Err(Silence::Ended(status)) => {
                    Err(format!("Hatari did not start: {}", told(status)))
                }
                Err(Silence::Mute) => Err("Hatari does not answer".into()),
            }
        };
        timeout(ANSWER, answered)
            .await
            .unwrap_or_else(|_| Err("Hatari does not answer".into()))?;
        // A script that starts Hatari and waits for it would hide it: what ends the script
        // leaves Hatari running.
        if !self.child.id().is_some_and(|pid| has_open(pid, &self.fifo)) {
            return Err("$HATARI starts Hatari as another process: \
                        name Hatari itself, or a script that ends in `exec`"
                .into());
        }
        let output = &self.output.kept.lock().unwrap().text;
        if CHANGED.iter().any(|sign| output.contains(sign)) {
            return Err("Hatari did not take the machine or its memory as asked".into());
        }
        // Hatari starts all the same with a floppy image it could not take.
        if floppy && !output.contains(INSERTED) {
            return Err(NOT_TAKEN.into());
        }
        if self.drive.is_some() && !output.contains(MOUNTED) {
            return Err("Hatari did not take the folder as a hard drive".into());
        }
        Ok(())
    }

    /// A number never used before in this session. The debugger, asked its value, writes it
    /// in a form nothing else takes: what comes before is the answer to what was asked.
    fn marker(&mut self) -> u32 {
        self.marker += 1;
        1_000_000 + self.marker
    }

    /// What Hatari wrote from a point on, once it has written the value of the marker.
    async fn answer(&mut self, from: usize, marker: u32) -> Result<String, Silence> {
        self.written(from, &[&value(marker)]).await
    }

    /// What Hatari wrote from a point on, once one of the signs is in it.
    async fn written(&mut self, from: usize, signs: &[&str]) -> Result<String, Silence> {
        let waited = async {
            loop {
                let more = self.output.more.notified();
                let text = self.output.since(from);
                if signs.iter().any(|sign| text.contains(sign)) {
                    return Ok(text);
                }
                tokio::select! {
                    _ = more => {}
                    status = self.child.wait() => {
                        return Err(status.map_or(Silence::Mute, Silence::Ended));
                    }
                }
            }
        };
        timeout(ANSWER, waited).await.unwrap_or(Err(Silence::Mute))
    }

    /// Stop the machine between two instructions. A Hatari that does not answer is ended,
    /// here and below: its state cannot be known.
    pub async fn freeze(&mut self) -> Result<(), String> {
        let from = self.output.end();
        // A condition that always holds, and that no other breakpoint has: the debugger opens
        // at the next instruction, and only then reads its stdin.
        let own = format!("pc < $8{:07x} :once", self.marker());
        let mut asked = self.send(&format!("hatari-debug b {own}")) == Ok(true);
        // Once for each other stop there can be: by hand, or by one of a run's breakpoints.
        for _ in 0..5 {
            let marker = self.marker();
            asked = asked && self.write(&format!("e {marker}")).await;
            let told = self.answered(asked, from, marker).await?;
            if told.contains(&format!("\t{own}\n")) {
                self.frozen = true;
                return Ok(());
            }
            // The debugger was already open, and the breakpoint is still to be read: let go of
            // that stop.
            asked = self.write("c").await;
        }
        Err(self.lost("Hatari does not stop where asked").await)
    }

    /// Let the frozen machine run again.
    pub async fn resume(&mut self) -> Result<(), String> {
        let marker = self.marker();
        let from = self.output.end();
        // By the fifo, where a speed told before can still wait to be read.
        let speed = format!("hatari-debug {}", speed(self.fast));
        // The fifo is read by the running machine alone: its answer says that it runs.
        let asked = self.write("c").await
            && self.send(&format!("{speed}\nhatari-debug e {marker}")) == Ok(true);
        self.answered(asked, from, marker).await?;
        self.frozen = false;
        Ok(())
    }

    /// Have the machine run as fast as the computer allows, or at its own speed, until it is told
    /// otherwise. A frozen one does once it is resumed.
    pub async fn fast_forward(&mut self, on: bool) -> Result<(), String> {
        self.fast = on;
        if !self.frozen {
            self.tell(&format!("hatari-debug {}", speed(on))).await?;
        }
        Ok(())
    }

    /// Let the frozen machine run until a condition is met, or for so many frames, and say
    /// whether it was met. The machine is frozen again, and no breakpoint is left.
    pub async fn run_until(&mut self, condition: &str, frames: u16) -> Result<bool, String> {
        self.run_told(condition, frames, None).await
    }

    /// Run as `run_until` does, with one more breakpoint, which tells and does not stop.
    async fn run_told(
        &mut self,
        condition: &str,
        frames: u16,
        teller: Option<&str>,
    ) -> Result<bool, String> {
        // A colon opens an option of the breakpoint, and a line is one command.
        if let Some(held) = condition.chars().find(|c| *c == ':' || c.is_control()) {
            return Err(format!("the condition holds {held:?}, which none can"));
        }
        if frames == 0 {
            return Err("frames: 0 leaves the machine no time to run".into());
        }
        let done = self.run(condition, frames, teller).await;
        // One that failed may have lost Hatari, and has said so.
        if self.frozen && !self.ended() {
            self.ask("b all").await?;
        }
        done
    }

    /// The number of frames since the machine was switched on or reset.
    pub async fn frame(&mut self) -> Result<u64, String> {
        let told = self.ask("e VBL").await?;
        let Some(now) = decimal(&told) else {
            let why = format!("the frame cannot be read in:\n{told}");
            return Err(self.lost(&why).await);
        };
        Ok(now)
    }

    async fn run(
        &mut self,
        condition: &str,
        frames: u16,
        teller: Option<&str>,
    ) -> Result<bool, String> {
        // Hatari only leaves out its wait between two frames: the machine is the same.
        self.ask(speed(true)).await?;
        // The breakpoints are numbered from 1, once none is left.
        self.ask("b all").await?;
        let command = format!("b {condition} :once");
        let told = self.ask(&command).await?;
        if !told.contains(TAKEN) {
            let said: Vec<&str> = told
                .lines()
                // What was asked is written back, before what is said of it.
                .filter(|line| !line.ends_with(&command))
                .collect();
            return Err(format!(
                "Hatari refuses the condition:\n{}",
                said.join("\n").trim_end()
            ));
        }
        let now = self.frame().await?;
        let last = now + u64::from(frames) - 1;
        // A reset of the machine, from the window, sets its frame counter back.
        let bounds = [format!("VBL > {last} :once"), format!("VBL < {now} :once")];
        for bound in bounds.iter().map(String::as_str).chain(teller) {
            let told = self.ask(&format!("b {bound}")).await?;
            if !told.contains(TAKEN) && !told.contains(TRACKED) {
                let why = format!("Hatari refuses {bound:?}:\n{told}");
                return Err(self.lost(&why).await);
            }
        }

        let from = self.output.end();
        self.frozen = false;
        if !self.write("c").await {
            return Err(self.unasked().await);
        }
        // A run can be long: a machine that answers its fifo is still running.
        let told = loop {
            match self.written(from, &[MATCHED]).await {
                Ok(told) => break told,
                Err(Silence::Ended(status)) => return Err(self.fell(status).await),
                Err(Silence::Mute) => {}
            }
            // Its debugger answers instead when it was opened by hand, from the window.
            let (runs, stopped) = (self.marker(), self.marker());
            let asked = self.write(&format!("e {stopped}")).await
                && self.send(&format!("hatari-debug e {runs}")) == Ok(true);
            if !asked {
                return Err(self.unasked().await);
            }
            let signs = [MATCHED, &value(runs), &value(stopped)];
            match self.written(from, &signs).await {
                Ok(told) if told.contains(MATCHED) || told.contains(&value(runs)) => {}
                Ok(_) => {
                    self.frozen = true;
                    return Err("the debugger was opened by hand before the condition was \
                                met: the machine is frozen there"
                        .into());
                }
                Err(Silence::Ended(status)) => return Err(self.fell(status).await),
                Err(Silence::Mute) => return Err(self.lost("Hatari does not answer").await),
            }
        };
        self.frozen = true;
        // Both can match at once.
        let matched = |number: u32| {
            let sign = format!("{number}. {MATCHED}");
            told.lines().any(|line| line.starts_with(&sign))
        };
        if matched(3) && !matched(1) {
            return Err("the machine was reset before the condition was met: \
                        it is frozen there"
                .into());
        }
        Ok(matched(1))
    }

    /// Freeze a machine left in the middle of a run, and leave it no breakpoint, no trace, no
    /// profile and no history.
    pub async fn halt(&mut self) -> Result<(), String> {
        if !self.frozen {
            self.freeze().await?;
        }
        self.trace(None).await?;
        self.ask("profile off").await?;
        self.ask("history off").await?;
        self.name_again().await?;
        self.ask("b all").await.map(drop)
    }

    /// The registers of the frozen machine.
    pub async fn registers(&mut self) -> Result<Registers, String> {
        let told = self.ask("r").await?;
        // `r` gives the address of the instruction after the next one.
        let pc = self.ask("e pc").await?;
        match registers(&told, &pc) {
            Some(registers) => Ok(registers),
            None => {
                let why = format!("the registers cannot be read in:\n{told}{pc}");
                Err(self.lost(&why).await)
            }
        }
    }

    /// Whether these registers can be written: each one there is, with a value it can hold.
    pub fn takes(&self, values: &BTreeMap<String, u32>) -> Result<(), String> {
        if values.is_empty() {
            return Err("no register is given".into());
        }
        // The bits of SR that a 68000 has, and those that the 68030 adds.
        let bits = match self.machine {
            Machine::Tt | Machine::Falcon => 0xf71f,
            _ => 0xa71f,
        };
        for (name, &value) in values {
            match name.as_bytes() {
                [b'a' | b'd', b'0'..=b'7'] => {}
                b"sr" if value & !bits != 0 => {
                    return Err(format!("sr has no bit for all of 0x{value:08x}"));
                }
                b"sr" => {}
                b"pc" if value % 2 == 1 => {
                    return Err(format!("0x{value:08x} is odd: no instruction is there"));
                }
                b"pc" => self.holds(value, 2, false)?,
                _ => {
                    return Err(format!(
                        "{name:?} is no register: there are d0 to d7, a0 to a7, pc and sr"
                    ));
                }
            }
        }
        Ok(())
    }

    /// Write registers of the frozen machine, which `takes` them, and read them all back. A
    /// processor in a STOP is given no PC and no SR: Hatari goes on counting it as stopped, so its
    /// next interrupt would come back four bytes too far, and SR would be set back.
    pub async fn write_registers(
        &mut self,
        values: &BTreeMap<String, u32>,
    ) -> Result<Registers, String> {
        let stops = values.contains_key("pc") || values.contains_key("sr");
        if stops && !self.ask("r").await?.contains("STP=0") {
            return Err(
                "the processor waits in a STOP instruction, which only an interrupt ends: \
                        its pc and its sr cannot be written, and nothing was"
                    .into(),
            );
        }
        // First SR: it says which stack pointer A7 is. PC comes last, by its name.
        let (first, rest): (Vec<_>, Vec<_>) = values.iter().partition(|(name, _)| *name == "sr");
        for (name, value) in first.into_iter().chain(rest) {
            self.ask(&format!("r {name}=${value:x}")).await?;
        }
        let held = self.registers().await?;
        for (name, value) in values {
            let (now, new) = match name.as_str() {
                "sr" => (&held.sr, format!("0x{value:04x}")),
                "pc" => (&held.pc, format!("0x{value:08x}")),
                _ => {
                    let many = if name.starts_with('d') {
                        &held.d
                    } else {
                        &held.a
                    };
                    let n = usize::from(name.as_bytes()[1] - b'0');
                    (&many[n], format!("0x{value:08x}"))
                }
            };
            if *now != new {
                return Err(format!(
                    "the write did not land: {name} holds {now}, and not {new}. \
                     The others were written."
                ));
            }
        }
        Ok(held)
    }

    /// How the hardware of the frozen machine is set.
    pub async fn hardware(&mut self) -> Result<Hardware, String> {
        self.is_st("the hardware is read")?;
        let colours = (0..16).map(|n| (PALETTE + 2 * n, 2, 0x777, format!("colour {n}")));
        let held = HELD.map(|(address, size, bits, name)| (address, size, bits, name.into()));
        let mut registers = Vec::new();
        for (address, size, bits, name) in held.into_iter().chain(colours) {
            let bytes = self.read_memory(address, size).await?;
            let value = bytes.iter().fold(0, |value, b| value << 8 | u16::from(*b)) & bits;
            registers.push(Register {
                address: format!("0x{address:08x}"),
                name,
                value: format!("0x{value:0width$x}", width = 2 * size),
            });
        }
        let told = self.ask("info mfp").await?;
        for (address, bits, label, name) in MFP {
            let value = told
                .lines()
                .find_map(|line| line.strip_prefix(label)?.strip_prefix(':'))
                .and_then(|value| u8::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok())
                .ok_or_else(|| format!("{label:?} cannot be read in:\n{told}"))?;
            registers.push(Register {
                address: format!("0x{address:08x}"),
                name: name.into(),
                value: format!("0x{:02x}", value & bits),
            });
        }
        registers.sort_by(|a, b| a.address.cmp(&b.address));
        Ok(Hardware { registers })
    }

    fn is_st(&self, what: &str) -> Result<(), String> {
        if matches!(self.machine, Machine::St | Machine::MegaSt) {
            return Ok(());
        }
        Err(format!(
            "{what} only on an ST or a Mega ST, and this is a {}: \
             what Hatari gives for it was not checked",
            self.machine.name()
        ))
    }

    /// Rebuild the screen of the frozen machine from its video memory, keep it as a PNG in a
    /// file that is not there yet, and give the same bytes.
    pub async fn capture(&mut self, to: &Path) -> Result<Vec<u8>, String> {
        self.is_st("the screen is captured")?;
        free(to)?;
        let base = self.base().await?;
        let png = self.shown(base).await?;
        keep(to, &png)?;
        Ok(png)
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and give each
    /// picture that differs from the one before it, with how many frames it lasts.
    pub async fn capture_frames(&mut self, frames: u16) -> Result<Vec<Picture>, String> {
        self.is_st("the screen is captured")?;
        self.next_frame().await?;
        let mut pictures: Vec<Picture> = Vec::new();
        for first in 1..=frames {
            // The video chip takes its address as a frame starts. One that is written later is
            // for the next frame, while a colour is shown at once.
            let base = self.base().await?;
            self.next_frame().await?;
            let png = self.shown(base).await?;
            match pictures.last_mut() {
                Some(picture) if picture.png == png => picture.frames += 1,
                _ => pictures.push(Picture {
                    png,
                    first,
                    frames: 1,
                }),
            }
        }
        Ok(pictures)
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and give each
    /// write to a register of the sound chip as a line: the frame, the register, the value.
    pub async fn capture_sound(&mut self, frames: u16) -> Result<String, String> {
        self.next_frame().await?;
        self.trace(Some("psg_write")).await?;
        let done = self.sounds(frames).await;
        // One that failed may have lost Hatari, and has said so.
        if self.frozen && !self.ended() {
            self.trace(None).await?;
        }
        done
    }

    async fn sounds(&mut self, frames: u16) -> Result<String, String> {
        let mut sounds = String::new();
        for frame in 1..=frames {
            let from = self.output.end();
            self.next_frame().await?;
            let told = self.output.whole(from).ok_or_else(|| {
                format!("frame {frame} has more writes to the sound chip than can be followed")
            })?;
            if told.lines().any(|line| line.starts_with(RESET)) {
                return Err(format!(
                    "the machine resets the sound chip in frame {frame}, which is no write"
                ));
            }
            for line in told.lines().filter(|line| line.contains(WRITTEN)) {
                let (register, value) = sound(line).ok_or_else(|| {
                    format!("a write to the sound chip cannot be read in: {line}")
                })?;
                sounds += &format!("{frame} {register} 0x{value:02x}\n");
            }
            fits(&sounds, frame)?;
        }
        Ok(sounds)
    }

    /// Give the debugger the names of a file, each moved by the offset of its section: the code,
    /// the data, the BSS. They take the place of the ones before, which stay when the file is
    /// refused. Gives how many there are.
    pub async fn load_symbols(&mut self, from: &Path, offsets: [u32; 3]) -> Result<usize, String> {
        let refused = |why: String| format!("{}: {why}", from.display());
        let text = fs::read_to_string(readable(from)?).map_err(|why| refused(why.to_string()))?;
        let symbols = symbols(&text, offsets).map_err(refused)?;
        let lines = symbols
            .iter()
            .map(|(address, (kind, name))| format!("{address:x} {kind} {name}\n"));
        fs::write(self.folder.path().join("new"), lines.collect::<String>())
            .map_err(|why| format!("nothing was loaded: {why}"))?;
        let told = self.ask("symbols new").await?;
        let all = format!("Loaded {} symbols ", symbols.len());
        if !told.lines().any(|line| line.starts_with(&all)) {
            // Hatari let go of the ones before.
            let before = if self.symbols.is_empty() {
                "free"
            } else {
                "symbols"
            };
            self.ask(&format!("symbols {before}")).await?;
            let why = format!("Hatari does not take all of it:\n{}", excerpt(&told));
            return Err(refused(why));
        }
        fs::rename(
            self.folder.path().join("new"),
            self.folder.path().join("symbols"),
        )
        .map_err(|why| format!("the symbols are loaded, and cannot be kept: {why}"))?;
        // Hatari tells each of them that the processor comes to, whatever its type.
        let names = symbols.into_iter();
        self.symbols = names.map(|(address, (_, name))| (address, name)).collect();
        Ok(self.symbols.len())
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and give each
    /// start of a routine that has a name as a line: the frame, the name.
    pub async fn capture_calls(&mut self, frames: u16) -> Result<String, String> {
        if self.symbols.is_empty() {
            return Err("no routine has a name: load a file of symbols first".into());
        }
        self.next_frame().await?;
        self.trace(Some("cpu_symbols")).await?;
        let done = self.calls(frames).await;
        // One that failed may have lost Hatari, and has said so.
        if self.frozen && !self.ended() {
            self.trace(None).await?;
        }
        done
    }

    async fn calls(&mut self, frames: u16) -> Result<String, String> {
        let names: HashMap<String, u32> = self
            .symbols
            .iter()
            .map(|(at, name)| (name.clone(), *at))
            .collect();
        let mut calls = String::new();
        // Hatari tells a routine as the machine comes to it. The one it is frozen at has not
        // started, and is of the next frame.
        let mut next = self.at().await?;
        for frame in 1..=frames {
            let from = self.output.end();
            self.next_frame().await?;
            let told = self.output.whole(from).ok_or_else(|| {
                format!("frame {frame} has more starts of routines than can be followed")
            })?;
            let first = next.take();
            next = self.at().await?;
            let mut started: Vec<&str> = told
                .lines()
                .filter(|line| names.contains_key(*line))
                .collect();
            // Hatari tells a name again and again while the processor waits there.
            let again: HashSet<&str> = started
                .windows(2)
                .filter(|two| two[0] == two[1])
                .map(|two| two[0])
                .collect();
            for name in again {
                if self.read_memory(names[name], 2).await? == [0x4e, 0x72] {
                    return Err(format!(
                        "`{name}` is a STOP instruction, whose starts cannot be told from its wait: \
                         load the symbols without it"
                    ));
                }
            }
            if next.is_some() && started.pop() != next.as_deref() {
                return Err(format!(
                    "the starts of routines in frame {frame} cannot be told apart"
                ));
            }
            for name in first.as_deref().into_iter().chain(started) {
                calls += &format!("{frame} {name}\n");
            }
            fits(&calls, frame)?;
        }
        Ok(calls)
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and give each change
    /// of a value of 1, 2 or 4 bytes as a line: the frame, the address of the instruction that ran
    /// just before, the value before and after, and the last name at or before that address.
    pub async fn capture_changes(
        &mut self,
        address: u32,
        size: usize,
        frames: u16,
    ) -> Result<String, String> {
        let width = match size {
            1 => "b",
            2 => "w",
            4 => "l",
            _ => return Err(format!("the size is 1, 2 or 4 bytes, and not {size}")),
        };
        if size > 1 && address % 2 == 1 {
            return Err(format!("0x{address:08x} is odd: a value there has 1 byte"));
        }
        self.holds(address, size, true)?;
        // What Hatari does at each change: tell the last instruction of its history, which the
        // next one has not joined yet.
        fs::write(self.folder.path().join("changed"), "history 1\n")
            .map_err(|why| format!("nothing was asked: {why}"))?;
        let value = format!("( ${address:x} ).{width}");
        let teller = format!("{value} ! {value} :trace :quiet :noinit :file changed");
        self.next_frame().await?;
        self.ask("history cpu").await?;
        let done = self.changes(address, size, frames, &teller).await;
        // One that failed may have lost Hatari, and has said so.
        if self.frozen && !self.ended() {
            self.ask("history off").await?;
        }
        done
    }

    async fn changes(
        &mut self,
        address: u32,
        size: usize,
        frames: u16,
        teller: &str,
    ) -> Result<String, String> {
        let mut changes = String::new();
        let mut value = self.long(address, size).await?;
        for frame in 1..=frames {
            let from = self.output.end();
            self.run_told(NEVER, 1, Some(teller)).await?;
            let told = self.output.whole(from).ok_or_else(|| {
                format!("frame {frame} has more changes of the value than can be followed")
            })?;
            let told = changed(&told, address)
                .ok_or_else(|| format!("the changes in frame {frame} cannot be read"))?;
            for (after, by) in told {
                let width = 2 + 2 * size;
                changes += &format!("{frame} 0x{by:08x} {value:#0width$x} {after:#0width$x}");
                if let Some((at, name)) = self.symbols.range(..=by).next_back() {
                    changes += &match by - at {
                        0 => format!(" {name}"),
                        past => format!(" {name}+0x{past:x}"),
                    };
                }
                changes.push('\n');
                value = after;
            }
            let held = self.long(address, size).await?;
            if held != value {
                return Err(format!(
                    "a change in frame {frame} was not told: the value is 0x{held:x}, and not \
                     0x{value:x}"
                ));
            }
            fits(&changes, frame)?;
        }
        Ok(changes)
    }

    /// A value of 4 bytes at most in the memory.
    async fn long(&mut self, address: u32, size: usize) -> Result<u32, String> {
        let bytes = self.read_memory(address, size).await?;
        Ok(bytes.iter().fold(0, |all, one| all << 8 | u32::from(*one)))
    }

    /// The name of the routine that the frozen machine is at the start of.
    async fn at(&mut self) -> Result<Option<String>, String> {
        let told = self.ask("e pc").await?;
        let Some(pc) = decimal(&told) else {
            let why = format!("the address cannot be read in:\n{told}");
            return Err(self.lost(&why).await);
        };
        Ok(self.symbols.get(&(pc as u32)).cloned())
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and give the ranges
    /// of a part of its memory that were executed: each its start, and the address after its end.
    pub async fn capture_code(
        &mut self,
        part: Range<u32>,
        frames: u16,
    ) -> Result<Vec<Range<u32>>, String> {
        if matches!(self.machine, Machine::Tt | Machine::Falcon) {
            return Err(
                "which code ran is told on a machine with a 68000, not on a TT or a Falcon".into(),
            );
        }
        self.next_frame().await?;
        if !self.symbols.is_empty() {
            // With names, the profiler also keeps each call, for as long as it runs.
            self.ask("symbols free").await?;
        }
        self.ask("profile on").await?;
        let mut done = self.run_until(NEVER, frames).await.map(drop);
        // One that failed may have lost Hatari, and has said so.
        if self.frozen && !self.ended() {
            self.ask("profile off").await?;
            self.name_again().await?;
        }
        let mut ran: Vec<Range<u32>> = Vec::new();
        // One that starts before can end inside. Below the ROM Hatari can have no memory, and would
        // say that the profile ends there.
        let rom = self.rom.as_ref().map_or(0, |rom| rom.start as u32);
        let least = if part.start >= rom { rom } else { 0 };
        let mut from = part.start.saturating_sub(LONGEST - 2).max(least) & !1;
        while done.is_ok() && from < part.end {
            let told = self.ask(&format!("profile addresses ${from:x}")).await?;
            let Some((page, last)) = profiled(&told) else {
                done = Err(format!(
                    "the profile cannot be read in:\n{}",
                    excerpt(&told)
                ));
                break;
            };
            for one in &page {
                let (start, end) = (one.start.max(part.start), one.end.min(part.end));
                match ran.last_mut() {
                    _ if start >= end => {}
                    Some(before) if start <= before.end => before.end = before.end.max(end),
                    _ => ran.push(start..end),
                }
            }
            match page.last() {
                Some(one) if !last => from = one.start + 2,
                _ => break,
            }
        }
        done.map(|()| ran)
    }

    /// Give the debugger the symbols that it had to let go of.
    async fn name_again(&mut self) -> Result<(), String> {
        if !self.symbols.is_empty() {
            self.ask("symbols symbols").await?;
        }
        Ok(())
    }

    async fn next_frame(&mut self) -> Result<(), String> {
        self.run_until(NEVER, 1).await.map(drop)
    }

    /// Where the video memory is.
    async fn base(&mut self) -> Result<u32, String> {
        let base = self.read_memory(0xff8201, 3).await?;
        Ok(u32::from(base[0]) << 16 | u32::from(base[2]) << 8)
    }

    /// The PNG of the screen at an address, with the colours of now.
    async fn shown(&mut self, base: u32) -> Result<Vec<u8>, String> {
        let mode = self.read_memory(0xff8260, 1).await?[0] & 3;
        if let Some(name) = [None, Some("medium"), Some("high"), Some("unknown")][usize::from(mode)]
        {
            return Err(format!(
                "the machine is in {name} resolution, and only the low one, 320x200, is captured"
            ));
        }
        self.holds(base, screen::FRAME, false)
            .map_err(|why| format!("the video memory cannot be read: {why}"))?;
        let frame = self.read_memory(base, screen::FRAME).await?;
        let palette = self.read_memory(PALETTE, 32).await?;
        Ok(screen::png(&frame, &palette))
    }

    /// Refuse what is not all in the machine's memory. Hatari does not: it reads zeros
    /// there, and it writes over the ROM.
    pub fn holds(&self, address: u32, length: usize, written: bool) -> Result<(), String> {
        let start = u64::from(address);
        let end = start.saturating_add(length as u64);
        let within = |held: &Range<u64>| held.start <= start && end <= held.end;
        // The first eight bytes are the ROM's, seen a second time.
        let ram = if written {
            8..self.ram.end
        } else {
            self.ram.clone()
        };
        let rom = self.rom.as_ref().filter(|_| !written);
        if length == 0 {
            return Err("nothing to read or write: the length is 0".into());
        }
        if within(&ram) || rom.is_some_and(within) {
            return Ok(());
        }
        let mut why = format!(
            "0x{start:08x} to 0x{end:08x} is not all in RAM, 0x{:08x} to 0x{:08x}",
            ram.start, ram.end
        );
        if let Some(rom) = rom {
            why += &format!(", nor in ROM, 0x{:08x} to 0x{:08x}", rom.start, rom.end);
        }
        Err(why)
    }

    /// Read the memory of the frozen machine.
    pub async fn read_memory(&mut self, address: u32, length: usize) -> Result<Vec<u8>, String> {
        let file = self.cleared("read")?;
        let told = self
            .ask(&format!("savebin read ${address:x} ${length:x}"))
            .await?;
        let bytes = fs::read(&file).map_err(|why| format!("nothing was read: {why}\n{told}"))?;
        if bytes.len() != length {
            return Err(format!("{} bytes were read, and not {length}", bytes.len()));
        }
        Ok(bytes)
    }

    /// Write to the memory of the frozen machine, and read it back.
    pub async fn write_memory(&mut self, address: u32, bytes: &[u8]) -> Result<(), String> {
        fs::write(self.folder.path().join("write"), bytes)
            .map_err(|why| format!("nothing was written: {why}"))?;
        self.ask(&format!("loadbin write ${address:x}")).await?;
        let held = self.read_memory(address, bytes.len()).await?;
        match (address..)
            .zip(bytes.iter().zip(&held))
            .find(|(_, (new, held))| new != held)
        {
            None => Ok(()),
            Some((at, (new, held))) => Err(format!(
                "the write did not land: 0x{at:08x} holds 0x{held:02x}, and not 0x{new:02x}"
            )),
        }
    }

    /// The path of a file Hatari is to write, with what an earlier call left there gone: it
    /// must not be taken for the new one.
    fn cleared(&self, name: &str) -> Result<PathBuf, String> {
        let file = self.folder.path().join(name);
        match fs::remove_file(&file) {
            Err(why) if why.kind() != ErrorKind::NotFound => {
                Err(format!("the file of an earlier call stays: {why}"))
            }
            _ => Ok(file),
        }
    }

    /// Press a key, hold it for so many frames, and release it. A frozen machine is frozen again at
    /// the end of the frame in which it has the release.
    pub async fn press_key(&mut self, scancode: u8, frames: u16) -> Result<(), String> {
        self.hold_back(true).await?;
        let done = self.key(scancode, frames).await;
        self.let_go(done).await
    }

    /// Keep a fast machine at its own speed for as long as a key or a button is held, or let it
    /// go fast again: the time that a call takes would be too many of its frames.
    async fn hold_back(&mut self, held: bool) -> Result<(), String> {
        if self.fast && !self.frozen {
            self.tell(&format!("hatari-debug {}", speed(!held))).await?;
        }
        Ok(())
    }

    /// Hold a fast machine back no more, whatever came of it. A machine that is gone or was frozen
    /// by hand is told first, unless that is what came of it.
    async fn let_go(&mut self, done: Result<(), String>) -> Result<(), String> {
        if done.is_err() && self.ended() {
            return done;
        }
        self.hold_back(false).await?;
        done
    }

    async fn key(&mut self, scancode: u8, frames: u16) -> Result<(), String> {
        // In hexadecimal: a lone digit would be the character.
        let down = self
            .give(&format!("hatari-event keydown {scancode:#04x}"))
            .await;
        // A frozen machine makes the last of these frames to have the release.
        let held = match (&down, self.frozen, frames) {
            (Err(why), ..) => Err(why.clone()),
            (_, true, 1) => Ok(()),
            (_, true, _) => self.runs_for(frames - 1).await,
            (_, false, _) => self.runs_for(frames).await,
        };
        // Whatever came of the press: no key is left down.
        let up = format!("hatari-event keyup {scancode:#04x}");
        if held.is_err() && (self.frozen || self.ended()) {
            // The machine stays where it was stopped, and has the release once it runs.
            let _ = self.send(&up);
            return held;
        }
        let up = self.give(&up).await?;
        held?;
        let down = down?;
        if [&down, &up]
            .iter()
            .any(|told| told.contains("unrecognized event"))
        {
            return Err(format!(
                "Hatari did not take the key:\n{}",
                said(&(down + &up))
            ));
        }
        Ok(())
    }

    /// Let the frozen machine make so many frames, or wait until the running one has.
    async fn runs_for(&mut self, frames: u16) -> Result<(), String> {
        if self.frozen {
            return self.run_until(NEVER, frames).await.map(drop);
        }
        let frames = u64::from(frames);
        let mut first = None;
        // The fifo is read once a frame: that many questions are more than enough.
        for _ in 0..10 * frames {
            let told = self.tell("hatari-debug e VBL").await?;
            let now =
                decimal(&told).ok_or_else(|| format!("the frame cannot be read in:\n{told}"))?;
            if now >= *first.get_or_insert(now) + frames {
                return Ok(());
            }
        }
        Err(format!("the machine did not make {frames} frames"))
    }

    /// Let the frozen machine make one frame, or wait for about as long as the running one takes.
    async fn goes_on(&mut self) -> Result<(), String> {
        if self.frozen {
            return self.runs_for(1).await;
        }
        sleep(FRAME).await;
        Ok(())
    }

    /// Give the machine a line by the fifo, and what Hatari wrote until it had it. A frozen one
    /// makes the frame in which it has it, with all that its window was sent before.
    async fn give(&mut self, line: &str) -> Result<String, String> {
        if !self.frozen {
            return self.tell(line).await;
        }
        let had = self.marker();
        let from = self.output.end();
        if self.send(&format!("{line}\nhatari-debug e {had}")) != Ok(true) {
            return Err(self.unasked().await);
        }
        for _ in 0..READ {
            self.runs_for(1).await?;
            let told = self.output.since(from);
            if told.contains(&value(had)) {
                return Ok(told);
            }
        }
        // It would have it later, at a frame that nobody chose.
        Err(self.lost("Hatari did not take what it was given").await)
    }

    /// Give the running machine a line by the fifo, and what Hatari wrote until it had it.
    async fn tell(&mut self, line: &str) -> Result<String, String> {
        let (runs, stopped) = (self.marker(), self.marker());
        let from = self.output.end();
        if self.send(&format!("{line}\nhatari-debug e {runs}")) != Ok(true) {
            return Err(self.unasked().await);
        }
        match self.answer(from, runs).await {
            Ok(told) => return Ok(told),
            Err(Silence::Ended(status)) => return Err(self.fell(status).await),
            Err(Silence::Mute) => {}
        }
        // Its debugger answers instead when it was opened by hand, from the window.
        let asked = self.write(&format!("e {stopped}")).await;
        self.answered(asked, from, stopped).await?;
        self.frozen = true;
        Err(
            "the debugger was opened by hand: the machine is frozen there, and will have \
             what it was given once it runs"
                .into(),
        )
    }

    /// Move the mouse of the machine by so many of its pixels, in small steps, and check
    /// what its keyboard chip tells the program.
    pub async fn move_mouse(&mut self, x: i32, y: i32) -> Result<(), String> {
        let zoom = self.look(None).await?.0;
        let told = self.glide(x, y, zoom).await?;
        if told == (x, y) {
            return Ok(());
        }
        Err(format!(
            "the machine was told of a move of {}, {}, and not {x}, {y}: its program may read \
             the mouse in another way, or someone moved it",
            told.0, told.1
        ))
    }

    /// Move the mouse until the program has its pointer where it is asked, by the two words
    /// where it keeps the position.
    pub async fn point_mouse(&mut self, to: (i32, i32), kept: [u32; 2]) -> Result<(), String> {
        for address in kept {
            self.holds(address, 2, false)?;
        }
        let (zoom, size, mut at) = self.look(Some(kept)).await?;
        if !(0..size.0).contains(&to.0) || !(0..size.1).contains(&to.1) {
            return Err(format!(
                "{}, {} is not on the screen, which has {} by {} pixels",
                to.0, to.1, size.0, size.1
            ));
        }
        // More than once for a program that makes less or more of a move than it is.
        for _ in 0..TRIES {
            if at == to {
                return Ok(());
            }
            let (x, y) = (to.0 - at.0, to.1 - at.1);
            self.glide(x.clamp(-640, 640), y.clamp(-400, 400), zoom)
                .await?;
            for _ in 0..TRIES {
                at = self.look(Some(kept)).await?.2;
                if at == to {
                    return Ok(());
                }
                for _ in 0..3 {
                    self.goes_on().await?;
                }
            }
        }
        Err(format!(
            "the pointer is at {}, {}, and not at {}, {}",
            at.0, at.1, to.0, to.1
        ))
    }

    /// Press a button of the machine's mouse, hold it for a few frames, and release it.
    pub async fn click(&mut self, button: u8) -> Result<(), String> {
        self.can_push(button, true)?;
        let mouse = Arc::new(self.mouse().await?);
        self.hold_back(true).await?;
        self.trace(Some(MOUSE)).await?;
        let mut done = self.push(&mouse, button, true).await;
        if done.is_ok() {
            done = self.runs_for(HELD_FOR).await;
        }
        if self.held & button != 0 {
            // Whatever came of it: no button is left down.
            let up = if done.is_err() && self.frozen {
                // The machine stays where it was stopped, and has the release once it runs.
                self.held ^= button;
                push_button(&mouse, button, false).await
            } else {
                self.push(&mouse, button, false).await
            };
            done = done.and(up);
        }
        let done = self.untraced(done).await;
        self.let_go(done).await
    }

    /// Click the left button of the machine's mouse twice, as fast as its desktop wants
    /// it. Hatari counts the frames of it: 3 down, 4 up and 4 down, however fast the machine is.
    pub async fn double_click(&mut self) -> Result<(), String> {
        self.can_push(LEFT, true)?;
        self.mouse().await?;
        // It would else take a click of the last frames for the first of the two.
        self.runs_for(8).await?;
        let from = self.trace(Some(MOUSE)).await?;
        let mut done = self.give("hatari-event doubleclick").await.map(drop);
        if done.is_ok() {
            done = self.runs_for(16).await;
        }
        let mut told = Vec::new();
        self.told_by_mouse(from, &mut told);
        self.untraced(done).await?;
        let mut downs: Vec<_> = packets(&told).map(|(held, ..)| held & LEFT != 0).collect();
        downs.dedup();
        match downs.iter().filter(|down| **down).count() {
            2 if downs.last() == Some(&false) => Ok(()),
            0 => Err(UNTOLD.into()),
            _ => Err("the machine was told something else than two clicks".into()),
        }
    }

    /// Press or release a button of the machine's mouse.
    pub async fn press_button(&mut self, button: u8, down: bool) -> Result<(), String> {
        self.can_push(button, down)?;
        let mouse = Arc::new(self.mouse().await?);
        self.trace(Some(MOUSE)).await?;
        let done = self.push(&mouse, button, down).await;
        self.untraced(done).await
    }

    /// Release the buttons of the mouse that are down, except those to keep. A frozen machine is
    /// told once it runs.
    pub async fn release(&mut self, keep: u8) -> Result<(), String> {
        let mut done = Ok(());
        for button in [LEFT, RIGHT] {
            if self.held & !keep & button == 0 {
                continue;
            }
            let released = if self.frozen {
                self.held ^= button;
                match self.mouse().await {
                    Ok(mouse) => push_button(&Arc::new(mouse), button, false).await,
                    Err(why) => Err(why),
                }
            } else {
                self.press_button(button, false).await
            };
            done = done.and(released);
        }
        done
    }

    fn can_push(&self, button: u8, down: bool) -> Result<(), String> {
        match (self.held & button != 0, down) {
            (true, true) => Err("the button is already down".into()),
            (false, false) => Err("the button is not down".into()),
            _ => Ok(()),
        }
    }

    /// Press or release a button, and wait until the keyboard chip told it. One whose press was
    /// not told is released.
    async fn push(&mut self, mouse: &Arc<Mouse>, button: u8, down: bool) -> Result<(), String> {
        let mut from = self.output.end();
        // A press that failed can have been taken: it is down until a release says otherwise.
        self.held |= button;
        push_button(mouse, button, down).await?;
        if !down {
            self.held ^= button;
        }
        let mut told = Vec::new();
        for _ in 0..if self.frozen { 1 } else { SETTLED } {
            if self.frozen {
                // As many frames each time: the caller can count on them.
                self.taken(mouse).await?;
                self.runs_for(TOLD).await?;
            } else {
                sleep(FRAME).await;
            }
            from = self.told_by_mouse(from, &mut told);
            if packets(&told).any(|(buttons, ..)| (buttons & button != 0) == down) {
                return Ok(());
            }
        }
        if down {
            push_button(mouse, button, false).await?;
            self.held ^= button;
        }
        Err(UNTOLD.into())
    }

    /// Let the frozen machine have what was sent to its window, in the frame it makes.
    async fn taken(&mut self, mouse: &Arc<Mouse>) -> Result<(), String> {
        arrived(mouse).await?;
        self.give("hatari-debug e 0").await.map(drop)
    }

    async fn mouse(&self) -> Result<Mouse, String> {
        if !self.window {
            return Err(
                "the mouse goes through Hatari's window, and this session has none: \
                        start it with `window`. The window can be on a virtual display, and on no \
                        screen, when this server is started by `xvfb-run -a hatarigato`"
                    .into(),
            );
        }
        let process = self.child.id().ok_or("Hatari is gone")?;
        let found = tokio::task::spawn_blocking(move || Mouse::over(process));
        match timeout(ANSWER, found).await {
            Ok(Ok(found)) => found.map_err(no_window),
            _ => Err("the X display does not answer".into()),
        }
    }

    /// Stop the machine for an instant, if it runs, to see how many pixels of the window one of its own
    /// takes, the size of its screen, and the position kept at two addresses.
    async fn look(&mut self, kept: Option<[u32; 2]>) -> Result<Look, String> {
        let ran = !self.frozen;
        if ran {
            self.freeze().await?;
        }
        let seen = async {
            let mode = self.read_memory(0xff8260, 1).await?[0] & 3;
            let mut at = [0; 2];
            for (one, address) in at.iter_mut().zip(kept.into_iter().flatten()) {
                let word = self.read_memory(address, 2).await?;
                *one = i32::from(i16::from_be_bytes([word[0], word[1]]));
            }
            let (zoom, size) = match (mode, self.machine) {
                (_, Machine::Tt | Machine::Falcon) => {
                    return Err("the mouse of a TT or a Falcon is not moved".into());
                }
                (0, _) => ((2, 2), (320, 200)),
                (1, _) => ((1, 2), (640, 200)),
                _ => return Err("the mouse is moved in low and in medium resolution".into()),
            };
            Ok((zoom, size, (at[0], at[1])))
        }
        .await;
        if ran && !self.ended() {
            self.resume().await?;
        }
        seen
    }

    /// Move the mouse smoothly, and give the move that the machine's keyboard chip told.
    async fn glide(&mut self, x: i32, y: i32, zoom: (i32, i32)) -> Result<(i32, i32), String> {
        let mut mouse = Arc::new(self.mouse().await?);
        let mut from = self.trace(Some(MOUSE)).await?;
        let mut told = Vec::new();
        let sum = |told: &[u8]| packets(told).fold((0, 0), |sum, (_, x, y)| (sum.0 + x, sum.1 + y));
        let steps = (x.abs().max(y.abs()) + STEP - 1) / STEP;
        let mut sent = Ok(());
        for step in 1..=steps {
            let part = |all: i32| all * step / steps - all * (step - 1) / steps;
            // Whoever else had it, to wait for the display, is done with it.
            sent = match Arc::get_mut(&mut mouse) {
                Some(mouse) => mouse
                    .by(part(x) * zoom.0, part(y) * zoom.1)
                    .map_err(no_window),
                None => Err("the X display does not answer".into()),
            };
            if sent.is_ok() && self.frozen {
                sent = self.taken(&mouse).await;
            } else if sent.is_ok() {
                sleep(FRAME).await;
            }
            if sent.is_err() {
                break;
            }
            from = self.told_by_mouse(from, &mut told);
        }
        for _ in 0..SETTLED {
            if sent.is_err() || sum(&told) == (x, y) {
                break;
            }
            sent = self.goes_on().await;
            from = self.told_by_mouse(from, &mut told);
        }
        self.untraced(sent).await?;
        Ok(sum(&told))
    }

    /// Have Hatari tell what one of its chips does, or no more. Gives where that starts.
    async fn trace(&mut self, what: Option<&str>) -> Result<usize, String> {
        let from = self.output.end();
        let what = what.unwrap_or("none");
        if self.frozen {
            self.ask(&format!("trace {what}")).await?;
        } else {
            self.tell(&format!("hatari-debug trace {what}")).await?;
        }
        Ok(from)
    }

    /// Trace no more, whatever came of what was traced. A machine that is gone or was frozen by
    /// hand is told first, unless that is what came of it.
    async fn untraced(&mut self, done: Result<(), String>) -> Result<(), String> {
        if done.is_err() && self.ended() {
            return done;
        }
        self.trace(None).await?;
        done
    }

    /// Add the bytes the keyboard chip sent since a point, and give where the next ones start.
    fn told_by_mouse(&self, from: usize, told: &mut Vec<u8>) -> usize {
        let text = self.output.since(from);
        let whole = text.rfind('\n').map_or(0, |end| end + 1);
        told.extend(text[..whole].lines().filter_map(|line| {
            let byte = line.strip_prefix("ikbd acia prepare tx tsr=0x")?;
            u8::from_str_radix(byte.split(' ').next()?, 16).ok()
        }));
        from + whole
    }

    /// Copy a floppy image into the session's folder, once another Hatari has read it. For an
    /// image it does not know, Hatari ejects the one that is there. It takes one that is too
    /// short, and falls once the machine turns the disk.
    pub async fn tried(&mut self, floppy: &Path) -> Result<PathBuf, String> {
        let folder = format!("floppy-{}", self.marker());
        let folder = self.folder.path().join(folder);
        let copy = copied(floppy, &folder)?;
        // The debugger takes neither a space nor a long name. Hatari goes by the extension.
        let name = copy.file_name().unwrap().to_string_lossy().to_lowercase();
        let packed = name.strip_suffix(".gz");
        let extension = packed
            .unwrap_or(&name)
            .rsplit('.')
            .next()
            .unwrap_or_default();
        let extension: String = extension
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        let end = if packed.is_some() { ".gz" } else { "" };
        let tried = folder.join(format!("disk.{extension}{end}"));
        fs::rename(&copy, &tried)
            .map_err(|why| format!("{}: not copied: {why}", floppy.display()))?;

        let settings = Settings {
            tos: self.tos.clone(),
            floppy: Some(tried.clone()),
            hard_drive: None,
            program: None,
            machine: self.machine,
            memory_kib: self.memory_kib,
            window: false,
        };
        let refused = |why: String| {
            let (name, why) = (floppy.display(), elsewhere(&why));
            format!("{name}: Hatari does not take this floppy image: {why}")
        };
        let untried = |why: String| {
            let why = elsewhere(&why);
            format!("the floppy image could not be tried: {why}")
        };
        let mut other = Hatari::start(&settings).await.map_err(|why| {
            if why.contains(NOT_TAKEN) {
                refused(why)
            } else {
                untried(why)
            }
        })?;
        match other.reads_a_floppy().await {
            Ok(()) => other.end().await.map(|_| tried).map_err(untried),
            Err(why) if other.ended() => Err(refused(why)),
            Err(why) => Err(untried(why)),
        }
    }

    /// Have the machine turn the disk in drive A, whatever its ROM does, until its controller
    /// has looked for a sector.
    async fn reads_a_floppy(&mut self) -> Result<(), String> {
        self.freeze().await?;
        // Drive A, side 0, by the sound chip's port; the command "read address"; wait for its
        // end, told by bit 5 of $fffa01; then for ever.
        let program = "w $70000 $11 $fc $00 $0e $88 $00 $11 $fc $00 $05 $88 $02 \
                       $31 $fc $00 $80 $86 $06 $31 $fc $00 $c0 $86 $04 \
                       $08 $38 $00 $05 $fa $01 $66 $f8 $60 $fe";
        for command in [program, "r pc=$70000", "r sr=$2700"] {
            self.ask(command).await?;
        }
        if self.run_until("pc = $70020", TURNS).await? {
            Ok(())
        } else {
            Err("its drive does not answer".into())
        }
    }

    /// Put a floppy that was tried in drive A, in place of the one that is there. The machine
    /// stays as it is, running or frozen.
    pub async fn insert_floppy(&mut self, tried: &Path) -> Result<(), String> {
        let name = tried
            .strip_prefix(self.folder.path())
            .expect("a floppy that was tried is in the session's folder")
            .display()
            .to_string();
        let ran = !self.frozen;
        if ran {
            self.freeze().await?;
        }
        let told = self.ask(&format!("setopt --disk-a {name}")).await?;
        if ran {
            self.resume().await?;
        }
        if !told.contains(INSERTED) {
            return Err(format!("{NOT_TAKEN}, and drive A may be empty:\n{told}"));
        }
        Ok(())
    }

    /// Save the state of the frozen machine to a file that is not there yet. The machine is
    /// then one instruction further, as it is after a load: from there on, both are the same.
    pub async fn save_state(&mut self, to: &Path) -> Result<(), String> {
        free(to)?;
        let file = self.cleared("save")?;
        let told = self.ask("statesave save").await?;
        if !told.contains("Memory state file saved:") {
            return Err(format!("Hatari did not save the state:\n{}", said(&told)));
        }
        let state = match &self.drive {
            None => fs::read(&file)
                .map_err(|why| why.to_string())
                .and_then(|state| marked(state, &self.kind, self.held, &self.tos)),
            Some(drive) => {
                let process = self.child.id().ok_or("Hatari is gone")?;
                let open = drive::open(process, drive).map_err(|why| {
                    format!("which files the machine has open is not known: {why}")
                })?;
                let folder = drive.clone();
                let sum = aside(move |stop| drive::sum(&folder, stop)).await?;
                unpacked(&file).and_then(|mut state| {
                    // Hatari opens it again by the name it had, which is another file or none.
                    for file in open {
                        if !drive::kept_open(&mut state, &file) {
                            return Err(format!(
                                "the machine has a file open that was deleted or renamed since: {}",
                                file.strip_prefix(drive).unwrap_or(&file).display()
                            ));
                        }
                    }
                    drive::unnamed(&mut state, drive)?;
                    let kind = format!("{}{DRIVE}{sum:08x}", self.kind);
                    marked(packed(&state)?, &kind, self.held, &self.tos)
                })
            }
        }
        .map_err(|why| format!("Hatari did not save the state: {why}"))?;
        keep(to, &state)?;
        self.ask("s").await.map(drop)
    }

    /// Bring back a state that `save_state` wrote, on the same machine.
    pub async fn load_state(&mut self, from: &Path) -> Result<(), String> {
        let refused = |why: &dyn Display| format!("{}: {why}", from.display());
        let mut state = fs::read(readable(from)?).map_err(|why| refused(&why))?;
        // Hatari does not look at the checksum, nor whose state it is: it would go on with a
        // machine that never was.
        let (kind, held, tos) = kind(&state).map_err(|why| refused(&why))?;
        let (kind, sum_then) = match kind.split_once(DRIVE) {
            Some((kind, sum)) => (kind.to_owned(), Some(sum.to_owned())),
            None => (kind, None),
        };
        if kind != self.kind {
            let why = format!("is of another machine: {kind}. This one is {}", self.kind);
            return Err(format!("{} {why}", from.display()));
        }
        // Hatari opens the ROM image again, where it was, and does not live without it.
        let image = fs::read(&tos).map_err(|why| {
            refused(&format!(
                "its ROM image is needed: {}: {why}",
                tos.display()
            ))
        })?;
        if !kind.ends_with(&format!("{:08x}", sum(&image))) {
            let why = "is no longer the ROM image it was saved with";
            return Err(refused(&format!("{} {why}", tos.display())));
        }
        match (&self.drive, sum_then) {
            (None, None) => {}
            (Some(drive), Some(then)) => {
                let folder = drive.clone();
                let sum = aside(move |stop| drive::sum(&folder, stop)).await?;
                if format!("{sum:08x}") != then {
                    let why = "the files of the hard drive are no longer those it was saved with";
                    return Err(refused(&why));
                }
                state = unpacked(from).map_err(|why| refused(&why))?;
                drive::named(&mut state, drive).map_err(|why| refused(&why))?;
            }
            (None, Some(_)) => {
                let why = "is of a machine with a hard drive, and this one has none";
                return Err(format!("{} {why}", from.display()));
            }
            (Some(_), None) => {
                let why = "is of a machine with no hard drive, and this one has one";
                return Err(format!("{} {why}", from.display()));
            }
        }
        self.restore(&state, held).await
    }

    /// Have Hatari load a state that was checked, with these buttons down.
    async fn restore(&mut self, state: &[u8], held: u8) -> Result<(), String> {
        fs::write(self.folder.path().join("load"), state)
            .map_err(|why| format!("nothing was loaded: {why}"))?;
        // The state holds what the keyboard chip knows of the buttons, and not what Hatari's window
        // does, which says nothing of a button that is already as it is told: they are to agree.
        for button in [LEFT, RIGHT] {
            if self.window && (self.held ^ held) & button != 0 {
                let mouse = Arc::new(self.mouse().await?);
                push_button(&mouse, button, held & button != 0).await?;
                self.held ^= button;
                self.taken(&mouse).await?;
            }
        }
        self.held = held;
        // It loads when the machine moves, and drops every breakpoint: only a step stops it
        // there.
        let told = self.ask("stateload load\ns").await?;
        if !told.contains("Memory state file restored:") {
            let why = format!("Hatari did not load the state:\n{}", said(&told));
            return Err(self.lost(&why).await);
        }
        Ok(())
    }

    /// A state of the frozen machine as Hatari writes it, to know how it does.
    pub async fn own_state(&mut self) -> Result<Vec<u8>, String> {
        let file = self.cleared("save")?;
        let told = self.ask("statesave save").await?;
        unpacked(&file)
            .map_err(|why| format!("Hatari did not save a state: {why}\n{}", said(&told)))
    }

    /// Check a state that Hatari saved by itself against the session, and have another Hatari load
    /// it first: one that fails there costs this one nothing.
    pub async fn tried_state(&mut self, from: &Path, own: &[u8]) -> Result<Import, String> {
        let refused = |why: String| format!("{}: {why}", from.display());
        if self.drive.is_some() {
            return Err(
                "a state that Hatari saved by itself is taken by a session with no hard \
                        drive"
                    .into(),
            );
        }
        let file = readable(from)?;
        let mut bytes = unpacked(&file).map_err(refused)?;
        let packed = File::open(&file).map_err(|why| refused(why.to_string()))?;
        let packed = GzDecoder::new(packed);
        let comment = packed.header().and_then(|header| header.comment());
        if comment.is_some_and(|comment| comment.starts_with(b"hatari ")) {
            return Err(refused(
                "save_state wrote it, and `load_state` is what takes it".into(),
            ));
        }
        let image = fs::read(&self.tos).map_err(|why| format!("{}: {why}", self.tos.display()))?;
        if !self.kind.ends_with(&format!("{:08x}", sum(&image))) {
            let why = "is no longer the ROM image of the session";
            return Err(format!("{} {why}", self.tos.display()));
        }
        // Hatari looks at these files to know whether the floppies can be written.
        let folder = format!("state-{}", self.marker());
        let folder = self.folder.path().join(folder);
        let floppies = [folder.join("a.st"), folder.join("b.st")];
        fs::create_dir(&folder)
            .and_then(|()| floppies.iter().try_for_each(|file| fs::write(file, "")))
            .map_err(|why| format!("no place for the floppies of the state: {why}"))?;
        let session = state::Session {
            tos: self.tos.as_os_str().as_bytes(),
            image: &image,
            machine: self.machine as usize,
            memory_kib: self.memory_kib,
            own,
        };
        let names = [&floppies[0], &floppies[1]].map(|file| file.as_os_str().as_bytes());
        let taken = state::take(&mut bytes, &session, names).map_err(refused)?;

        let settings = Settings {
            tos: self.tos.clone(),
            floppy: None,
            hard_drive: None,
            program: None,
            machine: self.machine,
            memory_kib: self.memory_kib,
            window: false,
        };
        let untried = |why: String| format!("the state could not be tried: {}", elsewhere(&why));
        let mut other = Hatari::start(&settings).await.map_err(untried)?;
        other.freeze().await.map_err(untried)?;
        let done = match other.restore(&bytes, 0).await {
            Ok(()) => other.run_until(NEVER, 5).await.map(drop),
            failed => failed,
        };
        done.map_err(|why| {
            let why = elsewhere(&why);
            refused(format!("Hatari does not take this state: {why}"))
        })?;
        let _ = other.end().await;
        Ok(Import { bytes, taken })
    }

    /// Load a state that was tried.
    pub async fn import(&mut self, state: Import) -> Result<state::Taken, String> {
        self.restore(&state.bytes, 0).await?;
        Ok(state.taken)
    }

    /// Whether Hatari is gone, and the session with it.
    pub fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    /// What the debugger of the frozen machine answers to one command.
    async fn ask(&mut self, command: &str) -> Result<String, String> {
        let marker = self.marker();
        let from = self.output.end();
        let asked = self.write(&format!("{command}\ne {marker}")).await;
        let told = self.answered(asked, from, marker).await?;
        // The marker is never the same: neither its question, written back, nor its value
        // is part of the answer.
        let (question, value) = (format!("> e {marker}"), format!("#{marker} (dec)"));
        let told = told
            .lines()
            .take_while(|line| *line != question && !line.contains(&value));
        Ok(told.map(|line| format!("{line}\n")).collect())
    }

    async fn answered(&mut self, asked: bool, from: usize, marker: u32) -> Result<String, String> {
        if !asked {
            return Err(self.unasked().await);
        }
        match self.answer(from, marker).await {
            Ok(text) => Ok(text),
            Err(Silence::Ended(status)) => Err(self.fell(status).await),
            Err(Silence::Mute) => Err(self.lost("Hatari does not answer").await),
        }
    }

    /// Why Hatari could not be asked: it may just have ended, and is then told as such.
    async fn unasked(&mut self) -> String {
        match timeout(Duration::from_secs(1), self.child.wait()).await {
            Ok(Ok(status)) => self.fell(status).await,
            _ => self.lost("Hatari does not answer").await,
        }
    }

    /// End a Hatari that can no longer be trusted, and say why.
    async fn lost(&mut self, why: &str) -> String {
        let _ = self.end().await;
        self.last_words().await;
        format!("{why}. {ENDED}{}", self.log())
    }

    /// Write one line to stdin. False when nothing reads it any more.
    async fn write(&mut self, line: &str) -> bool {
        let line = format!("{line}\n");
        self.stdin.write_all(line.as_bytes()).await.is_ok()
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
        let asked = if self.frozen {
            self.write("quit").await
        } else {
            self.send("hatari-debug quit").unwrap_or(false)
        };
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
            // Another signal is a fall of its own, that took its time.
            if status
                .signal()
                .is_some_and(|signal| signal != libc::SIGTERM)
            {
                return Err(self.fell(status).await);
            }
            return Ok((Ended::Terminated, told(status)));
        }
        let _ = self.child.start_kill();
        let status = self.child.wait().await;
        Ok((Ended::Killed, status.map_or_else(|e| e.to_string(), told)))
    }

    /// The end of what Hatari wrote, ready to close a message. The session's folder has a
    /// new name each time: it is taken out.
    fn log(&self) -> String {
        let text = &self.output.kept.lock().unwrap().text;
        let text = text.replace(&*self.folder.path().to_string_lossy(), "<session>");
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        if lines.is_empty() {
            return ". Its log is empty".into();
        }
        let from = lines.len().saturating_sub(SHOWN_LINES);
        format!(". The end of its log:\n{}", lines[from..].join("\n"))
    }
}

impl Output {
    fn add(&self, more: &str) {
        let mut kept = self.kept.lock().unwrap();
        kept.text.push_str(more);
        if kept.text.len() > 2 * KEPT {
            let cut = kept.text.ceil_char_boundary(kept.text.len() - KEPT);
            kept.text.drain(..cut);
            kept.dropped += cut;
        }
    }

    /// Where the next thing written will be.
    fn end(&self) -> usize {
        let kept = self.kept.lock().unwrap();
        kept.dropped + kept.text.len()
    }

    /// All that was written from a point on, unless it is more than what is always kept.
    fn whole(&self, from: usize) -> Option<String> {
        (self.end() - from <= KEPT).then(|| self.since(from))
    }

    fn since(&self, from: usize) -> String {
        let kept = self.kept.lock().unwrap();
        kept.text[from.saturating_sub(kept.dropped)..].into()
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

/// The registers in what the debugger answers to `r`, and to `e pc`. None unless every one
/// is there.
fn registers(told: &str, pc: &str) -> Option<Registers> {
    let words: Vec<&str> = told.split_whitespace().collect();
    let long = |name: String| {
        let at = words.iter().position(|word| *word == name)?;
        hexadecimal(words.get(at + 1)?, 8)
    };
    let sr = words.iter().find_map(|word| word.strip_prefix("SR="))?;
    let pc = pc
        .split_whitespace()
        .find_map(|word| word.strip_prefix('$'))?;
    Some(Registers {
        d: (0..8)
            .map(|n| long(format!("D{n}")))
            .collect::<Option<_>>()?,
        a: (0..8)
            .map(|n| long(format!("A{n}")))
            .collect::<Option<_>>()?,
        pc: hexadecimal(pc, 8)?,
        sr: hexadecimal(sr, 4)?,
    })
}

/// How the debugger writes the value of a marker, to the end of the line: its tail would
/// open the answer to the next command.
fn value(marker: u32) -> String {
    format!("#{marker} (dec), ${marker:x} (hex)\n")
}

/// The first number in what the debugger answers to `e`.
/// A folder that was new or empty, and is so again unless it is `done`.
pub struct Folder<'a> {
    path: &'a Path,
    made: bool,
    kept: Vec<PathBuf>,
}

impl<'a> Folder<'a> {
    pub fn new(path: &'a Path) -> Result<Self, String> {
        let refused = |why| format!("{}: {why}", path.display());
        let made = match fs::create_dir(path) {
            Ok(()) => true,
            Err(why) if why.kind() == ErrorKind::AlreadyExists => false,
            Err(why) => return Err(refused(why)),
        };
        let folder = Folder {
            path,
            made,
            kept: Vec::new(),
        };
        if fs::read_dir(path).map_err(refused)?.next().is_some() {
            return Err(format!("{}: it already holds something", path.display()));
        }
        // One that cannot be written is told now, and not once there is something to keep.
        tempfile::tempfile_in(path).map_err(refused)?;
        Ok(folder)
    }

    pub fn keep(&mut self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let file = self.path.join(name);
        keep(&file, bytes)?;
        self.kept.push(file);
        Ok(())
    }

    pub fn done(mut self) {
        self.kept.clear();
        self.made = false;
    }
}

impl Drop for Folder<'_> {
    fn drop(&mut self) {
        for file in &self.kept {
            let _ = fs::remove_file(file);
        }
        if self.made {
            let _ = fs::remove_dir(self.path);
        }
    }
}

/// The number that X gives a button of the mouse.
fn number(button: u8) -> u8 {
    if button == LEFT { 1 } else { 3 }
}

/// The command of Hatari's debugger that sets the speed.
fn speed(fast: bool) -> &'static str {
    match fast {
        true => "setopt --fast-forward yes",
        false => "setopt --fast-forward no",
    }
}

/// Send a press or a release, and wait until the display has it.
async fn push_button(mouse: &Arc<Mouse>, button: u8, down: bool) -> Result<(), String> {
    let mouse = mouse.clone();
    // It goes on when nobody waits for it any more, and the event is not lost.
    let sent = tokio::task::spawn_blocking(move || mouse.button(number(button), down));
    match timeout(ANSWER, sent).await {
        Ok(Ok(sent)) => sent.map_err(no_window),
        _ => Err("the X display does not answer".into()),
    }
}

/// Wait until Hatari has all that was sent to its window, to read once the machine runs.
async fn arrived(mouse: &Arc<Mouse>) -> Result<(), String> {
    let mouse = mouse.clone();
    let there = tokio::task::spawn_blocking(move || mouse.arrived());
    match timeout(ANSWER, there).await {
        Ok(Ok(there)) => there.map_err(no_window),
        _ => Err("the X display does not answer".into()),
    }
}

fn no_window(why: impl Display) -> String {
    format!("Hatari's window cannot be reached: {why}")
}

/// The mouse packets among the bytes of the keyboard chip: the buttons, then the move.
fn packets(mut bytes: &[u8]) -> impl Iterator<Item = (u8, i32, i32)> {
    std::iter::from_fn(move || {
        loop {
            match bytes {
                [head @ 0xf8..=0xfb, x, y, rest @ ..] => {
                    bytes = rest;
                    return Some((head & 3, i32::from(*x as i8), i32::from(*y as i8)));
                }
                [_, rest @ ..] => bytes = rest,
                [] => return None,
            }
        }
    })
}

/// Refuse a list that is longer than a file may be.
fn fits(list: &str, frame: u16) -> Result<(), String> {
    if list.len() > LISTED {
        return Err(format!(
            "the list takes more than {LISTED} characters by frame {frame}"
        ));
    }
    Ok(())
}

/// Each change that Hatari told of the value at an address: the value, on a line of its own, then
/// the instruction, whose line starts with its address. None when one is not whole.
fn changed(told: &str, address: u32) -> Option<Vec<(u32, u32)>> {
    let sign = format!("  ${address:x} = $");
    let mut lines = told.lines();
    let mut changes = Vec::new();
    while let Some(line) = lines.next() {
        let Some(value) = line.strip_prefix(&sign) else {
            continue;
        };
        // With symbols, the name of an address is on a line before it.
        let by = lines.by_ref().take(2).find_map(|line| {
            let (at, _) = line.split_once(' ')?;
            (at.len() == 8).then(|| u32::from_str_radix(at, 16).ok())?
        })?;
        changes.push((u32::from_str_radix(value, 16).ok()?, by));
    }
    Some(changes)
}

/// The symbols of a file in the form of `nm`, a line each: the address, the type, the name.
/// Hatari would pass over some of what is refused here, and say that the rest is loaded.
fn symbols(
    text: &str,
    [code, data, bss]: [u32; 3],
) -> Result<BTreeMap<u32, (char, String)>, String> {
    let (mut symbols, mut names) = (BTreeMap::new(), HashSet::new());
    for (n, line) in text.lines().enumerate() {
        let refused = |why: &str| format!("line {}: {why}", n + 1);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [address, kind, name] = words[..] else {
            return Err(refused("an address, a type and a name are needed"));
        };
        let address = u32::from_str_radix(address, 16)
            .map_err(|_| refused(&format!("{address:?} is no hexadecimal address")))?;
        let offset = match kind {
            "T" | "t" | "W" | "w" => code,
            "D" | "d" | "R" | "r" => data,
            "B" | "b" => bss,
            "A" | "a" => 0,
            _ => return Err(refused(&format!("{kind:?} is no type that Hatari takes"))),
        };
        let address = address
            .checked_add(offset)
            .filter(|address| *address < 1 << 24)
            .ok_or_else(|| refused("the address is above the 24 bits of the machine's"))?;
        if name.len() > NAME || !name.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(refused(&format!(
                "a name has {NAME} ASCII characters at most"
            )));
        }
        if name.contains(['$', '?', '@', ';']) {
            let why = format!("{name:?} holds one of $ ? @ ; and Hatari would cut it there");
            return Err(refused(&why));
        }
        if !names.insert(name) {
            return Err(refused(&format!("{name:?} is there twice")));
        }
        let kind = kind.chars().next().unwrap();
        if let Some((_, other)) = symbols.insert(address, (kind, name.to_string())) {
            let why = format!("{name:?} has the address of {other:?}, and Hatari keeps one");
            return Err(refused(&why));
        }
    }
    if symbols.is_empty() {
        return Err("it holds no symbol".into());
    }
    Ok(symbols)
}

/// The instructions in a page of a profile, by address, and whether it is the last one. None when
/// it does not hold as many as it says.
fn profiled(told: &str) -> Option<(Vec<Range<u32>>, bool)> {
    let end = told.lines().find_map(|l| l.strip_prefix("Disassembled "))?;
    let (count, last) = match end.strip_prefix("last ") {
        Some(count) => (count, true),
        None => (end, false),
    };
    let count: usize = count.split(' ').next()?.parse().ok()?;
    let page: Vec<_> = told.lines().filter_map(instruction).collect();
    (page.len() == count).then_some((page, last))
}

/// Where the instruction of a line of disassembly is: eight digits, then its words by four, in a
/// column of its own.
fn instruction(line: &str) -> Option<Range<u32>> {
    let (address, rest) = line.split_at_checked(8)?;
    let start = u32::from_str_radix(address, 16).ok()?;
    let words = rest.strip_prefix(' ')?.get(..25)?.split_whitespace();
    let words = words.map(|word| {
        u16::from_str_radix(word, 16)
            .ok()
            .filter(|_| word.len() == 4)
    });
    let words = words.collect::<Option<Vec<_>>>()?.len();
    (words > 0).then(|| start..start + 2 * words as u32)
}

/// The start of what Hatari said, to show in a refusal.
fn excerpt(told: &str) -> String {
    told.lines()
        .take(SHOWN_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The register and the value in a write to the sound chip, as Hatari traces it.
fn sound(line: &str) -> Option<(u8, u8)> {
    let (register, rest) = line.strip_prefix(WRITTEN)?.split_once(" val=")?;
    let byte = |told: &str| u8::from_str_radix(told.strip_prefix("0x")?, 16).ok();
    Some((byte(register)?, byte(rest.split(' ').next()?)?))
}

fn decimal(told: &str) -> Option<u64> {
    let digits = told
        .split_whitespace()
        .find_map(|word| word.strip_prefix('#'))?;
    digits.parse().ok()
}

fn hexadecimal(digits: &str, width: usize) -> Option<String> {
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(format!("0x{value:0width$x}"))
}

async fn collect(mut reader: pipe::Receiver, output: Arc<Output>) {
    let mut bytes = [0; 4096];
    while let Ok(n @ 1..) = reader.read(&mut bytes).await {
        output.add(&String::from_utf8_lossy(&bytes[..n]));
        output.more.notify_one();
    }
}

/// The version `exe` gives of itself, if it is recent enough.
async fn version(exe: &OsStr) -> Result<String, String> {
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

/// Where a ROM image goes: its header says it, eight bytes in. None when that is not a place
/// an ST has for its ROM.
fn rom(image: &[u8]) -> Option<Range<u64>> {
    let start = image
        .get(8..12)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    start
        .filter(|start| [0xe0_0000, 0xfc_0000].contains(start))
        .map(|start| u64::from(start)..u64::from(start) + image.len() as u64)
}

/// Refuse a file that is already there, before anything is done for it.
pub fn free(file: &Path) -> Result<(), String> {
    match fs::symlink_metadata(file) {
        Ok(_) => Err(format!(
            "{}: it is already there, and is not written over",
            file.display()
        )),
        Err(_) => Ok(()),
    }
}

/// Refuse a new file that could not be written, before the work it is to hold.
pub fn writable(file: &Path) -> Result<(), String> {
    free(file)?;
    let folder = file.parent().filter(|folder| *folder != Path::new(""));
    tempfile::tempfile_in(folder.unwrap_or(Path::new(".")))
        .map(drop)
        .map_err(|why| format!("{}: not written: {why}", file.display()))
}

/// Write a file the agent named: never over one that came meanwhile, and whole or not at all.
pub fn keep(file: &Path, bytes: &[u8]) -> Result<(), String> {
    let refused = |why| format!("{}: not written: {why}", file.display());
    let mut kept = File::create_new(file).map_err(refused)?;
    kept.write_all(bytes).map_err(|why| {
        let _ = fs::remove_file(file);
        refused(why)
    })
}

/// What Hatari has against a command: its warnings and its errors.
fn said(told: &str) -> String {
    let said = |line: &&str| line.starts_with("WARN") || line.starts_with("ERROR");
    told.lines().filter(said).collect::<Vec<_>>().join("\n")
}

fn sum(image: &[u8]) -> u32 {
    let mut sum = Crc::new();
    sum.update(image);
    sum.sum()
}

/// The state Hatari wrote, a gzip file, with the machine it is of and the path of its ROM
/// image in the comment of its header, which Hatari passes over. The buttons of the mouse that are
/// down in it are there too, when one is.
fn marked(mut state: Vec<u8>, kind: &str, held: u8, tos: &Path) -> Result<Vec<u8>, String> {
    // The header, with nothing optional in it: ten bytes, the fourth of which says so.
    if !state.starts_with(&[0x1f, 0x8b, 8, 0]) || state.len() < 10 {
        return Err("its file is not of the form expected".into());
    }
    state[3] = 0x10;
    let held = match held {
        0 => String::new(),
        held => format!("{BUTTONS}{held}"),
    };
    let comment = [
        kind.as_bytes(),
        held.as_bytes(),
        b"\n",
        tos.as_os_str().as_bytes(),
        b"\0",
    ]
    .concat();
    state.splice(10..10, comment);
    self::kind(&state)?;
    Ok(state)
}

/// The machine a state is of, the buttons that are down in it and the path of its ROM image, once
/// the whole of it is checked against its checksum.
fn kind(state: &[u8]) -> Result<(String, u8, PathBuf), String> {
    let mut whole = GzDecoder::new(state);
    let read = io::copy(&mut whole, &mut io::sink());
    let kind = whole.header().and_then(|header| header.comment());
    let parts = kind
        .filter(|kind| kind.starts_with(b"hatari "))
        .and_then(|kind| Some(kind.split_at(kind.iter().position(|b| *b == b'\n')?)));
    let Some((kind, tos)) = parts else {
        return Err("it is not a state that save_state wrote: \
                    `import_state` takes one that Hatari saved by itself"
            .into());
    };
    read.map_err(|why| format!("it is damaged: {why}"))?;
    let tos = PathBuf::from(OsStr::from_bytes(&tos[1..]));
    let kind = String::from_utf8_lossy(kind);
    let (kind, held) = match kind.split_once(BUTTONS) {
        Some((kind, held)) => (kind, held.parse().map_err(|_| "it is damaged")?),
        None => (&*kind, 0),
    };
    Ok((kind.into(), held, tos))
}

/// Do a work on files while the server still hears its client. Dropped, it has the work stop.
async fn aside<T: Send + 'static>(
    work: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let stop = Stop(Arc::default());
    let told = stop.0.clone();
    let done = tokio::task::spawn_blocking(move || work(&told)).await;
    done.map_err(|why| why.to_string())?
}

/// A state as Hatari writes it, a gzip file.
fn packed(state: &[u8]) -> Result<Vec<u8>, String> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
    io::Write::write_all(&mut packed, state)
        .and_then(|()| packed.finish())
        .map_err(|why| why.to_string())
}

/// The bytes of a state, out of the gzip file that Hatari writes, once they are checked against
/// their checksum.
fn unpacked(file: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(file).map_err(|why| why.to_string())?;
    let mut bytes = Vec::new();
    let read = io::Read::take(GzDecoder::new(io::BufReader::new(file)), LARGEST + 1);
    let read = io::Read::read_to_end(&mut { read }, &mut bytes);
    read.map_err(|why| format!("it is no state of Hatari, or is damaged: {why}"))?;
    if bytes.len() as u64 > LARGEST {
        return Err("it is too large for a state of these machines".into());
    }
    Ok(bytes)
}

/// The absolute path of a file that is there and can be read.
pub fn readable(file: &Path) -> Result<PathBuf, String> {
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
    let to = folder.join(from.file_name().unwrap());
    fs::create_dir(to.parent().unwrap())
        .and_then(|()| fs::copy(&from, &to))
        .map_err(|why| format!("{}: not copied: {why}", floppy.display()))?;
    Ok(to)
}

/// Whether a process has this file open.
fn has_open(pid: u32, file: &Path) -> bool {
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

/// A path that still holds once Hatari has changed folder. A bare name is looked up in
/// $PATH, and stays as it is.
fn from_here(file: &Path) -> PathBuf {
    if file.components().count() > 1 || file.starts_with(".") {
        path::absolute(file).unwrap_or_else(|_| file.into())
    } else {
        file.into()
    }
}

fn path_from_here() -> OsString {
    let path = env::var_os("PATH").unwrap_or_default();
    let here = env::current_dir().unwrap_or_default();
    env::join_paths(env::split_paths(&path).map(|entry| here.join(entry))).unwrap_or(path)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// For a test that opens a window, for as long as it lasts: another window that opens over it
    /// takes the pointer from it, and Hatari has the machine's mouse move.
    static DISPLAY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn started() -> Hatari {
        let settings = Settings {
            tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
            floppy: None,
            hard_drive: None,
            program: None,
            machine: Machine::St,
            memory_kib: 1024,
            window: false,
        };
        let hatari = Hatari::start(&settings).await.unwrap();
        // EmuTOS has started its 200 Hz counter.
        sleep(Duration::from_secs(2)).await;
        hatari
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn the_200_hz_counter_stands_still_while_frozen() {
        let mut hatari = started().await;
        let mut seen = Vec::new();
        for _ in 0..2 {
            hatari.freeze().await.unwrap();
            for _ in 0..2 {
                let told = hatari.ask("m $4ba 4").await.unwrap();
                let line = told.lines().find(|line| line.starts_with("000004BA:"));
                seen.push(line.unwrap().to_owned());
                sleep(Duration::from_secs(1)).await;
            }
            hatari.resume().await.unwrap();
            sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(seen[0], seen[1]);
        assert_ne!(seen[1], seen[2]);
        assert_eq!(seen[2], seen[3]);
    }

    /// Put a program at $70000 and let it run.
    async fn run(hatari: &mut Hatari, program: &str) -> Result<(), String> {
        hatari.freeze().await.unwrap();
        for command in [&format!("w $70000 {program}"), "r pc=$70000", "r sr=$2700"] {
            hatari.ask(command).await.unwrap();
        }
        hatari.resume().await
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_processor_that_waits_for_ever_can_be_frozen() {
        let mut hatari = started().await;
        run(&mut hatari, "$4e $72 $27 $00").await.unwrap(); // stop #$2700
        sleep(Duration::from_millis(500)).await;
        hatari.freeze().await.unwrap();
        assert_eq!(hatari.registers().await.unwrap().pc, "0x00070000");
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_processor_that_halts_is_told_with_the_reason() {
        let mut hatari = started().await;
        // movea.l #1,a7; move.w d0,-(a7): a fault, and no stack to tell it on.
        let why = run(&mut hatari, "$2e $7c 0 0 0 1 $3f 0").await.unwrap_err();
        assert!(why.starts_with("Hatari does not answer"), "{why}");
        assert!(why.contains("Halt dialog"), "{why}");
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_run_leaves_no_breakpoint_however_it_ends() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        assert!(hatari.run_until("pc > 0", 5).await.unwrap());
        assert!(!hatari.run_until("pc = 1", 5).await.unwrap());
        hatari.run_until("nonsense = 1", 5).await.unwrap_err();
        let none = "No conditional CPU breakpoints";
        assert!(hatari.ask("b").await.unwrap().contains(none));

        // Dropped on its way, as a cancelled call is.
        let run = hatari.run_until("pc = 1", 60000);
        timeout(Duration::from_millis(300), run).await.unwrap_err();
        assert!(!hatari.frozen);
        hatari.halt().await.unwrap();
        assert!(hatari.ask("b").await.unwrap().contains(none));
        hatari.registers().await.unwrap();
        hatari.resume().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_run_that_ends_as_it_is_cancelled_leaves_nothing_behind() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        let run = hatari.run_until("pc = 1", 100);
        timeout(Duration::from_millis(20), run).await.unwrap_err();
        // The limit is reached, and what Hatari wrote of it is not read yet.
        std::thread::sleep(Duration::from_millis(500));
        hatari.halt().await.unwrap();
        hatari.resume().await.unwrap();
        sleep(Duration::from_millis(500)).await;
        // It still runs: its fifo is read.
        let (marker, from) = (hatari.marker(), hatari.output.end());
        hatari.send(&format!("hatari-debug e {marker}")).unwrap();
        assert!(hatari.answer(from, marker).await.is_ok());
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_run_at_full_speed_is_the_same_and_never_sleeps() {
        async fn frame(hatari: &mut Hatari) -> u64 {
            decimal(&hatari.tell("hatari-debug e VBL").await.unwrap()).unwrap()
        }
        /// How long Hatari has used a processor or waited for one, and so did not sleep: at its
        /// own speed it sleeps through most of a frame, and never at full speed, however busy
        /// the computer is.
        fn awake(hatari: &Hatari) -> Duration {
            let told = format!("/proc/{}/schedstat", hatari.child.id().unwrap());
            let told = fs::read_to_string(told).unwrap();
            let spent = told.split_whitespace().take(2);
            Duration::from_nanos(spent.map(|one| one.parse::<u64>().unwrap()).sum())
        }
        async fn slowly(hatari: &mut Hatari, frames: u64) {
            let last = hatari.frame().await.unwrap() + frames - 1;
            hatari.ask("setopt --fast-forward no").await.unwrap();
            hatari.ask(&format!("b VBL > {last} :once")).await.unwrap();
            let from = hatari.output.end();
            assert!(hatari.write("c").await);
            assert!(hatari.written(from, &[MATCHED]).await.is_ok());
            // Its debugger goes on writing as it opens: all of it is before this answer.
            let (marker, from) = (hatari.marker(), hatari.output.end());
            assert!(hatari.write(&format!("e {marker}")).await);
            assert!(hatari.answer(from, marker).await.is_ok());
        }
        let mut hatari = started().await;
        // Each frame shows another colour.
        let program = "$21 $fc $00 $07 $00 $30 $00 $70 $46 $fc $23 $00 $60 $fe";
        hatari.freeze().await.unwrap();
        hatari
            .ask("w $70030 $52 $40 $31 $c0 $82 $40 $4e $73")
            .await
            .unwrap();
        hatari.resume().await.unwrap();
        run(&mut hatari, program).await.unwrap();
        hatari.freeze().await.unwrap();
        let folder = tempfile::tempdir().unwrap();
        let state = folder.path().join("a.sav");
        hatari.save_state(&state).await.unwrap();
        let mut seen = Vec::new();
        for at_its_own in [true, false] {
            hatari.load_state(&state).await.unwrap();
            let begun = std::time::Instant::now();
            let before = awake(&hatari);
            if at_its_own {
                // By parts: a busy computer can take longer than an answer may.
                for _ in 0..5 {
                    slowly(&mut hatari, 100).await;
                }
            } else {
                hatari.run_until("pc = 1", 500).await.unwrap();
            }
            let (took, awake) = (begun.elapsed(), awake(&hatari) - before);
            if !at_its_own {
                assert!(awake * 2 > took, "awake for {awake:?} of {took:?}");
            }
            let mut pictures = Vec::new();
            if at_its_own {
                slowly(&mut hatari, 1).await;
                for _ in 0..20 {
                    let base = hatari.base().await.unwrap();
                    slowly(&mut hatari, 1).await;
                    pictures.push(hatari.shown(base).await.unwrap());
                }
            } else {
                let kept = hatari.capture_frames(20).await.unwrap();
                pictures.extend(kept.into_iter().map(|one| one.png));
            }
            assert_eq!(pictures.len(), 20);
            let ram = hatari.read_memory(0, 1 << 20).await.unwrap();
            let registers = serde_json::to_string(&hatari.registers().await.unwrap()).unwrap();
            seen.push((pictures, ram, registers));
        }
        assert!(seen[0].0 == seen[1].0, "the pictures differ");
        assert!(seen[0].1 == seen[1].1, "the memory differs");
        assert_eq!(seen[0].2, seen[1].2);

        // Resumed, it is at its own speed again, until it is told otherwise.
        hatari.resume().await.unwrap();
        for fast in [false, true, false] {
            hatari.fast_forward(fast).await.unwrap();
            let (begun, before) = (std::time::Instant::now(), awake(&hatari));
            let first = frame(&mut hatari).await;
            sleep(Duration::from_secs(1)).await;
            let made = frame(&mut hatari).await - first;
            let (took, awake) = (begun.elapsed(), awake(&hatari) - before);
            assert!(made > 0, "{fast}: no frame in {took:?}");
            if fast {
                assert!(awake * 2 > took, "awake for {awake:?} of {took:?}");
            } else {
                // 60 in a second, or fewer on a busy computer.
                let most = took.as_secs_f64() * 70.0;
                assert!((made as f64) < most, "{made} frames in {took:?}");
            }
        }
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_machine_reset_during_a_run_is_told() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        let fifo = hatari.fifo.clone();
        let reset = tokio::spawn(async move {
            sleep(Duration::from_millis(500)).await;
            fs::write(fifo, "hatari-shortcut warmreset\n").unwrap();
        });
        let why = hatari.run_until("pc = 1", 5000).await.unwrap_err();
        assert!(why.starts_with("the machine was reset"), "{why}");
        reset.await.unwrap();
        hatari.registers().await.unwrap();
    }

    /// The registers, one `address value` a line.
    async fn hardware(hatari: &mut Hatari) -> Vec<String> {
        let read = hatari.hardware().await.unwrap().registers;
        read.iter()
            .map(|r| format!("{} {}", &r.address[4..], r.value))
            .collect()
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn the_hardware_is_what_the_machine_set_and_not_what_it_read_last() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        let before = hardware(&mut hatari).await;
        assert_eq!(hardware(&mut hatari).await, before);
        let video = hatari.ask("info video").await.unwrap();
        let base = u32::from_str_radix(
            video
                .split("Video base   : 0x")
                .nth(1)
                .unwrap()
                .split('\n')
                .next()
                .unwrap(),
            16,
        )
        .unwrap();
        for (address, value) in [("ff8201", base >> 16), ("ff8203", base >> 8 & 0xff)] {
            assert!(
                before.contains(&format!("{address} 0x{value:02x}")),
                "{before:?}"
            );
        }
        // EmuTOS runs its 200 Hz timer: 2457600 / 64 / 192.
        for line in ["fffa1d 0x51", "fffa23 0xc0"] {
            assert!(before.contains(&line.into()), "{before:?}");
        }

        // The machine sets registers, then reads each one back, and loops. What it read is
        // at $71000 on.
        let set: [(u32, u32); 11] = [
            (0xffff8201, 0x07),
            (0xffff8203, 0x80),
            (0xffff820a, 0x02),
            (0xffff8260, 0x01),
            (0xfffffa07, 0x20),
            (0xfffffa13, 0x20),
            (0xfffffa1f, 0x7b),
            (0xfffffa19, 0x07),
            (0xfffffa17, 0x47),
            (0xfffffa1d, 0xff),
            (0xfffffa15, 0x00),
        ];
        let mut program: Vec<u8> = Vec::new();
        let mut line = |words: &[u32]| {
            for word in words {
                program.extend((*word as u16).to_be_bytes());
            }
        };
        // move.w #$0635,$ffff8242.l; then move.w $ffff8242.l,$71100.l
        line(&[0x33fc, 0x0635, 0xffff, 0x8242]);
        line(&[0x33f9, 0xffff, 0x8242, 0x0007, 0x1100]);
        // move.b #value,address.l
        for (address, value) in set {
            line(&[0x13fc, value, address >> 16, address]);
        }
        // move.b address.l,$71000+n.l, a while later for the timer to have counted.
        line(&[0x303c, 0x7fff, 0x51c8, 0xfffe]);
        for (n, (address, _)) in set.iter().enumerate() {
            line(&[0x13f9, address >> 16, *address, 0x0007, 0x1000 + n as u32]);
        }
        line(&[0x60fe]);
        hatari.write_memory(0x70000, &program).await.unwrap();
        for command in ["r pc=$70000", "r sr=$2700"] {
            hatari.ask(command).await.unwrap();
        }
        let end = 0x70000 + program.len() - 2;
        assert!(
            hatari
                .run_until(&format!("pc = ${end:x}"), 50)
                .await
                .unwrap()
        );

        let after = hardware(&mut hatari).await;
        let told = |address: u32| {
            let start = format!("{:06x} 0x", address & 0xff_ffff);
            let line = after.iter().find_map(|line| line.strip_prefix(&start));
            u32::from_str_radix(line.unwrap(), 16).unwrap()
        };
        let read = hatari.read_memory(0x71000, set.len()).await.unwrap();
        for ((address, value), read) in set.into_iter().zip(read) {
            // The vector has five bits, and timers C and D three each.
            let has = match address {
                0xfffffa17 => 0xf8,
                0xfffffa1d => 0x77,
                _ => 0xff,
            };
            assert_eq!(told(address), value & has, "{address:x}");
            // The timer counts; the synchronisation and the resolution have two bits.
            match address {
                0xfffffa1f => assert_ne!(u32::from(read), value),
                0xffff820a | 0xffff8260 => assert_eq!(u32::from(read) & 3, value),
                _ => assert_eq!(u32::from(read) & has, value & has, "{address:x}"),
            }
        }
        assert_eq!(told(0xffff8242), 0x635);
        // A timer A that ran out, held off by the processor, is pending.
        assert!(hatari.run_until("pc = 1", 50).await.is_ok_and(|met| !met));
        let after = hardware(&mut hatari).await;
        assert!(after.contains(&"fffa0b 0x20".into()), "{after:?}");
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn the_screen_is_the_one_the_program_set() {
        let folder = tempfile::tempdir().unwrap();
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        // The first sixteen pixels are the sixteen colours in order, and the last one is 15.
        let mut frame = vec![0; screen::FRAME];
        frame[..8].copy_from_slice(&[0x55, 0x55, 0x33, 0x33, 0x0f, 0x0f, 0x00, 0xff]);
        for plane in 0..4 {
            frame[screen::FRAME - 1 - 2 * plane] = 1;
        }
        hatari.write_memory(0x60000, &frame).await.unwrap();
        // move.b #6,$8201.w; move.b #0,$8203.w; move.w #$0123,$8240.w; move.w #$0765,$825e.w
        // move.b #mode,$8260.w; bra.s *
        let program = |mode| {
            format!(
                "$11 $fc $00 $06 $82 $01 $11 $fc $00 $00 $82 $03 $31 $fc $01 $23 $82 $40 \
                 $31 $fc $07 $65 $82 $5e $11 $fc $00 ${mode} $82 $60 $60 $fe"
            )
        };
        hatari.resume().await.unwrap();
        run(&mut hatari, &program(0)).await.unwrap();
        sleep(Duration::from_millis(100)).await;
        hatari.freeze().await.unwrap();
        let png = hatari.capture(&folder.path().join("a.png")).await.unwrap();
        assert_eq!(fs::read(folder.path().join("a.png")).unwrap(), png);
        let again = hatari.capture(&folder.path().join("b.png")).await.unwrap();
        assert_eq!(png, again);
        // After the header, the palette: the first colour and the last.
        assert_eq!(png[41..44], [36, 72, 109]);
        assert_eq!(png[86..89], [255, 218, 182]);
        let mut lines = Vec::new();
        let packed = &png[101..];
        io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(packed), &mut lines).unwrap();
        assert_eq!(lines.len(), 200 * 161);
        assert_eq!(
            lines[..9],
            [0, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]
        );
        assert!(lines[9..200 * 161 - 1].iter().all(|b| *b == 0));
        assert_eq!(lines[200 * 161 - 1], 0x0f);

        hatari.resume().await.unwrap();
        for (mode, name) in [(1, "medium"), (2, "high")] {
            run(&mut hatari, &program(mode)).await.unwrap();
            sleep(Duration::from_millis(100)).await;
            hatari.freeze().await.unwrap();
            let refused = hatari
                .capture(&folder.path().join("c.png"))
                .await
                .unwrap_err();
            assert!(refused.contains(name), "{refused}");
            hatari.resume().await.unwrap();
        }
        assert!(!folder.path().join("c.png").exists());
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn the_machine_reads_the_floppy_that_was_inserted() {
        let folder = tempfile::tempdir().unwrap();
        let image = |name: &str, held: &[u8]| {
            let file = folder.path().join(name);
            fs::write(&file, held).unwrap();
            file
        };
        // The boot sector tells one from the other: the rest of it is a sound one.
        let floppy = |mark: u8| {
            let mut held = vec![0; 720 * 1024];
            held[11..30].copy_from_slice(&[
                0, 2, 2, 1, 0, 2, 112, 0, 0xa0, 5, 0xf9, 5, 0, 9, 0, 2, 0, 0, 0,
            ]);
            held[64] = mark;
            held
        };
        let first = image("first.st", &floppy(0x11));
        let second = image(&format!("the {}.ST", "second".repeat(40)), &floppy(0x22));
        let settings = Settings {
            tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
            floppy: Some(first.clone()),
            hard_drive: None,
            program: None,
            machine: Machine::St,
            memory_kib: 1024,
            window: false,
        };
        let mut hatari = Hatari::start(&settings).await.unwrap();
        sleep(Duration::from_secs(4)).await;
        // XBIOS Floprd: one sector, the first, to $60000; then for ever.
        let program = "w $70000 $3f $3c $00 $01 $42 $67 $42 $67 $3f $3c $00 $01 $42 $67 $42 $a7 \
                       $48 $79 $00 $06 $00 $00 $3f $3c $00 $08 $4e $4e $4f $ef $00 $14 $60 $fe";
        for (inserted, mark) in [(None, 0x11), (Some(&second), 0x22), (Some(&first), 0x11)] {
            for frozen in [false, true] {
                if frozen {
                    hatari.freeze().await.unwrap();
                }
                if let Some(file) = inserted {
                    let tried = hatari.tried(file).await.unwrap();
                    hatari.insert_floppy(&tried).await.unwrap();
                }
                assert_eq!(hatari.frozen, frozen);
                if !frozen {
                    hatari.freeze().await.unwrap();
                }
                for command in ["w $60040 $00", program, "r pc=$70000", "r sr=$2300"] {
                    hatari.ask(command).await.unwrap();
                }
                assert!(hatari.run_until("pc = $70020", 500).await.unwrap());
                assert_eq!(hatari.read_memory(0x60040, 1).await.unwrap(), [mark]);
                hatari.resume().await.unwrap();
            }
        }
        assert_eq!(fs::read(&second).unwrap(), floppy(0x22));
        // Hatari would eject the one that is there, or fall once the machine turns the disk.
        hatari.freeze().await.unwrap();
        for bad in [
            image("tiny.st", &[0; 5120]),
            image("bad.msa", b"none"),
            image("bad.bin", &floppy(0x33)),
        ] {
            let refused = hatari.tried(&bad).await.unwrap_err();
            assert!(
                refused.contains("Hatari does not take this floppy image"),
                "{refused}"
            );
            assert!(!hatari.ended());
        }
        for command in ["w $60040 $00", "r pc=$70000", "r sr=$2300"] {
            hatari.ask(command).await.unwrap();
        }
        assert!(hatari.run_until("pc = $70020", 500).await.unwrap());
        assert_eq!(hatari.read_memory(0x60040, 1).await.unwrap(), [0x11]);
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn the_machine_receives_the_key_and_its_release() {
        let mut hatari = started().await;
        // For ever: once a byte is in from the keyboard ($fffc00, bit 0), keep it at $60000 on.
        let program = "$41 $f9 $00 $06 $00 $00 $08 $38 $00 $00 $fc $00 $67 $f8 \
                       $10 $f8 $fc $02 $60 $f2";
        for fast in [false, true] {
            hatari.fast_forward(fast).await.unwrap();
            hatari.freeze().await.unwrap();
            hatari.write_memory(0x60000, &[0xee; 8]).await.unwrap();
            hatari.resume().await.unwrap();
            run(&mut hatari, program).await.unwrap();
            sleep(Duration::from_millis(200)).await;
            hatari.press_key(0x05, 5).await.unwrap();
            hatari.freeze().await.unwrap();
            let held = hatari.read_memory(0x60000, 3).await.unwrap();
            assert_eq!(held, [0x05, 0x85, 0xee]);
            hatari.resume().await.unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_frozen_machine_has_the_key_at_the_frame_it_is_given_for() {
        let mut hatari = started().await;
        // At 50 Hz, whatever the ROM image is for: move.b #2,$ffff820a; bra *
        run(&mut hatari, "$11 $fc $00 $02 $82 $0a $60 $fe")
            .await
            .unwrap();
        hatari.freeze().await.unwrap();
        // To the start of a frame, and of the first whole one at that rate.
        hatari.run_until(NEVER, 3).await.unwrap();
        for frames in [1, 2, 7, 1, 1, 1, 1, 1, 1, 1, 1, 1] {
            hatari.trace(Some(MOUSE)).await.unwrap();
            let (now, from) = (hatari.frame().await.unwrap(), hatari.output.end());
            hatari.press_key(0x39, frames).await.unwrap();
            assert!(hatari.frozen);
            let frames = u64::from(frames);
            assert_eq!(hatari.frame().await.unwrap(), now + frames + 1);
            // The byte of the release can be still to go.
            hatari.run_until(NEVER, 1).await.unwrap();
            let told = hatari.output.since(from);
            let at = |byte: &str| -> u64 {
                let line = told.lines().find(|line| line.contains(byte)).unwrap();
                let frame = line.split("VBL=").nth(1).unwrap();
                frame.split(' ').next().unwrap().parse().unwrap()
            };
            assert_eq!(at("tsr=0x39") - now, 0);
            assert_eq!(at("tsr=0xb9") - now, frames);
        }
        // At 60 Hz, one frame in nine has no time at which Hatari reads: it is the next one.
        hatari.resume().await.unwrap();
        run(&mut hatari, "$11 $fc $00 $00 $82 $0a $60 $fe")
            .await
            .unwrap();
        hatari.freeze().await.unwrap();
        hatari.run_until(NEVER, 3).await.unwrap();
        let mut made = Vec::new();
        for _ in 0..18 {
            let now = hatari.frame().await.unwrap();
            hatari.give("hatari-debug e 0").await.unwrap();
            made.push(hatari.frame().await.unwrap() - now);
        }
        assert_eq!(
            made.iter().filter(|made| **made == 2).count(),
            2,
            "{made:?}"
        );
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS and a display"]
    async fn a_program_that_reads_the_mouse_itself_follows_it() {
        let _alone = DISPLAY.lock().await;
        let settings = Settings {
            tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
            floppy: None,
            hard_drive: None,
            program: None,
            machine: Machine::St,
            memory_kib: 1024,
            window: true,
        };
        let mut hatari = Hatari::start(&settings).await.unwrap();
        sleep(Duration::from_secs(2)).await;
        // For ever: wait for the head of a packet, and add the two bytes that follow to the words
        // at $60000 and $60002.
        let program = "$61 $20 $02 $00 $00 $fc $0c $00 $00 $f8 $66 $f4 \
                       $61 $14 $48 $80 $d1 $79 $00 $06 $00 $00 \
                       $61 $0a $48 $80 $d1 $79 $00 $06 $00 $02 $60 $de \
                       $08 $38 $00 $00 $fc $00 $67 $f8 $10 $38 $fc $02 $4e $75";
        hatari.freeze().await.unwrap();
        hatari
            .write_memory(0x60000, &[0, 160, 0, 100])
            .await
            .unwrap();
        hatari.resume().await.unwrap();
        run(&mut hatari, program).await.unwrap();
        let kept = [0x60000, 0x60002];
        for to in [(0, 0), (319, 199), (1, 198), (160, 100), (161, 100)] {
            hatari.point_mouse(to, kept).await.unwrap();
            assert_eq!(hatari.look(Some(kept)).await.unwrap().2, to);
        }
        // Three widths of the screen, which no window holds, and quickly.
        let from = std::time::Instant::now();
        hatari.move_mouse(-960, 300).await.unwrap();
        assert!(from.elapsed() < Duration::from_millis(1200));
        assert_eq!(hatari.look(Some(kept)).await.unwrap().2, (161 - 960, 400));
        hatari.move_mouse(960, -300).await.unwrap();

        // In medium resolution, two pixels across are one across the screen of the window.
        run(&mut hatari, &format!("$11 $fc $00 $01 $82 $60 {program}"))
            .await
            .unwrap();
        for to in [(639, 199), (161, 100)] {
            hatari.point_mouse(to, kept).await.unwrap();
            assert_eq!(hatari.look(Some(kept)).await.unwrap().2, to);
        }
        run(&mut hatari, &format!("$11 $fc $00 $00 $82 $60 {program}"))
            .await
            .unwrap();

        // A drag: each button is told, and held while the pointer moves.
        for button in [LEFT, RIGHT] {
            hatari.press_button(button, true).await.unwrap();
            let again = hatari.press_button(button, true).await.unwrap_err();
            assert_eq!(again, "the button is already down");
            let mut told = Vec::new();
            let from = hatari.output.end();
            hatari.point_mouse((100, 50), kept).await.unwrap();
            hatari.told_by_mouse(from, &mut told);
            assert!(packets(&told).count() >= 1);
            assert!(packets(&told).all(|(buttons, ..)| buttons == button));
            hatari.press_button(button, false).await.unwrap();
            hatari.point_mouse((161, 100), kept).await.unwrap();
        }
        let from = hatari.output.end();
        hatari.click(LEFT).await.unwrap();
        let mut told = Vec::new();
        hatari.told_by_mouse(from, &mut told);
        let buttons: Vec<u8> = packets(&told).map(|(buttons, ..)| buttons).collect();
        assert_eq!(buttons, [2, 0]);
        hatari.fast_forward(true).await.unwrap();
        for to in [(10, 20), (161, 100)] {
            hatari.point_mouse(to, kept).await.unwrap();
            let from = hatari.output.end();
            hatari.click(LEFT).await.unwrap();
            // No longer than at its own speed.
            let told = hatari.output.since(from);
            let frame = |head: &str| -> u64 {
                let line = told.lines().find(|line| line.contains(head)).unwrap();
                let frame = line.split("VBL=").nth(1).unwrap();
                frame.split(' ').next().unwrap().parse().unwrap()
            };
            let held = frame("tx tsr=0xf8") - frame("tx tsr=0xfa");
            assert!((5..=15).contains(&held), "held for {held} frames");
        }
        hatari.fast_forward(false).await.unwrap();
        let refused = hatari.point_mouse((320, 0), kept).await.unwrap_err();
        assert!(refused.contains("320, 0 is not on the screen"), "{refused}");
        // A program that does nothing of it.
        run(&mut hatari, "$60 $fe").await.unwrap();
        let refused = hatari.point_mouse((5, 5), kept).await.unwrap_err();
        assert_eq!(refused, "the pointer is at 161, 100, and not at 5, 5");
        // One that has the mouse told in another way: $12 to the keyboard chip disables it.
        run(&mut hatari, "$11 $fc $00 $12 $fc $02 $60 $fe")
            .await
            .unwrap();
        sleep(Duration::from_millis(200)).await;
        let refused = hatari.move_mouse(5, 5).await.unwrap_err();
        assert!(
            refused.starts_with("the machine was told of a move of 0, 0"),
            "{refused}"
        );
        assert!(!hatari.frozen);
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS and a display"]
    async fn a_loaded_state_has_the_buttons_that_were_down_in_it() {
        let _alone = DISPLAY.lock().await;
        let settings = Settings {
            tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
            floppy: None,
            hard_drive: None,
            program: None,
            machine: Machine::St,
            memory_kib: 1024,
            window: true,
        };
        let folder = tempfile::tempdir().unwrap();
        let (up, down) = (folder.path().join("up"), folder.path().join("down"));
        let mut hatari = Hatari::start(&settings).await.unwrap();
        sleep(Duration::from_secs(4)).await;
        hatari.freeze().await.unwrap();
        hatari.save_state(&up).await.unwrap();
        hatari.press_button(LEFT, true).await.unwrap();
        hatari.save_state(&down).await.unwrap();
        // From one with the button up, it is pressed each time, and told each time.
        for _ in 0..2 {
            hatari.load_state(&up).await.unwrap();
            hatari.press_button(LEFT, true).await.unwrap();
        }
        hatari.load_state(&up).await.unwrap();
        // From one with the button down, the drag goes on, in another session too.
        let mut other = Hatari::start(&settings).await.unwrap();
        other.freeze().await.unwrap();
        for hatari in [&mut hatari, &mut other] {
            hatari.load_state(&down).await.unwrap();
            let again = hatari.press_button(LEFT, true).await.unwrap_err();
            assert_eq!(again, "the button is already down");
            let from = hatari.output.end();
            hatari.move_mouse(10, 5).await.unwrap();
            let mut told = Vec::new();
            hatari.told_by_mouse(from, &mut told);
            assert!(packets(&told).count() >= 1);
            assert!(packets(&told).all(|(buttons, ..)| buttons == LEFT));
            hatari.press_button(LEFT, false).await.unwrap();
        }
        // A move that the machine cuts short leaves no trace on.
        let _ = hatari.send("hatari-shortcut coldreset");
        let refused = hatari.move_mouse(10, 5).await.unwrap_err();
        assert!(refused.starts_with("the machine was reset"), "{refused}");
        let from = hatari.output.end();
        hatari.run_until(NEVER, 100).await.unwrap();
        let told = hatari.output.since(from);
        assert!(!told.contains("ikbd acia"), "{told}");
    }

    #[tokio::test]
    async fn a_display_that_does_not_answer_holds_up_nothing_else() {
        let (mouse, display) = crate::mouse::tests::faked();
        let late = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(2));
            drop(display);
        });
        let mouse = Arc::new(mouse);
        let begun = std::time::Instant::now();
        let sent = timeout(Duration::from_millis(100), push_button(&mouse, LEFT, true));
        assert!(sent.await.is_err());
        assert!(begun.elapsed() < Duration::from_secs(1));
        late.join().unwrap();
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS and a display"]
    async fn no_button_is_left_down() {
        let _alone = DISPLAY.lock().await;
        let settings = Settings {
            tos: env::var_os("TOS").expect("$TOS names a ROM image").into(),
            floppy: None,
            hard_drive: None,
            program: None,
            machine: Machine::St,
            memory_kib: 1024,
            window: true,
        };
        let mut hatari = Hatari::start(&settings).await.unwrap();
        sleep(Duration::from_secs(2)).await;
        async fn all_up(hatari: &mut Hatari, what: &str) {
            let from = hatari.output.end();
            hatari.move_mouse(5, 5).await.unwrap();
            let mut told = Vec::new();
            hatari.told_by_mouse(from, &mut told);
            let up = packets(&told).all(|(buttons, ..)| buttons == 0);
            assert!(up, "after {what}: {told:02x?}");
        }
        // For ever: keep each byte of the keyboard chip at $60006.
        let program = "$08 $38 $00 $00 $fc $00 $67 $f8 $13 $f8 $fc $02 $00 $06 $00 $06 $60 $ee";
        // The keyboard chip is told to say nothing of the mouse, and then to do so again.
        run(&mut hatari, &format!("$11 $fc $00 $12 $fc $02 {program}"))
            .await
            .unwrap();
        sleep(Duration::from_millis(200)).await;
        for refused in [
            hatari.click(LEFT).await,
            hatari.press_button(LEFT, true).await,
        ] {
            assert!(
                refused
                    .unwrap_err()
                    .starts_with("the machine was told nothing")
            );
        }
        assert!(hatari.press_button(LEFT, false).await.is_err());
        run(&mut hatari, &format!("$11 $fc $00 $08 $fc $02 {program}"))
            .await
            .unwrap();
        sleep(Duration::from_millis(200)).await;
        all_up(&mut hatari, "a refused press").await;

        // Both are released, though the machine is told of neither.
        for button in [LEFT, RIGHT] {
            hatari.press_button(button, true).await.unwrap();
        }
        run(&mut hatari, &format!("$11 $fc $00 $12 $fc $02 {program}"))
            .await
            .unwrap();
        sleep(Duration::from_millis(200)).await;
        let refused = hatari.release(0).await.unwrap_err();
        assert!(refused.starts_with("the machine was told nothing"));
        assert_eq!(hatari.held, 0);
        run(&mut hatari, &format!("$11 $fc $00 $08 $fc $02 {program}"))
            .await
            .unwrap();
        sleep(Duration::from_millis(200)).await;
        all_up(&mut hatari, "a refused release").await;

        // The debugger opens as the press is told: what a hand does from the window.
        let _ = hatari.send("hatari-debug b ( $60006 ).b = $fa :once");
        sleep(Duration::from_millis(200)).await;
        let refused = hatari.click(LEFT).await.unwrap_err();
        assert!(
            refused.starts_with("the debugger was opened by hand"),
            "{refused}"
        );
        assert!(hatari.frozen);
        hatari.resume().await.unwrap();
        all_up(&mut hatari, "a press seen by hand").await;

        // The display took the press, for all that is known, and is gone before it said so.
        let (mouse, display) = crate::mouse::tests::faked();
        drop(display);
        let refused = hatari.push(&Arc::new(mouse), LEFT, true).await.unwrap_err();
        assert!(refused.starts_with("Hatari's window cannot"), "{refused}");
        assert_eq!(hatari.held, LEFT);
        hatari.press_button(LEFT, false).await.unwrap_err();
        assert_eq!(hatari.held, 0);
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn each_picture_is_kept_once_with_the_frames_it_lasts() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        // Show $60000, have each frame call $70030, and wait for ever.
        let program = "$11 $fc $00 $06 $82 $01 $11 $fc $00 $00 $82 $03 \
                       $21 $fc $00 $07 $00 $30 $00 $70 $41 $f9 $00 $07 $00 $40 \
                       $46 $fc $23 $00 $60 $fe";
        // Each frame takes a colour and sixteen pixels from the list at $70040, and reads the
        // colour: Hatari then gives its unused bits any value.
        let each = "$31 $d8 $82 $40 $33 $d8 $00 $06 $00 $00 $4a $78 $82 $40 $4e $73";
        hatari
            .write_memory(0x60000, &[0; screen::FRAME])
            .await
            .unwrap();
        let list = [[0, 0]; 3]
            .into_iter()
            .chain([[7, 0]; 2])
            .chain([[7, 0xff]; 4])
            .chain([[0, 0]; 9]);
        let list: Vec<u8> = list
            .flat_map(|[colour, pixels]| [0, colour, pixels, pixels])
            .collect();
        hatari.write_memory(0x70040, &list).await.unwrap();
        for command in [
            &format!("w $70000 {program}"),
            &format!("w $70030 {each}"),
            "r pc=$70000",
            "r sr=$2700",
        ] {
            hatari.ask(command).await.unwrap();
        }
        let from = std::time::Instant::now();
        let pictures = hatari.capture_frames(12).await.unwrap();
        println!("12 frames took {:?}", from.elapsed());
        let lasted: Vec<_> = pictures.iter().map(|one| (one.first, one.frames)).collect();
        assert_eq!(lasted, [(1, 3), (4, 2), (6, 4), (10, 3)]);
        let palette = hatari.read_memory(PALETTE, 32).await.unwrap();
        for (picture, colour, pixels) in [(0, 0, 0), (1, 7, 0), (2, 7, 0xff), (3, 0, 0)] {
            let mut frame = vec![0; screen::FRAME];
            frame[..2].fill(pixels);
            let mut palette = palette.clone();
            palette[1] = colour;
            assert!(
                pictures[picture].png == screen::png(&frame, &palette),
                "{picture}"
            );
        }
        assert!(hatari.frozen);
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn a_picture_has_the_colours_it_was_shown_with() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        let program = "$70 $00 $43 $f9 $00 $07 $01 $00 $41 $f9 $00 $07 $00 $60 \
                       $11 $fc $00 $05 $82 $01 $11 $fc $00 $00 $82 $03 \
                       $21 $fc $00 $07 $00 $40 $00 $70 $46 $fc $23 $00 $60 $fe";
        // As each frame starts: note at $70100 where the video chip reads, then take the next
        // screen and a colour from the list at $70060.
        let each = "$12 $f8 $82 $05 $11 $d8 $82 $01 $10 $18 $31 $c0 $82 $40 $4e $73";
        let turns = [[6, 1], [5, 2], [6, 3], [5, 4], [6, 5], [5, 6]];
        hatari
            .write_memory(0x70060, turns.as_flattened())
            .await
            .unwrap();
        for screen in [5u8, 6] {
            let filled = [screen; screen::FRAME];
            hatari
                .write_memory(u32::from(screen) << 16, &filled)
                .await
                .unwrap();
        }
        for command in [
            &format!("w $70000 {program}"),
            &format!("w $70040 {each}"),
            "r pc=$70000",
            "r sr=$2700",
        ] {
            hatari.ask(command).await.unwrap();
        }
        let pictures = hatari.capture_frames(5).await.unwrap();
        let read = hatari.read_memory(0x70100, 5).await.unwrap();
        assert_eq!(read, [5, 6, 5, 6, 5]);
        let palette = hatari.read_memory(PALETTE, 32).await.unwrap();
        assert_eq!(pictures.len(), 5);
        for (n, picture) in pictures.iter().enumerate() {
            let mut palette = palette.clone();
            palette[..2].copy_from_slice(&[0, turns[n][1]]);
            assert!(
                picture.png == screen::png(&[read[n]; screen::FRAME], &palette),
                "{n}"
            );
        }

        // A machine reset during a run is frozen in frame 0, and goes on from there.
        let _ = hatari.send("hatari-shortcut coldreset");
        let refused = hatari.run_until("pc = 1", 50).await.unwrap_err();
        assert!(refused.starts_with("the machine was reset"), "{refused}");
        assert_eq!(hatari.frame().await.unwrap(), 0);
        hatari.capture_frames(3).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "needs a ROM image in $TOS"]
    async fn the_writes_to_the_sound_chip_are_those_of_the_program() {
        let mut hatari = started().await;
        hatari.freeze().await.unwrap();
        // Take the frame's interrupt for $70030, and wait for ever.
        let program = "$41 $f9 $00 $07 $00 $80 $21 $fc $00 $07 $00 $30 $00 $70 \
                       $46 $fc $23 $00 $60 $fe";
        // Each frame: a note from the list at $70080 to register 0, twice, then $38 to register
        // 7 by one long.
        let each = "$11 $fc $00 $00 $88 $00 $11 $d0 $88 $02 $11 $d8 $88 $02 \
                    $21 $fc $07 $00 $38 $00 $88 $00 $4e $73";
        let notes = [0x1c, 0xfe, 0xef, 0xef, 0x0a, 0x00];
        hatari.write_memory(0x70080, &notes).await.unwrap();
        for command in [
            &format!("w $70000 {program}"),
            &format!("w $70030 {each}"),
            "r pc=$70000",
            "r sr=$2700",
        ] {
            hatari.ask(command).await.unwrap();
        }
        let state = hatari.folder.path().join("a.sav");
        hatari.save_state(&state).await.unwrap();
        let first = hatari.capture_sound(5).await.unwrap();
        // The frame that was under way, and so the first note, is before the first whole one.
        let start = notes
            .iter()
            .position(|note| first.starts_with(&format!("1 0 {note:#04x}\n")));
        let start = start.unwrap_or_else(|| panic!("{first}"));
        assert!(start <= 1, "{first}");
        let expected: String = (1..=5)
            .map(|frame| {
                let note = notes[start + frame - 1];
                format!("{frame} 0 {note:#04x}\n{frame} 0 {note:#04x}\n{frame} 7 0x38\n")
            })
            .collect();
        assert_eq!(first, expected);
        assert!(hatari.frozen);

        hatari.load_state(&state).await.unwrap();
        assert_eq!(hatari.capture_sound(5).await.unwrap(), first);
        // No trace is left on.
        let from = hatari.output.end();
        hatari.run_until("pc = 1", 3).await.unwrap();
        assert!(!hatari.output.since(from).contains("ym write"));

        // Each frame resets the chips.
        hatari.ask("w $70030 $4e $70 $4e $73").await.unwrap();
        let refused = hatari.capture_sound(2).await.unwrap_err();
        assert!(
            refused.contains("resets the sound chip in frame 1"),
            "{refused}"
        );
    }
}
