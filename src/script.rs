//! A Lua script on the session. It runs in a process of its own, which can be killed whatever
//! it does, and which reaches the session through this one alone: one line of JSON for each
//! call, one for its answer.

use std::io::{self, Write};
use std::process::{Stdio, exit};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::debug::DebugEvent;
use mlua::{
    Error, FromLuaMulti, HookTriggers, IntoLuaMulti, Lua, LuaOptions, LuaString, MultiValue,
    StdLib, Table, Value as LuaValue, VmState,
};
use rmcp::RoleServer;
use rmcp::service::RequestContext;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::hatari::Hatari;
use crate::{bytes, expect, hex, over, run_until, up};

/// The argument that makes this program the process of a script.
pub const ARGUMENT: &str = "--script";

/// What a script may use, so that one that never ends is stopped.
const INSTRUCTIONS: usize = 20_000_000;
const PROCESSOR: Duration = Duration::from_secs(10);
const MEMORY: usize = 64 << 20;
const ANSWER: usize = 16 << 20;
const CALLS: u32 = 10_000;
const FRAMES: u64 = 65_535;

/// What a script writes: calls, then how it ended.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Freeze,
    Resume,
    Registers,
    Hardware,
    RunUntil(String, u16),
    ReadMemory(u32, usize),
    WriteMemory(u32, String),
    Returned(Value),
    Failed(String),
}

/// Run a script to its end, and give what it returns.
pub async fn run(
    session: &mut Option<Hatari>,
    text: &str,
    context: &RequestContext<RoleServer>,
) -> Result<Value, String> {
    up(session).await?;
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
        let (mut calls, mut frames) = (0, 0);
        let mut answer = json!(text);
        loop {
            let line = format!("{answer}\n");
            let line = tokio::select! {
                line = async {
                    told.write_all(line.as_bytes()).await?;
                    said.next_line().await
                } => line.map_err(broken)?,
                () = context.ct.cancelled() => return Err("cancelled".into()),
            };
            let line = line.ok_or("the script's process ended before the script")?;
            let call = match serde_json::from_str(&line).map_err(|why| why.to_string())? {
                Said::Returned(value) => return Ok(value),
                Said::Failed(why) => return Err(why),
                call => call,
            };
            calls += 1;
            answer = if calls > CALLS {
                json!({"Err": format!("the script makes more than {CALLS} calls")})
            } else {
                let done = call_on(session, call, &mut frames, context).await;
                if context.ct.is_cancelled() {
                    return Err("cancelled".into());
                }
                json!(done)
            };
        }
    }
    .await;
    let _ = child.kill().await;
    done.map_err(|why| match session {
        Some(hatari) if hatari.frozen => format!("{why}\nThe machine is frozen."),
        Some(_) => format!("{why}\nThe machine is running."),
        None => why,
    })
}

async fn call_on(
    session: &mut Option<Hatari>,
    call: Said,
    frames: &mut u64,
    context: &RequestContext<RoleServer>,
) -> Result<Value, String> {
    expect(session, !matches!(call, Said::Freeze)).await?;
    let hatari = session.as_mut().unwrap();
    let done = async {
        Ok(match call {
            Said::Freeze => json!(hatari.freeze().await?),
            Said::Resume => json!(hatari.resume().await?),
            Said::Registers => json!(hatari.registers().await?),
            Said::Hardware => json!(hatari.hardware().await?),
            Said::RunUntil(condition, most) => {
                if *frames >= FRAMES {
                    return Err(format!("the script runs for more than {FRAMES} frames"));
                }
                let from = hatari.frame().await?;
                let met = run_until(hatari, &condition, most, context).await?;
                *frames += hatari.frame().await?.saturating_sub(from);
                json!(met)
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
            Said::Returned(_) | Said::Failed(_) => unreachable!("they end the script"),
        })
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
    let text = read::<String>();
    end(evaluate(&text).map_err(|why| reason(&why)))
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

fn evaluate(text: &str) -> mlua::Result<Value> {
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
    globals.set("pairs", lua.create_function(pairs)?)?;

    give(&lua, "freeze", |_, ()| ask(Said::Freeze).map(drop))?;
    give(&lua, "resume", |_, ()| ask(Said::Resume).map(drop))?;
    give(&lua, "run_until", |_, (condition, frames)| {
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
    give(
        &lua,
        "write_memory",
        |_, (address, held): (_, LuaString)| {
            ask(Said::WriteMemory(address, hex(&held.as_bytes()))).map(drop)
        },
    )?;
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
    give(&lua, "hardware", |lua, ()| {
        let told = ask(Said::Hardware)?;
        let values = lua.create_table()?;
        for register in told["registers"].as_array().into_iter().flatten() {
            values.set(number(&register["address"])?, number(&register["value"])?)?;
        }
        Ok(values)
    })?;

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
    let returned: MultiValue = lua
        .load(text)
        .set_name("=script")
        .set_mode(ChunkMode::Text)
        .eval()?;
    let mut returned = returned.into_iter();
    let value = returned.next().unwrap_or(LuaValue::Nil);
    if returned.next().is_some() {
        return Err(Error::runtime("the script returns more than one value"));
    }
    json_of(&value, &mut ANSWER.clone(), 0).map_err(Error::runtime)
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

/// `pairs`, in the order of the keys: Lua's own is another one in each process.
fn pairs(lua: &Lua, table: Table) -> mlua::Result<mlua::Function> {
    let mut keys = Vec::new();
    for pair in table.pairs::<LuaValue, LuaValue>() {
        keys.push(pair?.0);
    }
    keys.sort_by(|a, b| match (a, b) {
        (LuaValue::String(a), LuaValue::String(b)) => a.as_bytes().cmp(&b.as_bytes()),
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

/// A value of the script as JSON, or why it has no exact form there.
fn json_of(value: &LuaValue, left: &mut usize, depth: u32) -> Result<Value, String> {
    let mut takes = |size: usize| {
        *left = left
            .checked_sub(size + 1)
            .ok_or("the script returns too much")?;
        Ok::<_, String>(())
    };
    takes(0)?;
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
            takes(text.as_bytes().len())?;
            let text = text.to_str();
            json!(*text.map_err(|_| "the script returns bytes that are no text")?)
        }
        LuaValue::Table(table) => {
            let length = table.raw_len();
            let (mut list, mut named) = (Vec::new(), Map::new());
            for n in 1..=length {
                let value = table.raw_get(n).map_err(|why| why.to_string())?;
                list.push(json_of(&value, left, depth + 1)?);
            }
            let mut keys = 0;
            for pair in table.pairs::<LuaValue, LuaValue>() {
                let (key, value) = pair.map_err(|why| why.to_string())?;
                keys += 1;
                if length == 0
                    && let LuaValue::String(_) = &key
                    && let Value::String(key) = json_of(&key, left, depth)?
                {
                    named.insert(key, json_of(&value, left, depth + 1)?);
                }
            }
            if keys != list.len() + named.len() {
                return Err(
                    "the script returns a table that is neither a list nor has only \
                            names for keys"
                        .into(),
                );
            }
            if named.is_empty() {
                json!(list)
            } else {
                json!(named)
            }
        }
        other => return Err(format!("the script returns a {}", other.type_name())),
    })
}
