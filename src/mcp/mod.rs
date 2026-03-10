//! MCP server for AI agent interaction with Lumina apps.
//!
//! Provides tools for agents to inspect widget trees, simulate input,
//! and capture screenshots of running Lumina applications.

pub mod app_launcher;
pub mod input;
pub mod screenshot;
pub mod server;
pub mod ws_client;

pub use server::LuminaMcpServer;
