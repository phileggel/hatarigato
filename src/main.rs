mod hatari;

use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::process;
use std::time::Duration;

use rmcp::handler::server::wrapper::{Json, Parameters};
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router, transport::stdio};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use hatari::{Ended, Hatari, Machine, Settings};

/// What the server holds: the one session, when there is one.
struct Hatarigato {
    session: Mutex<Option<Hatari>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartRequest {
    /// Path of the ROM image (TOS or EmuTOS).
    tos: PathBuf,
    /// Path of a floppy image for drive A. The machine works on a copy: the file is never
    /// changed.
    floppy: Option<PathBuf>,
    /// The machine to emulate. Default: st.
    #[serde(default)]
    machine: Machine,
    /// The size of its memory in KiB, such as 512, 1024, 2048 or 4096. Default: 1024.
    #[serde(default = "one_mib")]
    memory_kib: u32,
    /// Whether Hatari's window is shown. Hidden, no display is needed. Default: true.
    #[serde(default = "shown")]
    window: bool,
}

fn one_mib() -> u32 {
    1024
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

#[tool_router]
impl Hatarigato {
    /// Start Hatari and keep it running between calls, until `stop`. One session at a time.
    #[tool]
    async fn start(
        &self,
        Parameters(request): Parameters<StartRequest>,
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
        // Hatari reads 14 and less as MiB.
        if request.memory_kib <= 14 {
            return Err(format!("memory_kib: {} KiB is no size", request.memory_kib));
        }
        let hatari = Hatari::start(&Settings {
            tos: request.tos,
            floppy: request.floppy,
            machine: request.machine,
            memory_kib: request.memory_kib,
            window: request.window,
        })
        .await?;
        let started = Started {
            hatari: hatari.version.clone(),
            machine: request.machine,
            memory_kib: request.memory_kib,
            window: request.window,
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
        let (ended, status) = hatari.end().await;
        Ok(Json(Stopped { ended, status }))
    }
}

#[tool_handler]
impl ServerHandler for Hatarigato {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        )
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    log();
    let ended = tokio::select! {
        ended = serve() => ended,
        () = nobody_reads() => Err("the client no longer reads the answers".into()),
    };
    if let Err(why) = ended {
        eprintln!("{why}");
        // Not a return: the runtime would first wait for the pending read of stdin.
        process::exit(1);
    }
}

async fn serve() -> Result<(), Box<dyn Error>> {
    let server = Hatarigato {
        session: Mutex::new(None),
    };
    server.serve(stdio()).await?.waiting().await?;
    Ok(())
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
