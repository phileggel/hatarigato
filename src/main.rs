mod drive;
mod floppy;
mod hatari;
mod mouse;
mod run;
mod screen;
mod script;
mod state;

use std::collections::BTreeMap;
use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use hatari::{Ended, Folder, Hardware, Hatari, Machine, Registers, Settings, free, keep, writable};

/// What the server holds: the one session, when there is one.
struct Hatarigato {
    session: Mutex<Option<Hatari>>,
    /// Held by the call that is carried out: the others wait for it, and not for the session.
    turn: Mutex<()>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartRequest {
    /// Path of the ROM image (TOS or EmuTOS).
    tos: PathBuf,
    /// Path of a floppy image for drive A. The machine works on a copy: the file is never
    /// changed.
    floppy: Option<PathBuf>,
    /// Path of a folder that the machine has as its hard drive, C. The machine works on a copy: the
    /// folder is never changed. With a floppy too, the machine starts from the floppy. One that
    /// holds only folders named by a letter from C on, hidden files aside, is as many drives. At
    /// most 512 MiB, and a ROM of TOS 1.04 or later. Two files whose names are one in 8 and 3 characters are refused.
    hard_drive: Option<PathBuf>,
    /// Path of a program on that floppy or that hard drive, such as `A:\FOLDER\NAME.PRG` or
    /// `C:\NAME.PRG`: the desktop runs it once the machine has started, with no key and no click.
    /// One that is not there is refused, and so is one of a floppy image whose files cannot be read.
    program: Option<String>,
    /// The machine to emulate. Default: st.
    #[serde(default)]
    machine: Machine,
    /// The size of its memory in KiB, such as 512, 1024, 2048 or 4096. Default: 1024.
    #[serde(default = "one_mib")]
    memory_kib: u32,
    /// Whether Hatari's window is shown. Hidden, no display is needed, and the mouse cannot be
    /// used. Shown, it can be on a virtual display, with nothing on the screen of the user, when
    /// this server was started by `xvfb-run -a hatarigato`. Default: true.
    #[serde(default = "shown")]
    window: bool,
}

/// What is given is no null, which may be a value that the client lost.
fn given<'de, D: Deserializer<'de>>(held: D) -> Result<Option<String>, D::Error> {
    String::deserialize(held).map(Some)
}

fn one_mib() -> u32 {
    1024
}

fn held_for() -> u16 {
    hatari::HELD_FOR
}

fn shown() -> bool {
    true
}

#[derive(Serialize, JsonSchema)]
struct Started {
    /// Hatari's version.
    hatari: String,
    machine: Machine,
    memory_kib: u32,
    window: bool,
}

#[derive(Serialize, JsonSchema)]
struct Stopped {
    ended: Ended,
    /// The exit code, or the signal that ended it.
    status: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadRequest {
    /// The first address, in hexadecimal, such as 0x70000.
    address: String,
    /// How many bytes.
    length: usize,
    /// Path of a new file to keep the bytes in, as they are. They are then not in the answer.
    file: Option<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteRequest {
    /// The first address, in hexadecimal, such as 0x70000.
    address: String,
    /// The bytes, two hexadecimal digits each, with nothing between them, such as 4e71.
    bytes: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RegistersRequest {
    /// Each register to write, by its name, with its value in hexadecimal, such as
    /// {"d0": "0x1", "pc": "0x70000"}.
    values: BTreeMap<String, String>,
}

#[derive(Serialize, JsonSchema)]
struct Memory {
    address: String,
    /// The bytes, two hexadecimal digits each, unless a file keeps them.
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<String>,
    /// How many bytes the file holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    length: Option<usize>,
}

#[derive(Serialize, JsonSchema)]
struct Written {
    address: String,
    /// How many bytes were written, and read back the same.
    length: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SpeedRequest {
    /// Whether it runs as fast as this computer allows.
    on: bool,
}

#[derive(Serialize, JsonSchema)]
struct Speed {
    /// Whether it does, once it runs.
    fast_forward: bool,
    state: State,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunRequest {
    /// A breakpoint condition of Hatari's debugger, such as `pc = $fc0030`,
    /// `( $4ba ).l > 1000 && d0 = 1`, or `( $4ba ).l ! ( $4ba ).l` for a value that changes.
    /// Left out, the machine runs for all the frames.
    #[serde(default, deserialize_with = "given")]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    condition: Option<String>,
    /// How many frames of the machine to run at most, 1 to 65535. An ST shows 50 a second,
    /// 60 or 71 in some modes.
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Ran {
    state: State,
    /// Whether the condition was met. If not, the machine is frozen at the limit.
    met: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StateRequest {
    /// Path of the file.
    file: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeyRequest {
    /// The key's scancode on an ST, in hexadecimal, such as 0x39 for the space bar, 0x1c for
    /// Return, 0x01 for Escape or 0x3b for F1.
    scancode: String,
    /// How many frames to hold it for, 500 at most. Default: 5.
    #[serde(default = "held_for")]
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Pressed {
    scancode: String,
    frames: u16,
    /// How many frames a frozen machine made for it.
    #[schemars(with = "u64", skip_serializing_if = "Option::is_none")]
    #[serde(skip_serializing_if = "Option::is_none")]
    made: Option<u64>,
    state: State,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FloppyRequest {
    /// Path of the floppy image.
    file: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScriptRequest {
    /// The text of the script. Give this or `file`, and not both.
    #[serde(default, deserialize_with = "given")]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    script: Option<String>,
    /// Path of a file that holds the script, read at each call.
    #[serde(default, deserialize_with = "given")]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    /// What the script is given, each a number or a text. It reads them with `...`, in this
    /// order: `local state, frames = ...`.
    #[serde(default)]
    #[schemars(schema_with = "values")]
    values: Vec<serde_json::Value>,
}

fn values(_: &mut SchemaGenerator) -> Schema {
    json_schema!({"type": "array", "items": {"type": ["number", "string"]}})
}

#[derive(Serialize, JsonSchema)]
struct Returned {
    /// What the script returned. An empty table is a list.
    returned: serde_json::Value,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CaptureRequest {
    /// Path of the PNG file.
    file: PathBuf,
}

#[derive(Serialize, JsonSchema)]
struct Kept {
    file: PathBuf,
    state: State,
}

#[derive(Serialize, JsonSchema)]
struct Imported {
    file: PathBuf,
    /// What was found in the file to be as in the session.
    checked: Vec<&'static str>,
    /// How many bytes of the ROM in the file are not those of the ROM image: Hatari changes some
    /// as it reads an image.
    rom_bytes_changed: usize,
    /// The settings of Hatari that the state has now set and that the session had otherwise.
    settings: Vec<state::Setting>,
    /// What the file does not say.
    unchecked: Vec<&'static str>,
    state: State,
}

/// The most frames captured in one call: half a minute, and fifty megabytes at worst.
const CAPTURED: u16 = 1500;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FramesRequest {
    /// Path of the folder: a new one, or an empty one.
    folder: PathBuf,
    /// How many frames of the machine, 1 to 1500. An ST shows 50 a second, 60 in some modes.
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Pictures {
    pictures: Vec<Shown>,
    state: State,
}

#[derive(Serialize, JsonSchema)]
struct Shown {
    /// Its name in the folder.
    file: String,
    /// The frame it starts at. The first whole one is 1.
    first: u16,
    /// How many frames it lasts, among those that were asked.
    frames: u16,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SoundRequest {
    /// Path of the new file.
    file: PathBuf,
    /// How many frames of the machine, 1 to 65535. An ST shows 50 a second, 60 or 71 in some
    /// modes, and Hatari runs them faster.
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Sounds {
    file: PathBuf,
    /// How many writes the file holds.
    writes: usize,
    state: State,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CodeRequest {
    /// Path of the new file.
    file: PathBuf,
    /// The first address of the memory to look at, in hexadecimal, such as 0x70000.
    address: String,
    /// How many bytes of it.
    length: usize,
    /// How many frames of the machine, 1 to 65535. An ST shows 50 a second, 60 or 71 in some
    /// modes, and Hatari runs them faster.
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Code {
    file: PathBuf,
    /// How many ranges the file holds.
    ranges: usize,
    state: State,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SymbolsRequest {
    /// Path of the file.
    file: PathBuf,
    /// Where TOS put the code of the program, in hexadecimal, such as 0x12600, when the
    /// addresses of the file start from 0. Default: 0x0.
    text: Option<String>,
    /// The same for its data.
    data: Option<String>,
    /// The same for its BSS.
    bss: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Loaded {
    file: PathBuf,
    /// How many symbols were loaded: all those of the file.
    symbols: usize,
    state: State,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ChangesRequest {
    /// Path of the new file.
    file: PathBuf,
    /// Where the value is in RAM, in hexadecimal, such as `0x4ba`. Even, but for a size of 1.
    address: String,
    /// How many bytes the value has: 1, 2 or 4.
    size: usize,
    /// How many frames of the machine, 1 to 65535. An ST shows 50 a second, 60 or 71 in some
    /// modes, and Hatari runs them faster.
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Changes {
    file: PathBuf,
    /// How many changes the file holds.
    changes: usize,
    state: State,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CallsRequest {
    /// Path of the new file.
    file: PathBuf,
    /// How many frames of the machine, 1 to 65535. An ST shows 50 a second, 60 or 71 in some
    /// modes, and Hatari runs them faster.
    frames: u16,
}

#[derive(Serialize, JsonSchema)]
struct Calls {
    file: PathBuf,
    /// How many starts of a routine the file holds.
    starts: usize,
    state: State,
}

/// The longest move of the mouse, in pixels: two seconds of it.
const FAR: i32 = 3200;

/// The most frames that a key is held for: the call is not cancelled meanwhile.
const LONG: u16 = 500;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveRequest {
    /// Pixels of the machine's screen to the right, or to the left when negative.
    x: i32,
    /// Pixels down, or up when negative.
    y: i32,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PointRequest {
    /// Pixels from the left of the machine's screen.
    x: i32,
    /// Pixels from its top.
    y: i32,
    /// Where the program keeps x, a signed 16-bit word, in hexadecimal, such as 0x70000.
    x_address: String,
    /// Where it keeps y, in the same way.
    y_address: String,
}

#[derive(Serialize, JsonSchema)]
struct Moved {
    x: i32,
    y: i32,
    /// How many frames a frozen machine made for it.
    #[schemars(with = "u64", skip_serializing_if = "Option::is_none")]
    #[serde(skip_serializing_if = "Option::is_none")]
    made: Option<u64>,
    state: State,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Button {
    Left,
    Right,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Action {
    Click,
    Double,
    Press,
    Release,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ButtonRequest {
    /// Which button.
    button: Button,
    /// What to do with it.
    action: Action,
}

#[derive(Serialize, JsonSchema)]
struct Pushed {
    button: Button,
    action: Action,
    /// How many frames a frozen machine made for it.
    #[schemars(with = "u64", skip_serializing_if = "Option::is_none")]
    #[serde(skip_serializing_if = "Option::is_none")]
    made: Option<u64>,
    state: State,
}

fn address(told: &str) -> Result<u32, String> {
    told.strip_prefix("0x")
        .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|digits| u32::from_str_radix(digits, 16).ok())
        .ok_or_else(|| format!("{told:?} is no address: 0x and hexadecimal digits are needed"))
}

/// The scancode of a key that an ST has.
fn key(told: &str) -> Result<u8, String> {
    address(told)
        .ok()
        .and_then(|code| u8::try_from(code).ok())
        .filter(|code| {
            matches!(code, 0x01..=0x36 | 0x38..=0x44 | 0x47 | 0x48 | 0x4a | 0x4b | 0x4d | 0x4e
                | 0x50 | 0x52 | 0x53 | 0x60..=0x72)
        })
        .ok_or_else(|| format!("{told:?} is no key of an ST: 0x and its scancode are needed"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn bytes(told: &str) -> Result<Vec<u8>, String> {
    let digit = |b: &u8| (*b as char).to_digit(16);
    told.as_bytes()
        .chunks(2)
        .map(|pair| match pair {
            [high, low] => Some((digit(high)? << 4 | digit(low)?) as u8),
            _ => None,
        })
        .collect::<Option<_>>()
        .ok_or_else(|| "the bytes are not pairs of hexadecimal digits".into())
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum State {
    Running,
    Frozen,
}

#[derive(Serialize, JsonSchema)]
struct Now {
    state: State,
}

impl State {
    /// The state of the machine of a session that is up.
    fn of(session: &Option<Hatari>) -> State {
        match session {
            Some(hatari) if hatari.frozen => State::Frozen,
            _ => State::Running,
        }
    }
}

/// Refuse unless a session is up.
async fn up(session: &mut Option<Hatari>) -> Result<(), String> {
    let Some(hatari) = session else {
        return Err("no session is up".into());
    };
    if let Some(why) = hatari.died().await {
        *session = None;
        return Err(why);
    }
    Ok(())
}

/// Refuse unless a session is up, with its machine in the state a tool needs.
async fn expect(session: &mut Option<Hatari>, frozen: bool) -> Result<(), String> {
    up(session).await?;
    match (session.as_ref().unwrap().frozen, frozen) {
        (true, false) => Err("the machine is frozen".into()),
        (false, true) => Err("the machine is running".into()),
        _ => Ok(()),
    }
}

async fn started(request: StartRequest) -> Result<Hatari, String> {
    // Hatari reads 14 and less as MiB.
    if request.memory_kib <= 14 {
        return Err(format!("memory_kib: {} KiB is no size", request.memory_kib));
    }
    let settings = Settings {
        tos: request.tos,
        floppy: request.floppy,
        hard_drive: request.hard_drive,
        program: request.program,
        machine: request.machine,
        memory_kib: request.memory_kib,
        window: request.window,
    };
    Hatari::start(&settings).await
}

async fn run_until(
    hatari: &mut Hatari,
    condition: Option<&str>,
    frames: u16,
    cancelled: &CancellationToken,
) -> Result<bool, String> {
    tokio::select! {
        done = hatari.run_until(condition.unwrap_or(hatari::NEVER), frames) => done,
        // The machine is left as it was found: frozen.
        () = cancelled.cancelled() => hatari.halt().await.and(Err("cancelled".into())),
    }
}

/// Do something with the keys or the mouse, and say how many frames a frozen machine made for it.
async fn played<T>(
    hatari: &mut Hatari,
    done: impl AsyncFnOnce(&mut Hatari) -> Result<T, String>,
) -> Result<(T, Option<u64>), String> {
    if !hatari.frozen {
        return Ok((done(hatari).await?, None));
    }
    let from = hatari.frame().await?;
    let done = done(hatari).await?;
    Ok((done, Some(hatari.frame().await?.saturating_sub(from))))
}

async fn press_key(hatari: &mut Hatari, scancode: &str, frames: u16) -> Result<u8, String> {
    let scancode = key(scancode)?;
    if !(1..=LONG).contains(&frames) {
        return Err(format!("frames: a key is held for 1 to {LONG}"));
    }
    hatari.press_key(scancode, frames).await?;
    Ok(scancode)
}

async fn move_mouse(hatari: &mut Hatari, x: i32, y: i32) -> Result<(), String> {
    if !(-FAR..=FAR).contains(&x) || !(-FAR..=FAR).contains(&y) {
        return Err(format!("a move is of {FAR} pixels at most each way"));
    }
    hatari.move_mouse(x, y).await
}

async fn mouse_button(hatari: &mut Hatari, button: &Button, action: &Action) -> Result<(), String> {
    let button = match button {
        Button::Left => hatari::LEFT,
        Button::Right => hatari::RIGHT,
    };
    match action {
        Action::Double if button != hatari::LEFT => {
            Err("only the left button is clicked twice".into())
        }
        Action::Double => hatari.double_click().await,
        Action::Click => hatari.click(button).await,
        Action::Press => hatari.press_button(button, true).await,
        Action::Release => hatari.press_button(button, false).await,
    }
}

async fn insert_floppy(
    hatari: &mut Hatari,
    file: &Path,
    cancelled: &CancellationToken,
) -> Result<(), String> {
    let tried = tokio::select! {
        tried = hatari.tried(file) => tried?,
        () = cancelled.cancelled() => return Err("cancelled".into()),
    };
    hatari.insert_floppy(&tried).await
}

async fn import_state(
    hatari: &mut Hatari,
    file: &Path,
    cancelled: &CancellationToken,
) -> Result<state::Taken, String> {
    let own = hatari.own_state().await?;
    let tried = tokio::select! {
        tried = hatari.tried_state(file, &own) => tried?,
        () = cancelled.cancelled() => return Err("cancelled".into()),
    };
    hatari.import(tried).await
}

async fn capture_frames(
    hatari: &mut Hatari,
    folder: &Path,
    frames: u16,
    cancelled: &CancellationToken,
) -> Result<Vec<Shown>, String> {
    if !(1..=CAPTURED).contains(&frames) {
        return Err(format!("frames: 1 to {CAPTURED} are captured"));
    }
    let mut folder = Folder::new(folder)?;
    let shown = tokio::select! {
        done = hatari.capture_frames(frames) => done?,
        () = cancelled.cancelled() => return hatari.halt().await.and(Err("cancelled".into())),
    };
    let name = |first: u16| format!("{first:04}.png");
    for one in &shown {
        folder.keep(&name(one.first), &one.png)?;
    }
    folder.done();
    let pictures = shown.iter().map(|one| Shown {
        file: name(one.first),
        first: one.first,
        frames: one.frames,
    });
    Ok(pictures.collect())
}

/// Gives how many writes the file holds.
async fn capture_sound(
    hatari: &mut Hatari,
    file: &Path,
    frames: u16,
    cancelled: &CancellationToken,
) -> Result<usize, String> {
    if frames == 0 {
        return Err("frames: 0 leaves the machine no time to play".into());
    }
    writable(file)?;
    let sounds = tokio::select! {
        done = hatari.capture_sound(frames) => done?,
        () = cancelled.cancelled() => return hatari.halt().await.and(Err("cancelled".into())),
    };
    keep(file, sounds.as_bytes())?;
    Ok(sounds.lines().count())
}

/// Gives how many starts of a routine the file holds.
async fn capture_calls(
    hatari: &mut Hatari,
    file: &Path,
    frames: u16,
    cancelled: &CancellationToken,
) -> Result<usize, String> {
    if frames == 0 {
        return Err("frames: 0 leaves the machine no time to run".into());
    }
    writable(file)?;
    let calls = tokio::select! {
        done = hatari.capture_calls(frames) => done?,
        () = cancelled.cancelled() => return hatari.halt().await.and(Err("cancelled".into())),
    };
    keep(file, calls.as_bytes())?;
    Ok(calls.lines().count())
}

/// Gives how many changes the file holds.
async fn capture_changes(
    hatari: &mut Hatari,
    file: &Path,
    address: u32,
    size: usize,
    frames: u16,
    cancelled: &CancellationToken,
) -> Result<usize, String> {
    if frames == 0 {
        return Err("frames: 0 leaves the machine no time to run".into());
    }
    writable(file)?;
    let changes = tokio::select! {
        done = hatari.capture_changes(address, size, frames) => done?,
        () = cancelled.cancelled() => return hatari.halt().await.and(Err("cancelled".into())),
    };
    keep(file, changes.as_bytes())?;
    Ok(changes.lines().count())
}

/// Gives how many ranges the file holds.
async fn capture_code(
    hatari: &mut Hatari,
    file: &Path,
    address: u32,
    length: usize,
    frames: u16,
    cancelled: &CancellationToken,
) -> Result<usize, String> {
    if frames == 0 {
        return Err("frames: 0 leaves the machine no time to run".into());
    }
    hatari.holds(address, length, false)?;
    writable(file)?;
    let part = address..address + length as u32;
    let ran = tokio::select! {
        done = hatari.capture_code(part, frames) => done?,
        () = cancelled.cancelled() => return hatari.halt().await.and(Err("cancelled".into())),
    };
    let lines = ran
        .iter()
        .map(|one| format!("0x{:08x} 0x{:08x}\n", one.start, one.end));
    keep(file, lines.collect::<String>().as_bytes())?;
    Ok(ran.len())
}

/// An error can be the end of Hatari: no session is left for the next call.
fn over<T>(session: &mut Option<Hatari>, done: Result<T, String>) -> Result<T, String> {
    if done.is_err() && session.as_mut().is_some_and(Hatari::ended) {
        *session = None;
    }
    done
}

#[tool_router]
impl Hatarigato {
    /// Start Hatari and keep it running between calls, until `stop`. One session at a time.
    #[tool]
    async fn start(
        &self,
        Parameters(request): Parameters<StartRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Started>, String> {
        let mut session = self.session.lock().await;
        if let Some(hatari) = session.as_mut() {
            let died = hatari.died().await;
            if let Some(why) = died {
                *session = None;
                return Err(why);
            }
            return Err("a session is already up: stop it first".into());
        }
        let (machine, memory_kib, window) = (request.machine, request.memory_kib, request.window);
        let hatari = tokio::select! {
            started = started(request) => started?,
            // Nobody will be told of this session: none is left.
            () = context.ct.cancelled() => return Err("cancelled".into()),
        };
        let started = Started {
            hatari: hatari.version.clone(),
            machine,
            memory_kib,
            window,
        };
        *session = Some(hatari);
        Ok(Json(started))
    }

    /// End the session, and say how Hatari ended.
    #[tool]
    async fn stop(&self) -> Result<Json<Stopped>, String> {
        let mut session = self.session.lock().await;
        let Some(mut hatari) = session.take() else {
            return Err("no session is up".into());
        };
        if let Some(why) = hatari.died().await {
            return Err(why);
        }
        let (ended, status) = hatari.end().await?;
        Ok(Json(Stopped { ended, status }))
    }

    /// Freeze the running machine between two instructions, so that it can be read.
    #[tool]
    async fn freeze(&self) -> Result<Json<Now>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, false).await?;
        let done = session.as_mut().unwrap().freeze().await;
        over(&mut session, done)?;
        Ok(Json(Now {
            state: State::Frozen,
        }))
    }

    /// Let the frozen machine run again, at its own speed or at the one of `fast_forward`.
    #[tool]
    async fn resume(&self) -> Result<Json<Now>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let done = session.as_mut().unwrap().resume().await;
        over(&mut session, done)?;
        Ok(Json(Now {
            state: State::Running,
        }))
    }

    /// Have the machine run as fast as this computer allows, some ten times faster, such as while
    /// it loads from a floppy, or at its own speed again. It holds until the next call, or the end
    /// of the session. A frozen machine does so once it is resumed. A key and a click are held at
    /// its own speed all the same. `run_until` and the
    /// captures always run it fast.
    #[tool]
    async fn fast_forward(
        &self,
        Parameters(request): Parameters<SpeedRequest>,
    ) -> Result<Json<Speed>, String> {
        let mut session = self.session.lock().await;
        up(&mut session).await?;
        let done = session.as_mut().unwrap().fast_forward(request.on).await;
        over(&mut session, done)?;
        let frozen = session.as_ref().unwrap().frozen;
        Ok(Json(Speed {
            fast_forward: request.on,
            state: if frozen {
                State::Frozen
            } else {
                State::Running
            },
        }))
    }

    /// Let the frozen machine run until a condition is met, or for a number of frames, as fast as
    /// this computer allows: it does the same as at its own speed, in less time, a boot and a load
    /// from a floppy too. It is frozen again there, and no breakpoint is left.
    #[tool]
    async fn run_until(
        &self,
        Parameters(request): Parameters<RunRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Ran>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = run_until(
            hatari,
            request.condition.as_deref(),
            request.frames,
            &context.ct,
        )
        .await;
        let met = over(&mut session, done)?;
        Ok(Json(Ran {
            state: State::Frozen,
            met,
        }))
    }

    /// Press a key, hold it for so many frames, and release it. A running machine has it at a
    /// moment that the clock of this computer sets, and for a few frames more.
    ///
    /// A frozen one has it exactly, and the same each time from the same saved state: pressed in
    /// the frame that it goes on with, released so many `frames` later, and frozen again at the end
    /// of that one. `made` says how many frames that was: `frames` + 1, or one or two more where
    /// Hatari, which reads its input every 18.7 ms, does not in a frame: some at 60 and at 71 Hz,
    /// and one that was frozen in its middle. For a later frame, `run_until` comes first.
    #[tool]
    async fn press_key(
        &self,
        Parameters(request): Parameters<KeyRequest>,
    ) -> Result<Json<Pressed>, String> {
        let mut session = self.session.lock().await;
        up(&mut session).await?;
        let hatari = session.as_mut().unwrap();
        let done = played(hatari, async |hatari| {
            press_key(hatari, &request.scancode, request.frames).await
        })
        .await;
        let (scancode, made) = over(&mut session, done)?;
        Ok(Json(Pressed {
            scancode: format!("{scancode:#04x}"),
            frames: request.frames,
            made,
            state: State::of(&session),
        }))
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and keep each
    /// picture its low-resolution screen shows as an exact PNG in a folder. One that stays is
    /// kept once, with how long it lasts; a change of palette makes a new one. The colours are
    /// those at the end of a frame: a change of them down the screen is not seen. Leaves the
    /// machine frozen, also when cancelled, and then keeps nothing.
    #[tool]
    async fn capture_frames(
        &self,
        Parameters(request): Parameters<FramesRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Pictures>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = capture_frames(hatari, &request.folder, request.frames, &context.ct).await;
        Ok(Json(Pictures {
            pictures: over(&mut session, done)?,
            state: State::Frozen,
        }))
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and keep each value
    /// written to a register of its sound chip, the YM2149, in a new file. A write is a line,
    /// in the order they came: the frame, where the first whole one is 1, the register, 0 to 15,
    /// and the value, such as `12 7 0x38`. Registers 0 to 13 make the sound; 14 and 15 are ports,
    /// which the floppy drive and the printer use. A file that is already there is refused, and
    /// so is one above 16 MiB. Leaves the machine frozen, also when cancelled, and then keeps
    /// nothing.
    #[tool]
    async fn capture_sound(
        &self,
        Parameters(request): Parameters<SoundRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Sounds>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = capture_sound(hatari, &request.file, request.frames, &context.ct).await;
        Ok(Json(Sounds {
            writes: over(&mut session, done)?,
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and keep in a new
    /// file which code ran in a part of its memory: what is not there did not run in that time.
    /// Not on a TT or a Falcon.
    /// A line is a range that was executed whole, by address: its start, and the first address
    /// after its end, such as `0x00070000 0x0007000a`. An instruction is as long as it is once
    /// the machine is frozen: code that was written over since can be told a few bytes longer or
    /// shorter. A file that is already there is refused. Leaves the machine frozen, also when
    /// cancelled, and then keeps nothing.
    #[tool]
    async fn capture_code(
        &self,
        Parameters(request): Parameters<CodeRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Code>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let address = address(&request.address)?;
        let (file, length, frames) = (&request.file, request.length, request.frames);
        let hatari = session.as_mut().unwrap();
        let done = capture_code(hatari, file, address, length, frames, &context.ct).await;
        Ok(Json(Code {
            ranges: over(&mut session, done)?,
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Load the names of a program's routines and data into the frozen machine's debugger, in
    /// place of those before. The file is text, as `nm` writes it, a line each: the address in
    /// hexadecimal, the type, `T` for code, `D` for data or `B` for BSS, and the name, such as
    /// `1a4 T play_music`. A program that TOS loaded needs where TOS put it, or each name is at
    /// a wrong address. A file with a line that Hatari would pass over, a name or an address
    /// that is there twice is refused, and the names before stay. A condition of `run_until`
    /// can then use a name, as in `pc = play_music`, and `capture_calls` tells them.
    #[tool]
    async fn load_symbols(
        &self,
        Parameters(request): Parameters<SymbolsRequest>,
    ) -> Result<Json<Loaded>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let mut offsets = [0; 3];
        let told = [&request.text, &request.data, &request.bss];
        for (offset, told) in offsets.iter_mut().zip(told) {
            *offset = told.as_deref().map_or(Ok(0), address)?;
        }
        let hatari = session.as_mut().unwrap();
        let done = hatari.load_symbols(&request.file, offsets).await;
        Ok(Json(Loaded {
            symbols: over(&mut session, done)?,
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and keep in a new
    /// file each start of a routine that `load_symbols` gave a name, in order. A line is the frame,
    /// where the first whole one is 1, and the name, such as `12 play_music`. A routine starts when
    /// its first instruction runs, by a call, by a jump, by an interrupt or by a loop back to it. A
    /// file that is already there is refused, and so are one above 16 MiB and a frame with more
    /// starts than can be followed, or with a name at a `STOP` instruction where the processor
    /// waits. Leaves the machine frozen, also when cancelled, and then keeps nothing.
    #[tool]
    async fn capture_calls(
        &self,
        Parameters(request): Parameters<CallsRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Calls>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = capture_calls(hatari, &request.file, request.frames, &context.ct).await;
        Ok(Json(Calls {
            starts: over(&mut session, done)?,
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Run the frozen machine to its next frame, then for so many whole ones, and keep in a new
    /// file each change of a value in RAM, in order: which code changes it, and when. A line is the
    /// frame, where the first whole one is 1, the address of the instruction, the value before and
    /// the value after, such as `12 0x00070006 0x0001 0x0002`. With names from `load_symbols`, the
    /// last one at or before that address follows, with the distance: `play_music+0x6`.
    ///
    /// The instruction is the last that ran before the change was seen. Three changes are not its
    /// own: one by the blitter, one by a drive, and one by an interrupt that puts its return on a
    /// stack that holds the value. A write that leaves the value as it was is not seen, and an
    /// instruction that changes it twice is one line. A file that is already there is refused, and
    /// so are one above 16 MiB and a frame with more changes than can be followed. Leaves the
    /// machine frozen, also when cancelled, and then keeps nothing.
    #[tool]
    async fn capture_changes(
        &self,
        Parameters(request): Parameters<ChangesRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Changes>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let (file, at) = (&request.file, address(&request.address)?);
        let done =
            capture_changes(hatari, file, at, request.size, request.frames, &context.ct).await;
        Ok(Json(Changes {
            changes: over(&mut session, done)?,
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Move the mouse by so many pixels, smoothly, and check that the machine was told of all of
    /// it. Each program makes its own position of it: to go to a position, use `point_mouse`. The
    /// session needs its window.
    ///
    /// A frozen machine makes a frame for each step, of 32 pixels at most, and is frozen again once
    /// it was told of all: the same each time from the same state. `made` says how many frames.
    #[tool]
    async fn move_mouse(
        &self,
        Parameters(request): Parameters<MoveRequest>,
    ) -> Result<Json<Moved>, String> {
        let mut session = self.session.lock().await;
        up(&mut session).await?;
        let (x, y) = (request.x, request.y);
        let hatari = session.as_mut().unwrap();
        let done = played(hatari, async |hatari| move_mouse(hatari, x, y).await).await;
        let ((), made) = over(&mut session, done)?;
        Ok(Json(Moved {
            x,
            y,
            made,
            state: State::of(&session),
        }))
    }

    /// Move the mouse until the program has its pointer at a position, read where the program
    /// keeps it. An error when it does not get there. The session needs its window. A frozen
    /// machine makes the frames that it takes, as `made` says, and is frozen again: the same each
    /// time from the same state.
    #[tool]
    async fn point_mouse(
        &self,
        Parameters(request): Parameters<PointRequest>,
    ) -> Result<Json<Moved>, String> {
        let mut session = self.session.lock().await;
        up(&mut session).await?;
        let kept = [address(&request.x_address)?, address(&request.y_address)?];
        let (x, y) = (request.x, request.y);
        let hatari = session.as_mut().unwrap();
        let done = played(hatari, async |hatari| {
            hatari.point_mouse((x, y), kept).await
        })
        .await;
        let ((), made) = over(&mut session, done)?;
        Ok(Json(Moved {
            x,
            y,
            made,
            state: State::of(&session),
        }))
    }

    /// Click a button of the mouse, or press it and leave it down for a drag,
    /// or release it, and check that the machine was told. The session needs its window. To
    /// double click, as to open an icon, `double` clicks the left button twice in the time that
    /// the desktop gives for it: two calls of `click` are often too far apart.
    ///
    /// A frozen machine has the button in the frame that it goes on with, and is frozen again: the
    /// same each time from the same state. `made` says how many frames it made: 3 for `press` and
    /// `release`, 11 for `click` and 25 for `double`, or a few more, as for `press_key`.
    #[tool]
    async fn mouse_button(
        &self,
        Parameters(request): Parameters<ButtonRequest>,
    ) -> Result<Json<Pushed>, String> {
        let mut session = self.session.lock().await;
        up(&mut session).await?;
        let hatari = session.as_mut().unwrap();
        let done = played(hatari, async |hatari| {
            mouse_button(hatari, &request.button, &request.action).await
        })
        .await;
        let ((), made) = over(&mut session, done)?;
        Ok(Json(Pushed {
            button: request.button,
            action: request.action,
            made,
            state: State::of(&session),
        }))
    }

    /// Put a floppy image in drive A, in place of the one that is there. The machine works on a
    /// fresh copy: the file is never changed, and what the machine wrote on an earlier copy of
    /// it is not there. It stays running or frozen, as it was.
    #[tool]
    async fn insert_floppy(
        &self,
        Parameters(request): Parameters<FloppyRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Kept>, String> {
        let mut session = self.session.lock().await;
        up(&mut session).await?;
        let hatari = session.as_mut().unwrap();
        let done = insert_floppy(hatari, &request.file, &context.ct).await;
        over(&mut session, done)?;
        Ok(Json(Kept {
            file: request.file,
            state: State::of(&session),
        }))
    }

    /// Run a Lua 5.4 script on the session, in one call, and answer what it returns: a value, a
    /// list, or a table with names for keys. It is given as a text, or by the path of its file, and
    /// reads the `values` it is given with `...`.
    ///
    /// It has `freeze()`, `resume()`, `registers()`, `hardware()`, `run_until(condition,
    /// frames)`, `read_memory(address, length)`, `write_memory(address, bytes)` and
    /// `write_registers(values)`, which do what the tools do. There an address is a number, bytes
    /// are a string for `string.unpack`, `registers()` has the numbers `d0` to `d7`, `a0` to `a7`,
    /// `pc` and `sr`, `write_registers` takes such a table, with those to write, `hardware()` has
    /// each value by its address, and `run_until` returns whether the condition was met.
    /// `run_until(frames)` has no condition.
    ///
    /// It has these too, which take what the tools take, in this order: `press_key(scancode,
    /// frames)`, where `frames` can be left out, `move_mouse(x, y)`, `point_mouse(x, y, x_address, y_address)`, `mouse_button(button,
    /// action)`, `fast_forward(on)`, `insert_floppy(file)`, `save_state(file)`,
    /// `load_state(file)`, `capture(file)`, `capture_frames(folder, frames)`, which returns the
    /// list of the pictures, each with `file`, `first` and `frames`, `capture_sound(file,
    /// frames)`, which returns how many writes it kept, `capture_code(file, address, length,
    /// frames)`, which returns how many ranges, `load_symbols(file, text, data, bss)`, the last
    /// three being integers that can be left out, which returns how many symbols,
    /// `capture_calls(file, frames)`, which returns how many starts, and `capture_changes(file,
    /// address, size, frames)`, which returns how many changes. A script reaches no other file.
    ///
    /// From the same saved state, a script gives the same result each time, with keys and mouse
    /// too when they are given to the frozen machine: each of these functions then returns how many
    /// frames it made. Two things may still differ: what is given to
    /// the running machine, which has it at a moment that the clock of this computer sets, and a
    /// program that uses the floppy drive, whose timing Hatari varies.
    ///
    /// It has the `string`, `table` and `math` libraries, without `math.random`, and no `print`,
    /// `pcall` or `setmetatable`. The first call that is refused ends it. One that takes too
    /// long, too much memory, more than 10000 calls, 1000 of them for the keys and the mouse and
    /// 100 that write a file, or more than 65535 frames is stopped. What it did to the machine
    /// stays, and so do its files. Cancelled, it releases the buttons it left down and gives back the speed there was. It returns at
    /// most 1 MiB, and no table or function where a text is needed.
    #[tool]
    async fn script(
        &self,
        Parameters(request): Parameters<ScriptRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Returned>, String> {
        let text = match (request.script, request.file) {
            (Some(text), None) => text,
            (None, Some(file)) => script::text(Path::new(&file))?,
            (Some(_), Some(_)) => return Err("script and file are both given".into()),
            (None, None) => return Err("neither script nor file is given".into()),
        };
        let mut session = self.session.lock().await;
        match script::run(&mut session, &text, &request.values, &context.ct).await {
            Ok(returned) => Ok(Json(Returned { returned })),
            Err(why) => Err(match &*session {
                None => why,
                Some(hatari) if hatari.frozen => format!("{why}\nThe machine is frozen."),
                Some(_) => format!("{why}\nThe machine is running."),
            }),
        }
    }

    /// Capture the screen of the frozen machine as a PNG of 320x200 pixels, in low resolution on
    /// an ST or a Mega ST, and keep it in a new file. One that is already there is refused. It
    /// is rebuilt from the video memory and the palette as they are now: a program that changes
    /// them while a frame is drawn shows more than that.
    #[tool]
    async fn capture(
        &self,
        Parameters(request): Parameters<CaptureRequest>,
    ) -> Result<CallToolResult, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let done = session.as_mut().unwrap().capture(&request.file).await;
        let png = over(&mut session, done)?;
        let image = ContentBlock::image(BASE64_STANDARD.encode(png), "image/png");
        Ok(CallToolResult::success(vec![image]))
    }

    /// Save the whole state of the frozen machine, its floppy included, to a new file. One
    /// that is already there is refused. The machine is then one instruction further, which is
    /// where `load_state` brings it back. Of a hard drive, it keeps a sum of the files and not the
    /// files; it is refused while the machine has one of them open that it deleted or
    /// renamed since.
    #[tool]
    async fn save_state(
        &self,
        Parameters(request): Parameters<StateRequest>,
    ) -> Result<Json<Kept>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = hatari.save_state(&request.file).await;
        over(&mut session, done)?;
        Ok(Json(Kept {
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Bring the frozen machine back to a state that `save_state` wrote, in this session or
    /// an earlier one. The machine, its memory size, its ROM image and Hatari's version must be
    /// the same, and the ROM image still where it was. It stays frozen. What it does next is the same after each load, except while
    /// it uses the floppy drive, whose timing Hatari varies.
    ///
    /// With a hard drive, the names and the bytes of its files must be those of when it was saved:
    /// a state from before the machine wrote to it is refused. A program that was reading the list
    /// of a folder finds its end there once a state is loaded: Hatari keeps no such list in a
    /// state. A new session, started with the same folder, has the files as they are there.
    #[tool]
    async fn load_state(
        &self,
        Parameters(request): Parameters<StateRequest>,
    ) -> Result<Json<Kept>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = hatari.load_state(&request.file).await;
        over(&mut session, done)?;
        Ok(Json(Kept {
            file: request.file,
            state: State::Frozen,
        }))
    }

    /// Bring the frozen machine to a state that Hatari saved by itself, outside this server, as from
    /// its own menu. Start the session first with the machine, the memory size and the ROM image
    /// that the state was saved with. Then `save_state` keeps it as a state like any other, which
    /// `load_state` takes.
    ///
    /// The answer says what was checked against the session, which settings the state changed, and
    /// what cannot be known. A file that is no state of this version of Hatari is refused, and so
    /// is one of another machine, memory size, processor or ROM, or with a hard drive, a cartridge
    /// or an extended VDI resolution: the session is then as it was. Its floppies are the copies
    /// that it holds: the image files are not changed.
    #[tool]
    async fn import_state(
        &self,
        Parameters(request): Parameters<StateRequest>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<Imported>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let done = import_state(hatari, &request.file, &context.ct).await;
        let taken = over(&mut session, done)?;
        Ok(Json(Imported {
            file: request.file,
            checked: vec![
                "version of Hatari",
                "machine",
                "memory size",
                "ROM image",
                "checksum of the file",
            ],
            rom_bytes_changed: taken.patched,
            settings: taken.settings,
            unchecked: vec![
                "what was done to the machine before it was saved",
                "whether a key or a button of the mouse was down",
                "whether its floppies could be written, which they now can",
                "the options of Hatari that a state does not hold",
            ],
            state: State::Frozen,
        }))
    }

    /// Read the registers of the frozen machine.
    #[tool]
    async fn registers(&self) -> Result<Json<Registers>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let done = session.as_mut().unwrap().registers().await;
        over(&mut session, done).map(Json)
    }

    /// Write registers of the frozen machine, `d0` to `d7`, `a0` to `a7`, `pc` and `sr`, and
    /// answer all of them as they are then. `sr` is written first: with it, `a7` is the stack
    /// pointer of the mode that `sr` sets. The others keep their values. The processor takes the
    /// code at `pc` as `pc` is written: put the code there before. A processor that waits in a
    /// `STOP` instruction is given no `pc` and no `sr`.
    #[tool]
    async fn write_registers(
        &self,
        Parameters(request): Parameters<RegistersRequest>,
    ) -> Result<Json<Registers>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let mut values = BTreeMap::new();
        for (name, told) in request.values {
            let value = address(&told).map_err(|_| {
                format!("{name}: {told:?} is no value: 0x and 8 hexadecimal digits at most")
            })?;
            values.insert(name, value);
        }
        hatari.takes(&values)?;
        let done = hatari.write_registers(&values).await;
        over(&mut session, done).map(Json)
    }

    /// Read how the hardware of the frozen machine is set, on an ST or a Mega ST: the memory
    /// size, the video base, the synchronisation, the palette, the resolution, and the
    /// interrupts and timers of the MFP. Nothing in the machine changes.
    #[tool]
    async fn hardware(&self) -> Result<Json<Hardware>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let done = session.as_mut().unwrap().hardware().await;
        over(&mut session, done).map(Json)
    }

    /// Read the memory of the frozen machine: its RAM or its ROM. A long read is better kept in
    /// a file. One that is already there is refused.
    #[tool]
    async fn read_memory(
        &self,
        Parameters(request): Parameters<ReadRequest>,
    ) -> Result<Json<Memory>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let address = address(&request.address)?;
        hatari.holds(address, request.length, false)?;
        if let Some(file) = &request.file {
            free(file)?;
        }
        let done = hatari.read_memory(address, request.length).await;
        let bytes = over(&mut session, done)?;
        if let Some(file) = &request.file {
            keep(file, &bytes)?;
        }
        Ok(Json(Memory {
            address: format!("0x{address:08x}"),
            length: request.file.is_some().then_some(bytes.len()),
            bytes: request.file.is_none().then(|| hex(&bytes)),
        }))
    }

    /// Write to the RAM of the frozen machine. What was written is read back before the
    /// answer.
    #[tool]
    async fn write_memory(
        &self,
        Parameters(request): Parameters<WriteRequest>,
    ) -> Result<Json<Written>, String> {
        let mut session = self.session.lock().await;
        expect(&mut session, true).await?;
        let hatari = session.as_mut().unwrap();
        let address = address(&request.address)?;
        let bytes = bytes(&request.bytes)?;
        hatari.holds(address, bytes.len(), true)?;
        let done = hatari.write_memory(address, &bytes).await;
        over(&mut session, done)?;
        Ok(Json(Written {
            address: format!("0x{address:08x}"),
            length: bytes.len(),
        }))
    }
}

#[tool_handler]
impl ServerHandler for Hatarigato {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        )
    }

    /// Every tool goes through here, one at a time.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let _turn = tokio::select! {
            // Looked at first: a call that was cancelled is not carried out when its turn comes.
            biased;
            () = context.ct.cancelled() => {
                return Ok(CallToolResult::error(vec![ContentBlock::text("cancelled")]).into());
            }
            turn = self.turn.lock() => turn,
        };
        let call = ToolCallContext::new(self, request, context);
        Self::tool_router().call(call).await
    }
}

fn main() -> ExitCode {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|first| first == script::ARGUMENT)
    {
        script::process();
    }
    let mut given = std::env::args_os().skip(1);
    let runs = given.next().is_some_and(|first| first == run::ARGUMENT);
    log();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime needs nothing that can be missing");
    let ended = runtime.block_on(async {
        tokio::select! {
            ended = async {
                if runs { run::run(given).await.map_err(Into::into) } else { serve().await }
            } => ended,
            why = told_to_end() => Err(why.into()),
            () = nobody_reads() => Err("whoever started this no longer reads the answers".into()),
        }
    });
    // The session goes with the tasks that hold it. Dropped, the runtime would first wait
    // for the pending read of stdin.
    runtime.shutdown_background();
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> Result<(), Box<dyn Error>> {
    let server = Hatarigato {
        session: Mutex::new(None),
        turn: Mutex::new(()),
    };
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
}

/// Ends on the signals that ask a program to end, so that it cleans up after itself.
async fn told_to_end() -> &'static str {
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM can be handled");
    let mut int = signal(SignalKind::interrupt()).expect("SIGINT can be handled");
    // `nohup` has it ignored, so that a command outlives its terminal.
    let mut hup = (!ignored(libc::SIGHUP))
        .then(|| signal(SignalKind::hangup()).expect("SIGHUP can be handled"));
    tokio::select! {
        _ = term.recv() => "ended by SIGTERM",
        _ = int.recv() => "ended by SIGINT",
        _ = async { hup.as_mut().unwrap().recv().await }, if hup.is_some() => "ended by SIGHUP",
    }
}

/// Whether this process was started with a signal ignored.
fn ignored(signal: i32) -> bool {
    // SAFETY: all zeros is a valid sigaction, there for the whole call, which changes nothing.
    unsafe {
        let mut held: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut held) == 0
            && held.sa_sigaction == libc::SIG_IGN
    }
}

/// What the SDK has to say goes to stderr. A message it cannot parse gets no answer, and
/// it tells so at the debug level only.
fn log() {
    let levels = Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("rmcp::transport::async_rw", LevelFilter::DEBUG);
    tracing_subscriber::registry()
        .with(levels)
        .with(tracing_subscriber::fmt::layer().with_writer(io::stderr))
        .init();
}

/// Ends when the other end of stdout is closed. A client can be gone while a process that
/// inherited its pipe keeps stdin open, and the SDK goes on when a write fails.
async fn nobody_reads() {
    let mut stdout = libc::pollfd {
        fd: libc::STDOUT_FILENO,
        events: 0,
        revents: 0,
    };
    // SAFETY: one valid pollfd, and a poll that does not wait.
    while unsafe { libc::poll(&mut stdout, 1, 0) } == 0 {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
