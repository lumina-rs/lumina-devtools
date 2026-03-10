//! MCP server binary for Lumina devtools.
//!
//! Agents connect via stdio to inspect and interact with Lumina apps.
//!
//! Usage:
//!   cargo run --features mcp --bin lumina-mcp

use anyhow::Result;
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    // MCP protocol uses stdout; all logs go to stderr
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();

    tracing::info!("Starting Lumina MCP server");

    let server = lumina_devtools::mcp::LuminaMcpServer::new()?;
    let service = server.serve(stdio()).await?;
    service.waiting().await?;

    Ok(())
}
