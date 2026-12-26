//! A Lua script on the session. It runs in a process of its own, which can be killed whatever
//! it does, and which reaches the session through this one alone: one line of JSON for each
//! call, one for its answer.

use std::cmp;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;
use std::process::{Stdio, exit};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::debug::DebugEvent;
use mlua::{
    Error, FromLuaMulti, Function, HookTriggers, IntoLua, IntoLuaMulti, Lua, LuaOptions,
    MultiValue, StdLib, Table, Value as LuaValue, VmState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::hatari::{HELD_FOR, Hatari, readable};
use crate::{
    Action, Button, bytes, capture_calls, capture_changes, capture_code, capture_frames,
    capture_sound, expect, hex, insert_floppy, mouse_button, move_mouse, over, press_key,
    run_until, up,
};

/// The argument that makes this program the process of a script.
pub const ARGUMENT: &str = "--script";

/// What a script may use, so that one that never ends is stopped.
const INSTRUCTIONS: usize = 20_000_000;
const PROCESSOR: Duration = Duration::from_secs(10);
const MEMORY: usize = 64 << 20;
const ANSWER: usize = 1 << 20;
const CALLS: u32 = 10_000;
const FRAMES: u64 = 65_535;

/// The most frames that one call of the mouse lets a frozen machine make.
const PLAYED: u64 = 600;

/// Where the integers of Lua end.
const INTEGERS: f64 = 9_223_372_036_854_775_808.0;

/// How many calls may use the keys and the mouse: each takes the time of the machine, up to a
/// few seconds.
const INPUTS: u32 = 1000;

/// How many calls may write a file: a capture of frames can take fifty megabytes.
const FILES: u32 = 100;

/// What a script writes: calls, then how it ended.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Freeze,
    Resume,
    FastForward(bool),
    Registers,
    WriteRegisters(BTreeMap<String, u32>),
    Hardware,
    RunUntil(Option<String>, u16),
    ReadMemory(u32, usize),
    WriteMemory(u32, String),
    PressKey(u32, u16),
    MoveMouse(i32, i32),
    PointMouse(i32, i32, u32, u32),
    MouseButton(Button, Action),
    InsertFloppy(String),
    SaveState(String),
    LoadState(String),
    Capture(String),
    CaptureFrames(String, u16),
    CaptureSound(String, u16),
    CaptureCode(String, u32, usize, u16),
    LoadSymbols(String, [u32; 3]),
    CaptureCalls(String, u16),
    CaptureChanges(String, u32, usize, u16),
    Returned(Value),
    Failed(String),
}

/// The text of a script that is kept in a file.
pub fn text(file: &Path) -> Result<String, String> {
    let refused = |why: io::Error| format!("{}: {why}", file.display());
    let mut text = String::new();
    File::open(readable(file)?)
        .map_err(refused)?
        .take(MEMORY as u64 + 1)
        .read_to_string(&mut text)
        .map_err(refused)?;
    if text.len() > MEMORY {
        return Err(format!("{}: too long for a script", file.display()));
    }
    Ok(text)
}

/// Run a script to its end, and give what it returns.
pub async fn run(
    session: &mut Option<Hatari>,
    text: &str,
    values: &[Value],
    cancelled: &CancellationToken,
) -> Result<Value, String> {
    up(session).await?;
    for (n, value) in values.iter().enumerate() {
        let n = n + 1;
        if !value.is_number() && !value.is_string() {
            return Err(format!("values: number {n} is no number and no text"));
        }
        // Lua's integers end there, and from there on a longer one is read rounded.
        if value.as_i64().is_none() && value.as_f64().is_some_and(|n| n.abs() >= INTEGERS) {
            return Err(format!(
                "values: number {n} is too large to arrive as it is"
            ));
        }
    }
    let (held, fast) = {
        let hatari = session.as_ref().unwrap();
        (hatari.held, hatari.fast)
    };
    let broken = |why: io::Error| format!("the script has no process: {why}");
    let mut child = Command::new("/proc/self/exe")
        .arg(ARGUMENT)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(broken)?;
    let mut told = child.stdin.take().unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap()).lines();
    let done = async {
        let (mut calls, mut used) = (0, Used::default());
        let mut answer = json!([text, values]);
        loop {
            let line = format!("{answer}\n");
            let line = tokio::select! {
                line = async {
                    // Stopped during a call, the script does not read its answer, and has said why.
                    let answered = told.write_all(line.as_bytes()).await;
                    match said.next_line().await? {
                        Some(line) => Ok(line),
                        None => Err(answered.err().unwrap_or(ErrorKind::UnexpectedEof.into())),
                    }
                } => line.map_err(broken)?,
                () = cancelled.cancelled() => return Err("cancelled".into()),
            };
            let call = match serde_json::from_str(&line).map_err(|why| why.to_string())? {
                Said::Returned(value) => return Ok(value),
                Said::Failed(why) => return Err(why),
                call => call,
            };
            calls += 1;
            answer = if calls > CALLS {
                json!({"Err": format!("the script makes more than {CALLS} calls")})
            } else {
                let done = call_on(session, call, &mut used, cancelled).await;
                if cancelled.is_cancelled() {
                    return Err("cancelled".into());
                }
                json!(done)
            };
        }
    }
    .await;
    let _ = child.kill().await;
    // Nobody is told that the script left a button down, or the machine at another speed, even
    // one that ended just before.
    let mut released = Ok(());
    if cancelled.is_cancelled() && up(session).await.is_ok() {
        let hatari = session.as_mut().unwrap();
        released = hatari.release(held).await;
        released = released.and(hatari.fast_forward(fast).await);
        released = over(session, released);
    }
    let why = match released.and(done) {
        Ok(value) => return Ok(value),
        Err(why) => why,
    };
    // One that a call lost is told already. Another can have ended since the last call.
    if session.is_none() {
        return Err(why);
    }
    Err(match up(session).await {
        Err(gone) => format!("{why}\n{gone}"),
        Ok(()) => why,
    })
}

/// What a script has used of what it may, over all its calls.
#[derive(Default)]
struct Used {
    inputs: u32,
    frames: u64,
    files: u32,
}

async fn call_on(
    session: &mut Option<Hatari>,
    call: Said,
    used: &mut Used,
    cancelled: &CancellationToken,
) -> Result<Value, String> {
    match call {
        Said::InsertFloppy(_) | Said::FastForward(_) => up(session).await?,
        Said::PressKey(..) | Said::MoveMouse(..) | Said::PointMouse(..) | Said::MouseButton(..) => {
            up(session).await?
        }
        Said::Freeze => expect(session, false).await?,
        _ => expect(session, true).await?,
    }
    let input = matches!(
        call,
        Said::PressKey(..) | Said::MoveMouse(..) | Said::PointMouse(..) | Said::MouseButton(..)
    );
    if input {
        used.inputs += 1;
        if used.inputs > INPUTS {
            return Err(format!(
                "the script uses the keys and the mouse more than {INPUTS} times"
            ));
        }
    }
    // Hatari's copy of a floppy stays as long as the session.
    if matches!(
        call,
        Said::InsertFloppy(_)
            | Said::SaveState(_)
            | Said::Capture(_)
            | Said::CaptureFrames(..)
            | Said::CaptureSound(..)
            | Said::CaptureCode(..)
            | Said::CaptureCalls(..)
            | Said::CaptureChanges(..)
    ) {
        used.files += 1;
        if used.files > FILES {
            return Err(format!(
                "the script makes more than {FILES} calls that write a file"
            ));
        }
    }
    let frozen = session.as_ref().unwrap().frozen;
    let most = match &call {
        Said::PressKey(_, frames) if frozen => u64::from(*frames) + 3,
        Said::MoveMouse(..) | Said::PointMouse(..) | Said::MouseButton(..) if frozen => PLAYED,
        Said::RunUntil(_, most) => u64::from(*most),
        // They first go to the next frame.
        Said::CaptureFrames(_, most)
        | Said::CaptureSound(_, most)
        | Said::CaptureCode(.., most)
        | Said::CaptureCalls(_, most)
        | Said::CaptureChanges(.., most) => u64::from(*most) + 1,
        _ => 0,
    };
    if used.frames + most > FRAMES {
        return Err(format!("the script asks for more than {FRAMES} frames"));
    }
    let hatari = session.as_mut().unwrap();
    let done = async {
        let from = if most > 0 { hatari.frame().await? } else { 0 };
        let done = match call {
            Said::Freeze => json!(hatari.freeze().await?),
            Said::Resume => json!(hatari.resume().await?),
            Said::FastForward(on) => json!(hatari.fast_forward(on).await?),
            Said::Registers => json!(hatari.registers().await?),
            Said::WriteRegisters(values) => {
                hatari.takes(&values)?;
                json!(hatari.write_registers(&values).await?)
            }
            Said::Hardware => json!(hatari.hardware().await?),
            Said::RunUntil(condition, most) => {
                json!(run_until(hatari, condition.as_deref(), most, cancelled).await?)
            }
            Said::ReadMemory(address, length) => {
                hatari.holds(address, length, false)?;
                json!(hex(&hatari.read_memory(address, length).await?))
            }
            Said::WriteMemory(address, held) => {
                let held = bytes(&held)?;
                hatari.holds(address, held.len(), true)?;
                json!(hatari.write_memory(address, &held).await?)
            }
            // As the tool is given it, for the same refusal.
            Said::PressKey(code, frames) => {
                let done = press_key(hatari, &format!("{code:#04x}"), frames).await;
                json!(done.map(drop)?)
            }
            Said::MoveMouse(x, y) => json!(move_mouse(hatari, x, y).await?),
            Said::PointMouse(x, y, x_at, y_at) => {
                json!(hatari.point_mouse((x, y), [x_at, y_at]).await?)
            }
            Said::MouseButton(button, action) => {
                json!(mouse_button(hatari, &button, &action).await?)
            }
            Said::InsertFloppy(file) => {
                json!(insert_floppy(hatari, Path::new(&file), cancelled).await?)
            }
            Said::SaveState(file) => json!(hatari.save_state(Path::new(&file)).await?),
            Said::LoadState(file) => json!(hatari.load_state(Path::new(&file)).await?),
            Said::Capture(file) => json!(hatari.capture(Path::new(&file)).await.map(drop)?),
            Said::CaptureFrames(folder, frames) => {
                json!(capture_frames(hatari, Path::new(&folder), frames, cancelled).await?)
            }
            Said::CaptureSound(file, frames) => {
                json!(capture_sound(hatari, Path::new(&file), frames, cancelled).await?)
            }
            Said::CaptureCode(file, address, length, frames) => {
                let file = Path::new(&file);
                json!(capture_code(hatari, file, address, length, frames, cancelled).await?)
            }
            Said::LoadSymbols(file, offsets) => {
                json!(hatari.load_symbols(Path::new(&file), offsets).await?)
            }
            Said::CaptureCalls(file, frames) => {
                json!(capture_calls(hatari, Path::new(&file), frames, cancelled).await?)
            }
            Said::CaptureChanges(file, address, size, frames) => {
                let file = Path::new(&file);
                json!(capture_changes(hatari, file, address, size, frames, cancelled).await?)
            }
            Said::Returned(_) | Said::Failed(_) => unreachable!("they end the script"),
        };
        if most > 0 {
            let made = hatari.frame().await?.saturating_sub(from);
            used.frames += made;
            if input {
                return Ok(json!(made));
            }
        }
        Ok(done)
    }
    .await;
    over(session, done)
}

/// The line the script is at.
static LINE: AtomicUsize = AtomicUsize::new(0);

/// The process of a script: it reads the script, and ends with what became of it.
pub fn process() -> ! {
    thread::spawn(|| {
        // A text search can take for ever between two instructions.
        while processor() < PROCESSOR {
            thread::sleep(Duration::from_millis(50));
        }
        end(Err("the script takes too long".into()))
    });
    let (text, values) = read::<(String, Vec<Value>)>();
    end(evaluate(&text, &values).map_err(|why| reason(&why)))
}

/// The processor time this process has used. Waiting for the machine takes none.
fn processor() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a timespec, and is there for the whole call.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    assert_eq!(read, 0, "Linux has this clock");
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// Say how the script ended, and end with it.
fn end(done: Result<Value, String>) -> ! {
    write(&match done {
        Ok(value) => Said::Returned(value),
        Err(why) if why.starts_with("script:") => Said::Failed(why),
        Err(why) => {
            let line = LINE.load(Ordering::Relaxed);
            Said::Failed(format!("script:{line}: {why}"))
        }
    });
    exit(0)
}

fn write(said: &Said) {
    let line = serde_json::to_string(said).expect("what is said is JSON");
    // Nobody is left to answer when it cannot be written.
    if writeln!(io::stdout().lock(), "{line}").is_err() {
        exit(1)
    }
}

fn read<T: for<'a> Deserialize<'a>>() -> T {
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(1..) => serde_json::from_str(&line).expect("the server writes JSON"),
        _ => exit(1),
    }
}

/// Why a script failed, without the inside of what runs it.
fn reason(why: &Error) -> String {
    match why {
        Error::CallbackError { cause, .. } => reason(cause),
        Error::MemoryError(_) => "the script takes too much memory".into(),
        Error::RuntimeError(why) => {
            let end = why.find("\nstack traceback:").unwrap_or(why.len());
            why[..end].into()
        }
        Error::SyntaxError { message, .. } => message.clone(),
        why => why.to_string(),
    }
}

fn evaluate(text: &str, values: &[Value]) -> mlua::Result<Value> {
    let lua = Lua::new_with(
        StdLib::MATH | StdLib::STRING | StdLib::TABLE,
        LuaOptions::default(),
    )?;
    let globals = lua.globals();
    // Files, code that is not in the script, what would hide the end of the session, and
    // what is not the same from one run to the next.
    for gone in [
        "dofile",
        "loadfile",
        "load",
        "pcall",
        "xpcall",
        "print",
        "warn",
        "collectgarbage",
        "setmetatable",
        "getmetatable",
        "next",
    ] {
        globals.set(gone, LuaValue::Nil)?;
    }
    let math: Table = globals.get("math")?;
    math.set("random", LuaValue::Nil)?;
    math.set("randomseed", LuaValue::Nil)?;
    give(&lua, "pairs", pairs)?;
    let table: Table = globals.get("table")?;
    table.set("sort", lua.create_function(sort)?)?;
    // Lua gives a table or a function as its address, which is another one in each process.
    let tostring: Function = globals.get("tostring")?;
    give(&lua, "tostring", move |_, value: LuaValue| {
        has_text(&value)?;
        tostring.call::<LuaValue>(value)
    })?;
    let string: Table = globals.get("string")?;
    let format: Function = string.get("format")?;
    let format = lua.create_function(move |_, given: MultiValue| {
        given.iter().try_for_each(has_text)?;
        if let Some(LuaValue::String(form)) = given.front()
            && gives_address(&form.as_bytes())
        {
            return Err(Error::runtime("%p gives an address of this process"));
        }
        format.call::<LuaValue>(given)
    })?;
    string.set("format", format)?;
    give(&lua, "error", |lua, why: LuaValue| {
        raise(lua, why).map(drop)
    })?;
    give(&lua, "assert", |lua, given: MultiValue| {
        let mut all = given.iter();
        match all.next() {
            Some(LuaValue::Nil | LuaValue::Boolean(false)) | None => {
                let why = all.next().cloned();
                let why = why.map_or_else(|| "assertion failed!".into_lua(lua), Ok)?;
                raise(lua, why)
            }
            Some(_) => Ok(given),
        }
    })?;

    give(&lua, "freeze", |_, ()| ask(Said::Freeze).map(drop))?;
    give(&lua, "resume", |_, ()| ask(Said::Resume).map(drop))?;
    give(&lua, "fast_forward", |_, on: LuaValue| {
        // Lua would take anything but nil for true.
        let LuaValue::Boolean(on) = on else {
            return Err(Error::runtime(format!(
                "fast_forward takes true or false, and this is of type {}",
                on.type_name()
            )));
        };
        ask(Said::FastForward(on)).map(drop)
    })?;
    give(&lua, "run_until", |lua, given: (LuaValue, LuaValue)| {
        let (condition, frames) = match given {
            // A condition that is nil may be one that was lost, by a name that is misspelt.
            (LuaValue::Nil, _) => {
                let why = "run_until takes a condition and frames, or only frames";
                return Err(Error::runtime(why));
            }
            (frames, LuaValue::Nil) => (None, frames),
            (condition, frames) => (Some(lua.unpack(condition)?), frames),
        };
        let frames = lua.unpack(frames)?;
        Ok(ask(Said::RunUntil(condition, frames))? == json!(true))
    })?;
    give(&lua, "read_memory", |lua, (address, length)| {
        let held = ask(Said::ReadMemory(address, length))?;
        let held = held
            .as_str()
            .ok_or("no bytes")
            .and_then(|held| bytes(held).map_err(|_| "no bytes"));
        lua.create_string(held.map_err(Error::runtime)?)
    })?;
    give(&lua, "write_memory", |_, (address, held): (_, LuaValue)| {
        // Lua would make a text of a number: its digits, and not its bytes.
        let LuaValue::String(held) = held else {
            return Err(Error::runtime(format!(
                "write_memory takes a string of bytes, and this is of type {}",
                held.type_name()
            )));
        };
        ask(Said::WriteMemory(address, hex(&held.as_bytes()))).map(drop)
    })?;
    give(&lua, "registers", |lua, ()| {
        let told = ask(Said::Registers)?;
        let registers = lua.create_table()?;
        for one in ["pc", "sr"] {
            registers.set(one, number(&told[one])?)?;
        }
        for many in ["d", "a"] {
            for n in 0..8 {
                registers.set(format!("{many}{n}"), number(&told[many][n])?)?;
            }
        }
        Ok(registers)
    })?;
    give(&lua, "write_registers", |_, values| {
        ask(Said::WriteRegisters(values)).map(drop)
    })?;
    give(&lua, "hardware", |lua, ()| {
        let told = ask(Said::Hardware)?;
        let values = lua.create_table()?;
        for register in told["registers"].as_array().into_iter().flatten() {
            values.set(number(&register["address"])?, number(&register["value"])?)?;
        }
        Ok(values)
    })?;

    give(&lua, "press_key", |_, (code, frames): (_, Option<u16>)| {
        ask(Said::PressKey(code, frames.unwrap_or(HELD_FOR))).map(|made| made.as_u64())
    })?;
    give(&lua, "move_mouse", |_, (x, y)| {
        ask(Said::MoveMouse(x, y)).map(|made| made.as_u64())
    })?;
    give(&lua, "point_mouse", |_, (x, y, x_at, y_at)| {
        ask(Said::PointMouse(x, y, x_at, y_at)).map(|made| made.as_u64())
    })?;
    give(
        &lua,
        "mouse_button",
        |_, (button, action): (String, String)| {
            let button = serde_json::from_value(json!(button)).map_err(Error::runtime)?;
            let action = serde_json::from_value(json!(action)).map_err(Error::runtime)?;
            ask(Said::MouseButton(button, action)).map(|made| made.as_u64())
        },
    )?;
    give(&lua, "insert_floppy", |_, file| {
        ask(Said::InsertFloppy(file)).map(drop)
    })?;
    give(&lua, "save_state", |_, file| {
        ask(Said::SaveState(file)).map(drop)
    })?;
    give(&lua, "load_state", |_, file| {
        ask(Said::LoadState(file)).map(drop)
    })?;
    give(&lua, "capture", |_, file| {
        ask(Said::Capture(file)).map(drop)
    })?;
    give(&lua, "capture_frames", |lua, (folder, frames)| {
        let told = ask(Said::CaptureFrames(folder, frames))?;
        let pictures = lua.create_table()?;
        for one in told.as_array().into_iter().flatten() {
            let picture = lua.create_table()?;
            picture.set("file", one["file"].as_str())?;
            picture.set("first", one["first"].as_u64())?;
            picture.set("frames", one["frames"].as_u64())?;
            pictures.push(picture)?;
        }
        Ok(pictures)
    })?;
    give(&lua, "capture_sound", |_, (file, frames)| {
        Ok(ask(Said::CaptureSound(file, frames))?.as_u64())
    })?;
    give(
        &lua,
        "capture_code",
        |_, (file, address, length, frames)| {
            Ok(ask(Said::CaptureCode(file, address, length, frames))?.as_u64())
        },
    )?;
    type Offset = Option<u32>;
    give(
        &lua,
        "load_symbols",
        |_, (file, text, data, bss): (_, Offset, Offset, Offset)| {
            let offsets = [text, data, bss].map(Option::unwrap_or_default);
            Ok(ask(Said::LoadSymbols(file, offsets))?.as_u64())
        },
    )?;
    give(&lua, "capture_calls", |_, (file, frames)| {
        Ok(ask(Said::CaptureCalls(file, frames))?.as_u64())
    })?;
    give(
        &lua,
        "capture_changes",
        |_, (file, address, size, frames)| {
            Ok(ask(Said::CaptureChanges(file, address, size, frames))?.as_u64())
        },
    )?;

    lua.set_memory_limit(MEMORY)?;
    let watched = HookTriggers::new()
        .on_calls()
        .on_returns()
        .every_line()
        .every_nth_instruction(1000);
    let spent = AtomicUsize::new(0);
    lua.set_global_hook(watched, move |lua, debug| {
        let line = match debug.event() {
            DebugEvent::Line => debug.current_line(),
            // From there on, what is running is at the line that calls, or called.
            DebugEvent::Call | DebugEvent::Ret => lua
                .inspect_stack(1, |caller| caller.current_line())
                .flatten(),
            DebugEvent::Count => {
                if spent.fetch_add(1000, Ordering::Relaxed) >= INSTRUCTIONS {
                    end(Err("the script takes too long".into()));
                }
                None
            }
            _ => None,
        };
        if let Some(line) = line {
            LINE.store(line, Ordering::Relaxed);
        }
        Ok(VmState::Continue)
    })?;
    let load = |text: &str| {
        lua.load(text)
            .set_name("=script")
            .set_mode(ChunkMode::Text)
            .into_function()
    };
    // An expression is a script too, as in Lua's own prompt.
    let script = load(&format!("return {text}")).or_else(|_| load(text))?;
    let values = values.iter().map(|value| match (value, value.as_i64()) {
        (_, Some(n)) => Ok(LuaValue::Integer(n)),
        (Value::String(text), _) => text.as_str().into_lua(&lua),
        _ => value.as_f64().into_lua(&lua),
    });
    let values = values.collect::<mlua::Result<MultiValue>>()?;
    let returned: MultiValue = script.call(values)?;
    let mut returned = returned.into_iter();
    let value = returned.next().unwrap_or(LuaValue::Nil);
    if returned.next().is_some() {
        return Err(Error::runtime("the script returns more than one value"));
    }
    let value = json_of(&value, &mut ANSWER.clone(), 0).map_err(Error::runtime)?;
    // A character can take six in JSON.
    takes(&mut ANSWER.clone(), value.to_string().len()).map_err(Error::runtime)?;
    Ok(value)
}

/// Give the script a function.
fn give<A: FromLuaMulti, R: IntoLuaMulti>(
    lua: &Lua,
    name: &str,
    does: impl Fn(&Lua, A) -> mlua::Result<R> + mlua::MaybeSend + 'static,
) -> mlua::Result<()> {
    lua.globals().set(name, lua.create_function(does)?)
}

/// Have the server do something on the session.
fn ask(call: Said) -> mlua::Result<Value> {
    write(&call);
    read::<Result<Value, String>>().map_err(Error::runtime)
}

/// The number that an answer gives in hexadecimal.
fn number(told: &Value) -> mlua::Result<u32> {
    let told = told.as_str().unwrap_or_default();
    crate::address(told).map_err(Error::runtime)
}

/// End the script with a reason of its own.
fn raise(lua: &Lua, why: LuaValue) -> mlua::Result<MultiValue> {
    has_text(&why)?;
    let text = lua.coerce_string(why)?;
    let text = text.map_or("nil".into(), |text| text.to_string_lossy());
    Err(Error::runtime(text))
}

/// Refuse a value that Lua can only give as an address.
fn has_text(value: &LuaValue) -> mlua::Result<()> {
    match value {
        LuaValue::Nil
        | LuaValue::Boolean(_)
        | LuaValue::Integer(_)
        | LuaValue::Number(_)
        | LuaValue::String(_) => Ok(()),
        other => Err(Error::runtime(format!(
            "a {} has no text",
            other.type_name()
        ))),
    }
}

/// Whether a form for `string.format` holds a `%p`.
fn gives_address(form: &[u8]) -> bool {
    let mut left = form.iter();
    while left.any(|b| *b == b'%') {
        if left.find(|b| !b"-+ #.0123456789".contains(b)) == Some(&b'p') {
            return true;
        }
    }
    false
}

/// `pairs`, in the order of the keys: Lua's own is another one in each process.
fn pairs(lua: &Lua, table: Table) -> mlua::Result<Function> {
    let mut keys = Vec::new();
    for pair in table.pairs::<LuaValue, LuaValue>() {
        let (key, _) = pair?;
        if !matches!(
            key,
            LuaValue::Boolean(_) | LuaValue::Integer(_) | LuaValue::Number(_) | LuaValue::String(_)
        ) {
            let kind = key.type_name();
            let why = format!("pairs has no order for a key that is a {kind}");
            return Err(Error::runtime(why));
        }
        keys.push(key);
    }
    keys.sort_by(|a, b| match (a, b) {
        (LuaValue::String(a), LuaValue::String(b)) => a.as_bytes().cmp(&b.as_bytes()),
        (LuaValue::Boolean(a), LuaValue::Boolean(b)) => a.cmp(b),
        (LuaValue::Integer(a), LuaValue::Integer(b)) => a.cmp(b),
        (LuaValue::Number(a), LuaValue::Number(b)) => a.total_cmp(b),
        (a, b) => a.type_name().cmp(b.type_name()),
    });
    let mut keys = keys.into_iter();
    lua.create_function_mut(move |_, _: MultiValue| {
        for key in keys.by_ref() {
            let value: LuaValue = table.raw_get(key.clone())?;
            if !value.is_nil() {
                return Ok((key, value));
            }
        }
        Ok((LuaValue::Nil, LuaValue::Nil))
    })
}

/// `table.sort`, where equal elements stay in their order: Lua's own takes its pivots from the
/// clock and an address.
fn sort(lua: &Lua, (table, less): (Table, Option<Function>)) -> mlua::Result<()> {
    let length = table.raw_len();
    // The elements stay in Lua, which counts their memory, and only their places are sorted.
    let from = lua.create_table_with_capacity(length, 0)?;
    for n in 1..=length {
        from.raw_set(n, table.raw_get::<LuaValue>(n)?)?;
    }
    let less = |a: usize, b: usize| {
        let (a, b): (LuaValue, LuaValue) = (from.raw_get(a)?, from.raw_get(b)?);
        match &less {
            Some(less) => less.call::<bool>((a, b)),
            None => Ok(order(&a, &b)? == cmp::Ordering::Less),
        }
    };
    // Lists of one, then of two, of four, are merged two by two.
    let mut places: Vec<usize> = (1..=length).collect();
    let mut size = 1;
    while size < length {
        let mut merged = Vec::with_capacity(length);
        for both in places.chunks(2 * size) {
            let (mut left, mut right) = both.split_at(size.min(both.len()));
            while let ([a, ..], [b, ..]) = (left, right) {
                if less(*b, *a)? {
                    merged.push(*b);
                    right = &right[1..];
                } else {
                    merged.push(*a);
                    left = &left[1..];
                }
            }
            merged.extend(left.iter().chain(right));
        }
        places = merged;
        size *= 2;
    }
    for pair in places.windows(2) {
        if less(pair[1], pair[0])? {
            let why = "the comparison of a sort contradicts itself";
            return Err(Error::runtime(why));
        }
    }
    for (n, place) in places.into_iter().enumerate() {
        table.raw_set(n + 1, from.raw_get::<LuaValue>(place)?)?;
    }
    Ok(())
}

/// The order of two values, as `<` has it.
fn order(a: &LuaValue, b: &LuaValue) -> mlua::Result<cmp::Ordering> {
    let order = match (a, b) {
        (LuaValue::String(a), LuaValue::String(b)) => Some(a.as_bytes().cmp(&b.as_bytes())),
        (LuaValue::Integer(a), LuaValue::Integer(b)) => Some(a.cmp(b)),
        (LuaValue::Number(a), LuaValue::Number(b)) => a.partial_cmp(b),
        (LuaValue::Integer(a), LuaValue::Number(b)) => against(*a, *b),
        (LuaValue::Number(a), LuaValue::Integer(b)) => against(*b, *a).map(cmp::Ordering::reverse),
        _ => {
            let kind = |value: &LuaValue| match value {
                LuaValue::Integer(_) => "number",
                other => other.type_name(),
            };
            let (a, b) = (kind(a), kind(b));
            return Err(Error::runtime(if a == b {
                format!("attempt to compare two {a} values")
            } else {
                format!("attempt to compare {a} with {b}")
            }));
        }
    };
    order.ok_or_else(|| Error::runtime("a value that is not a number has no order"))
}

/// An integer against a number, with nothing rounded.
fn against(integer: i64, number: f64) -> Option<cmp::Ordering> {
    if number.is_nan() {
        None
    } else if number >= INTEGERS {
        Some(cmp::Ordering::Less)
    } else if number < -INTEGERS {
        Some(cmp::Ordering::Greater)
    } else {
        let whole = number.floor();
        let above = number > whole;
        let order = integer.cmp(&(whole as i64));
        Some(order.then(if above {
            cmp::Ordering::Less
        } else {
            cmp::Ordering::Equal
        }))
    }
}

/// Count what is returned, before it is made: a table that holds itself many times is small.
fn takes(left: &mut usize, size: usize) -> Result<(), String> {
    let more = || format!("the script returns more than {ANSWER} characters");
    *left = left.checked_sub(size + 1).ok_or_else(more)?;
    Ok(())
}

/// A value of the script as JSON, or why it has no exact form there.
fn json_of(value: &LuaValue, left: &mut usize, depth: u32) -> Result<Value, String> {
    takes(left, 0)?;
    if depth > 50 {
        return Err("the script returns tables in one another without an end".into());
    }
    Ok(match value {
        LuaValue::Nil => Value::Null,
        LuaValue::Boolean(is) => json!(is),
        LuaValue::Integer(n) => json!(n),
        LuaValue::Number(n) if n.is_finite() => json!(n),
        LuaValue::Number(_) => return Err("the script returns a number that is not finite".into()),
        LuaValue::String(text) => {
            takes(left, text.as_bytes().len())?;
            let text = text.to_str();
            json!(*text.map_err(|_| "the script returns bytes that are no text")?)
        }
        LuaValue::Table(table) => {
            let length = table.raw_len();
            let (mut keys, mut names) = (0, BTreeMap::new());
            for pair in table.pairs::<LuaValue, LuaValue>() {
                let (key, value) = pair.map_err(|why| why.to_string())?;
                keys += 1;
                if let LuaValue::String(key) = &key
                    && let Ok(key) = key.to_str()
                {
                    names.insert(key.to_owned(), value);
                }
            }
            // In the order of the names, so that what is refused first is the same each time.
            if length == 0 && names.len() == keys {
                let mut named = Map::new();
                for (name, value) in names {
                    takes(left, name.len())?;
                    named.insert(name, json_of(&value, left, depth + 1)?);
                }
                return Ok(if named.is_empty() {
                    json!([])
                } else {
                    json!(named)
                });
            }
            if length != keys {
                return Err(
                    "the script returns a table that is neither a list nor has only \
                            names for keys"
                        .into(),
                );
            }
            let mut list = Vec::new();
            for n in 1..=length {
                let value = table.raw_get(n).map_err(|why| why.to_string())?;
                list.push(json_of(&value, left, depth + 1)?);
            }
            json!(list)
        }
        other => return Err(format!("the script returns a {}", other.type_name())),
    })
}
