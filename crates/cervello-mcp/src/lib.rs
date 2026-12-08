//! `cervello mcp`: the review engine behind MCP tools over stdio. stdout
//! belongs to the protocol; diagnostics go to stderr.

mod fence;
mod tools;

pub use fence::{UNTRUSTED_NOTE, clean_finding, fenced, render_findings};
pub use tools::{CervelloServer, MCP_V1};

use cervello_engine::Engine;
use rmcp::ServiceExt;

/// Serve `engine`'s repository over stdin/stdout until the client disconnects.
pub async fn serve_stdio(engine: Engine) -> anyhow::Result<()> {
    let running = CervelloServer::new(engine).serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
