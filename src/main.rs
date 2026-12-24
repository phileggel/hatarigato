use std::error::Error;
use std::io;
use std::process;
use std::time::Duration;

use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, transport::stdio};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

struct Hatarigato;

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
    Hatarigato.serve(stdio()).await?.waiting().await?;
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
