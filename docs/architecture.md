# lumina-devtools Architecture

## Purpose

`lumina-devtools` bridges Lumina's in-process inspector, profiler, and tracing primitives to external tools over WebSocket or WASM. It does **not** reimplement inspection — it transports the data that `lumina` core already provides.

## Layer Diagram

```
┌─────────────────────────────────────────────────────────────┐
│                   Inspection Frontends                       │
│                                                             │
│  Lumina Builder ─── live tree, property inspector,          │
│                     bidirectional highlight                 │
│                                                             │
│  lumina-mcp ─────── AI agent automation, screenshots,       │
│                     frame profiling, continuity checks      │
│                                                             │
│  Browser Extension ─ "Lumina" DevTools panel for            │
│                      WASM-targeted apps                     │
│                                                             │
│  In-app Overlay ──── F12 toggle (lumina / lumina-ui,        │
│                      does not require this crate)           │
└────────────────────────────┬────────────────────────────────┘
                             │ consume
┌────────────────────────────┴────────────────────────────────┐
│                      Transport Layer                         │
│                  lumina-devtools (this crate)                │
│                                                             │
│  protocol ────────── WidgetSnapshot, InspectorCommand,      │
│                      ProtocolMessage, WireFrameCapture      │
│                                                             │
│  websocket ───────── Local WS server on background thread   │
│                      (default port 9229, native)            │
│                                                             │
│  wasm_websocket ──── Reverse-connect WS client (`wasm32`,   │
│                      auto-reconnect backoff)                │
│                                                             │
│  input_replay ────── SyntheticInput → winit / Lumina events │
│                                                             │
│  tracing_forwarder ─ tracing Layer → SpanOpen/Close/Event   │
│                                                             │
│  mcp ─────────────── lumina-mcp stdio server & app launcher │
│                                                             │
│  wasm_bridge ─────── deprecated wasm-bindgen exports        │
└────────────────────────────┬────────────────────────────────┘
                             │ uses
┌────────────────────────────┴────────────────────────────────┐
│                        lumina core                           │
│                                                             │
│  Inspector ───────── hover/select state, overlay quads      │
│  ViewTree ────────── snapshot, rendered bounds, overlays    │
│  Accessibility ───── roles, labels, states (AccessKit)      │
│  Profiler / Capture ─ FrameCapture, FrameProfile, overlays  │
│  ContinuityRecorder ─ painted-region jump detection         │
└─────────────────────────────────────────────────────────────┘
```

## Protocol

All messages are JSON tagged by `"type"`. The protocol is intentionally small — focused on Lumina's view tree, input replay, and render telemetry rather than replicating Chrome DevTools Protocol.

### Message Flow

```
Tool → App:  ProtocolMessage::Command (RequestSnapshot, Highlight, Select,
             ClearSelection, SetProperty, InjectInput, Resize, CaptureScreenshot,
             EnableFrameCapture/Tracing, SetDebugOverlay, Continuity)

App → Tool:  ProtocolMessage::Snapshot (full tree per rendered frame while connected)
             ProtocolMessage::SelectionChanged (in-app pick / selection change)
             ProtocolMessage::FrameCapture / SpanOpen / SpanClose / TracingEvent
             ProtocolMessage::WindowInfo / InputAck / Screenshot / ContinuityReport
```

### Port Convention

Default port `9229` (matches the Node.js inspector convention). Configurable via `DevToolsServer::new(port)`, `lumina_ui::AppBuilder::devtools_port(port)`, or the `LUMINA_DEVTOOLS_PORT` environment variable (which overrides configured defaults at launch and is set by `lumina-mcp`'s `launch(port: ...)` parameter).

## Modules

### `protocol`

Transport-agnostic message types. No I/O, no threads — just `serde` types.

- `WidgetSnapshot` — recursive tree node with `id`, `type_name`, `display_label`, `bounds`, `padding`, `margin`, optional accessibility/focus attributes, and `children`
- `InspectorCommand` — inbound tool commands (inspection, telemetry toggles, debug overlay, window queries/resize, input injection, screenshots, continuity recording)
- `WireFrameCapture` / `WireFrameProfile` — per-frame compositor pass counts, GPU pass timings, CPU phase spans, damage area, delta buffer uploads, and text-cache statistics
- `ProtocolMessage` — tagged union of every message on the wire in both directions

### `websocket`

WebSocket server adapter (feature: `websocket`, on by default).

- Spawns a background thread listening on `127.0.0.1:{port}` and upgrades connections via `tungstenite`
- Broadcasts full snapshots via channel only while at least one client is connected, skipping internal highlight overlays (`__devtools_highlight`, `__inspector_highlight`)
- Invokes the app's wake hook when a client connects, when a command arrives, and when the last client disconnects (so an idle app immediately sends an initial snapshot, processes commands, or clears stale remote highlights)
- Handles server-level commands (`InjectInput`, `Resize`, `CaptureScreenshot`, frame capture/tracing toggles, debug overlay, continuity) internally inside `drain_input()` / `tick()` while preserving inspector commands (`Highlight`, `Select`, `ClearSelection`, `SetProperty`, `RequestSnapshot`) in a queue drained via `drain_inspector_commands()` or `process_commands()`
- Exposes `connected_clients()` and `broadcast_selection(Option<u64>)` for bidirectional selection sync

### `input_replay`

Expands `SyntheticInput` (window-content logical coordinates) into `winit::event::WindowEvent`s for pointer/wheel input and Lumina `TextInputEvent`s for keyboard/text input, scaled by the renderer's display scale factor.

### `tracing_forwarder`

A `tracing_subscriber::Layer` that serializes spans and events into `SpanOpen`, `SpanClose`, and `TracingEvent` messages over a bounded channel so tracing never blocks the render loop. Installed automatically by `DevToolsServer::start_with_tracing()`.

### `mcp`

The `lumina-mcp` binary (feature: `mcp`). Manages launching an app on a chosen port, connecting over WebSocket, injecting input, reading back screenshots, recording continuity, and summarizing frame/tracing snapshots for AI agents.

### `wasm_websocket`

Browser reverse-connect WebSocket client (feature: `wasm-websocket`, off by default).

- Browsers cannot bind a listening TCP socket, so `WasmDevToolsClient` dials out via `web_sys::WebSocket` to a listening desktop tool (such as Lumina Builder's **Listen for Browser** mode on `ws://127.0.0.1:9229`)
- Resolves its target from `?devtools=<port|url|off>` → `AppBuilder::devtools_url` → `ws://127.0.0.1:<port|9229>`
- Retries with capped exponential backoff (1s → 5s), invokes the app's wake hook on open/message/close, and mirrors `DevToolsServer`'s full frame-loop surface (`drain_input`, `drain_inspector_commands`, `send_node_style`, `broadcast_selection`, continuity recording, async swapchain PNG screenshots, and `tick`) so `lumina-ui` drives both desktop and browser devtools — including `lumina-mcp`'s `listen` tool — through the same path

### `wasm_bridge` *(deprecated)*

WASM/JS bridge adapter (feature: `wasm-bridge`, off by default, deprecated in favor of `wasm_websocket` and scheduled for removal in `0.3.0`).

- `#[wasm_bindgen]` exports for reading the widget tree and sending commands from browser DevTools extensions
- Only compiled on `wasm32` targets

## Integration with Lumina Apps

`lumina-ui` apps get full integration automatically by enabling the `devtools` feature (`cargo run --features devtools`). Standalone `lumina` apps opt in directly:

```rust
use lumina_devtools::{DevToolsServer, InjectedInput};

let mut devtools = DevToolsServer::new(9229);
devtools
    .start_with_tracing()
    .expect("failed to start devtools server");

// Top of frame:
for input in devtools.drain_input(Some(&mut renderer)) {
    match input {
        InjectedInput::Window(event) => { /* window_event handler */ }
        InjectedInput::Text(event) => {
            renderer.dispatch_text_input(&mut view_tree, event);
        }
    }
}
for cmd in devtools.drain_inspector_commands() {
    /* handle Highlight / Select / ClearSelection / SetProperty */
}

// After rendering:
devtools.tick(&view_tree, Some(&mut renderer));
```

This is strictly opt-in. Apps built without `lumina-devtools` have zero overhead.

## HTML Equivalence

| HTML / Browser DevTools     | Lumina Equivalent                                                |
|-----------------------------|------------------------------------------------------------------|
| DOM tree (Elements panel)   | `WidgetSnapshot` tree via protocol                               |
| Computed box model          | `WidgetSnapshot` / `InspectorData` bounds, padding, and margin   |
| Live CSS editing            | `InspectorCommand::SetProperty` *(wire-reserved, not yet wired)* |
| Event handlers              | Signal-native handlers exported by Lumina Builder                |
| Accessibility tree          | Lumina a11y attributes carried directly on `WidgetSnapshot`      |
| "Inspect Element" highlight | In-app F12 inspector, `Highlight` / `Select`, `SelectionChanged` |
| Performance & Layers panels | `FrameCapture` / `WireFrameProfile` + `SetDebugOverlay`          |
| Console / Logs              | `TracingForwarder` (`SpanOpen`, `SpanClose`, `TracingEvent`)     |
| View Source                 | Lumina Builder's Rust code export                                |
