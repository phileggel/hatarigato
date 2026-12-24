use std::error::Error;

use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::ServerInitializeError;
use rmcp::{ServerHandler, ServiceExt, transport::stdio};

struct Hatarigato;

impl ServerHandler for Hatarigato {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")),
        )
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    match Hatarigato.serve(stdio()).await {
        Ok(server) => {
            server.waiting().await?;
            Ok(())
        }
        // The client left before it said a word: nothing was asked, so nothing failed.
        Err(ServerInitializeError::ConnectionClosed(_)) => Ok(()),
        Err(why) => Err(why.into()),
    }
}
