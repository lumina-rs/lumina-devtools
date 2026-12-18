//! MCP server for AI agent interaction with Lumina apps.
//!
//! Provides tools for agents to inspect widget trees, replay input into
//! the app over the devtools protocol, and capture screenshots of running
//! Lumina applications.

mod app_launcher;
mod screenshot;
mod server;
#[doc(hidden)]
pub mod ws_client;

pub use server::LuminaMcpServer;
