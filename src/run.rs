//! The command `run`: a script from its file, on a machine of its own, with no client.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use crate::{StartRequest, script, started};

/// The argument that makes this program run a script.
pub const ARGUMENT: &str = "run";

const USAGE: &str = "usage: hatarigato run --tos <file> [--floppy <file>] [--hard-drive <folder>] \
                     [--program <path>] \
                     [--machine <name>] [--memory-kib <size>] [--window true|false] <script.lua> [<value>...]";

/// Start the machine, run the script, write what it returns as one line of JSON, and stop the
/// machine. Dropped before its end, it takes Hatari with it.
pub async fn run(given: impl Iterator<Item = OsString>) -> Result<(), String> {
    let (request, file, values) = asked(given).map_err(|why| format!("{why}\n{USAGE}"))?;
    let text = script::text(&file)?;
    let mut session = Some(started(request).await?);
    let done = script::run(&mut session, &text, &values, &CancellationToken::new()).await;
    let mut fell = None;
    if let Some(hatari) = &mut session {
        fell = hatari.died().await;
        if fell.is_none() {
            fell = hatari.end().await.err();
        }
    }
    let value = done?;
    // Told first: the answer may never be read.
    if let Some(why) = &fell {
        eprintln!("{why}");
    }
    // It waits for whoever reads it, and a signal is still to be heard meanwhile.
    spawn_blocking(move || writeln!(io::stdout(), "{value}"))
        .await
        .map_err(|why| why.to_string())?
        .map_err(|why| format!("the answer was not written: {why}"))?;
    match fell {
        Some(_) => Err("the script ended well, and Hatari did not".into()),
        None => Ok(()),
    }
}

/// The machine, as the tool `start` is asked for it, the file of the script, and what the script
/// is given: a text each, whatever it reads like.
fn asked(
    given: impl Iterator<Item = OsString>,
) -> Result<(StartRequest, PathBuf, Vec<Value>), String> {
    let mut given = given.map(|one| {
        one.into_string()
            .map_err(|one| format!("{}: not UTF-8", Path::new(&one).display()))
    });
    let mut settings = Map::new();
    let file = loop {
        let one = given.next().ok_or("no script is named")??;
        let Some(name) = one.strip_prefix("--") else {
            break one;
        };
        let value = given.next().ok_or(format!("{one} has no value"))??;
        let refused = || format!("{one}: {value} is no value for it");
        let value: Value = match name {
            "memory-kib" => json!(value.parse::<u32>().map_err(|_| refused())?),
            "window" => json!(value.parse::<bool>().map_err(|_| refused())?),
            _ => json!(value),
        };
        if settings.insert(name.replace('-', "_"), value).is_some() {
            return Err(format!("{one} is given twice"));
        }
    };
    let values = given.map(|one| one.map(Value::String));
    let values = values.collect::<Result<_, _>>()?;
    let request = serde_json::from_value(settings.into()).map_err(|why| why.to_string())?;
    Ok((request, file.into(), values))
}
