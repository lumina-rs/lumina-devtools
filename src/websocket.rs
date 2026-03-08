//! WebSocket transport adapter for the inspector protocol.
//!
//! Runs a local WebSocket server that external tools (Lumina Builder,
//! browser extensions, CLI debuggers) connect to for live inspection.
//!
//! # Architecture
//!
//! The server runs on a background thread and communicates with the main
//! render loop via channels. This avoids blocking the UI thread.
//!
//! ```text
//! Main thread                    Background thread
//! ┌──────────┐   channel        ┌──────────────┐   WebSocket    ┌──────┐
//! │ App loop │ ──snapshot──►    │  WS Server   │ ◄──────────►   │ Tool │
//! │          │ ◄──command───    │              │                │      │
//! └──────────┘                  └──────────────┘                └──────┘
//! ```

// TODO: Implement WebSocket server
//
// Implementation plan:
// 1. DevToolsServer::new(port) — creates the server config
// 2. DevToolsServer::start() — spawns a background thread with a TcpListener,
//    upgrades connections to WebSocket via tungstenite
// 3. DevToolsServer::broadcast_snapshot(&ViewTree) — serializes a WidgetSnapshot
//    from the ViewTree and sends to all connected clients
// 4. DevToolsServer::process_commands(callback) — drains the command channel
//    and calls the callback for each InspectorCommand received
// 5. Connection tracking — maintain a list of connected clients, remove on disconnect
