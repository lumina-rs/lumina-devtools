# lumina-devtools Architecture

## Purpose

`lumina-devtools` bridges Lumina's in-process inspector API to external tools over the network or WASM boundary. It does **not** reimplement inspection — it transports the data that `lumina` core already provides.

## Layer Diagram

```
┌─────────────────────────────────────────────────────────┐
│                    Inspection Frontends                  │
│                                                         │
│  Lumina Builder ─── live tree, property inspector,      │
│                     bidirectional highlight              │
│                                                         │
│  Browser Extension ─ "Lumina" DevTools panel for        │
│                      WASM-targeted apps                 │
│                                                         │
│  In-app Overlay ──── F12 toggle (already in lumina,     │
│                      does not need this crate)          │
└───────────────────────────┬─────────────────────────────┘
                            │ consume
┌───────────────────────────┴─────────────────────────────┐
│                    Transport Layer                       │
│                    lumina-devtools (this crate)          │
│                                                         │
│  protocol ──────── WidgetSnapshot, InspectorEvent,      │
│                    InspectorCommand, ProtocolMessage     │
│                                                         │
│  websocket ─────── Local WS server on background thread │
│                    (default port 9229)                   │
│                                                         │
│  wasm_bridge ───── wasm-bindgen exports for JS access   │
│                    (WASM targets only)                   │
└───────────────────────────┬─────────────────────────────┘
                            │ uses
┌───────────────────────────┴─────────────────────────────┐
│                    lumina core                           │
│                                                         │
│  Inspector ─────── hover/select state, overlay quads    │
│  InspectorData ─── per-node bounds/padding/margin       │
│  ViewTree ──────── node_at, get_bounds, get_computed_*  │
│                    get_display_label, get_view_path     │
│  Accessibility ─── roles, labels, states (via AccessKit)│
└─────────────────────────────────────────────────────────┘
```

## Protocol

All messages are JSON. The protocol is intentionally small — not trying to replicate Chrome DevTools Protocol.

### Message Flow

```
Tool → App:  InspectorCommand (RequestSnapshot, Highlight, Select, SetProperty)
App → Tool:  ProtocolMessage::Snapshot (full tree on connect or on request)
App → Tool:  ProtocolMessage::Event (incremental diffs as UI changes)
```

### Port Convention

Default port `9229` (matches Node.js inspector convention). Configurable via `DevToolsServer::new(port)`.

## Modules

### `protocol`

Transport-agnostic message types. No I/O, no threads — just `serde` types.

- `WidgetSnapshot` — recursive tree node with id, type, label, bounds, padding, margin, children
- `InspectorEvent` — diffs: `TreeRebuilt`, `NodeAdded`, `NodeRemoved`, `PropertyChanged`, `LayoutChanged`
- `InspectorCommand` — inbound: `RequestSnapshot`, `Highlight`, `Select`, `ClearSelection`, `SetProperty`
- `ProtocolMessage` — tagged union wrapping commands, snapshots, and events

### `websocket`

WebSocket server adapter (feature: `websocket`, on by default).

- Spawns a background thread with a TCP listener
- Upgrades connections via `tungstenite`
- Main thread sends snapshots/events via channel, receives commands via channel
- Tracks connected clients, cleans up on disconnect

### `wasm_bridge`

WASM/JS bridge adapter (feature: `wasm-bridge`, off by default).

- `#[wasm_bindgen]` exports for `get_widget_tree()`, `send_command()`, `subscribe_events()`
- Lets browser extensions read the widget tree from a canvas-rendered Lumina app
- Only compiled on `wasm32` targets

## Integration with Lumina Apps

An app opts into remote inspection by adding `lumina-devtools` as a dependency and starting the server:

```rust
use lumina_devtools::DevToolsServer;

let mut devtools = DevToolsServer::new(9229);
devtools.start().expect("failed to start devtools server");

// In render loop:
devtools.broadcast_snapshot(&view_tree);
devtools.process_commands(|cmd| { /* handle */ });
```

This is strictly opt-in. Apps without `lumina-devtools` have zero overhead.

## HTML Equivalence

| HTML / Browser DevTools     | Lumina Equivalent                              |
|-----------------------------|------------------------------------------------|
| DOM tree (Elements panel)   | `WidgetSnapshot` tree via protocol             |
| Computed styles             | `InspectorData` bounds/padding/margin          |
| Live CSS editing            | `InspectorCommand::SetProperty`                |
| Event listeners panel       | Message enum + wired events (Lumina Builder)   |
| Accessibility tree          | Lumina a11y tree (unified with inspector data) |
| "Inspect Element" hover     | In-app overlay (F12) or `Highlight` command    |
| View Source                 | Lumina Builder's code export                   |
| Network/Performance panels  | Future: profiling layer on inspector API       |
