//! `cervello mcp`: the review engine behind MCP tools over stdio. stdout
//! belongs to the protocol; diagnostics go to stderr.

mod fence;
mod platform;
mod tools;

pub use cervello_server_client::Client as PlatformClient;
pub use fence::{SERVER_NOTE, UNTRUSTED_NOTE, clean_finding, fenced, fenced_server, render_findings};
pub use platform::Platform;
pub use tools::{CervelloServer, MCP_V1};

use cervello_engine::Engine;
use rmcp::ServiceExt;

/// Serve over stdin/stdout until the client disconnects: the local tools on
/// `engine`'s repository (none started outside a repository), plus the
/// platform tools `ticket`, `session` and `sessions` with a `platform` login.
pub async fn serve_stdio(engine: Option<Engine>, platform: Option<Platform>) -> anyhow::Result<()> {
    let running = CervelloServer::build(engine, platform).serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
