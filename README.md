# Lumina DevTools

Remote inspection and debugging for [Lumina](https://github.com/example/lumina) UIs.

Lumina DevTools bridges Lumina's built-in inspector to external tools over the network. Connect from Lumina Builder, a browser DevTools extension, or any tool that speaks the protocol — and get live widget tree inspection, property viewing, and element highlighting for any running Lumina app.

## What it does

- Expose a running Lumina app's widget tree to external tools via WebSocket
- Stream layout changes and tree diffs in real time
- Accept commands from tools to highlight, select, and edit widgets in the running app
- Bridge to JavaScript for browser DevTools extensions (WASM targets)

## Quick Start

Add `lumina-devtools` to your Lumina app:

```toml
[dependencies]
lumina-devtools = { path = "../lumina-devtools" }
```

Start the devtools server in your app:

```rust
use lumina_devtools::DevToolsServer;

// During setup:
let mut devtools = DevToolsServer::new(9229);
devtools.start().expect("failed to start devtools server");

// In your render loop:
devtools.broadcast_snapshot(&view_tree);
devtools.process_commands(|cmd| {
    match cmd {
        InspectorCommand::Highlight { id } => { /* highlight node */ }
        InspectorCommand::Select { id } => { /* select node */ }
        _ => {}
    }
});
```

Then connect from Lumina Builder (or any WebSocket client) at `ws://localhost:9229`.

## Architecture

```
Frontends (Lumina Builder, browser extension, CLI)
    │
    ▼
lumina-devtools (this crate)
├── protocol    ── JSON message types (transport-agnostic)
├── websocket   ── WebSocket server on a background thread
└── wasm_bridge ── wasm-bindgen exports for browser extensions
    │
    ▼
lumina core (Inspector, ViewTree, InspectorData)
```

See [docs/architecture.md](docs/architecture.md) for the full architecture documentation.

## Protocol

All messages are JSON. The protocol is intentionally small.

### App → Tool

- **Snapshot** — full widget tree on connect or on request
- **Event** — incremental diffs: `TreeRebuilt`, `NodeAdded`, `NodeRemoved`, `PropertyChanged`, `LayoutChanged`

### Tool → App

- **Command** — `RequestSnapshot`, `Highlight`, `Select`, `ClearSelection`, `SetProperty`

See [docs/protocol.md](docs/protocol.md) for message format details and examples.

## Features

| Feature | Default | Description |
|---------|---------|-------------|
| `websocket` | yes | WebSocket server for LAN/localhost inspection |
| `wasm-bridge` | no | `wasm-bindgen` exports for browser DevTools extensions |

## Building

```bash
cargo build
```

Requires a sibling checkout of `lumina` at `../lumina`.

## License

MIT OR Apache-2.0
