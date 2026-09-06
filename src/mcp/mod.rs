//! MCP server for AI agent interaction with Lumina apps.
//!
//! Provides tools for agents to inspect widget trees, replay input into
//! the app over the devtools protocol, and capture screenshots of running
//! Lumina applications.

pub mod app_launcher;
pub mod screenshot;
pub mod server;
pub mod ws_client;

pub use server::LuminaMcpServer;
