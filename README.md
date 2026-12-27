# Lumina DevTools

Remote inspection, profiling, and automation transport for [Lumina](https://github.com/lumina-rs/lumina) UIs.

Lumina DevTools bridges Lumina's in-process inspector, profiler, and tracing primitives to external tools over WebSocket (native server or browser WASM reverse-connect). Connect from Lumina Builder, an AI agent via `lumina-mcp`, or any WebSocket client to inspect live widget trees, highlight elements bidirectionally, capture frame telemetry, and drive the UI without OS input automation.

## What it does

- **Live widget tree inspection** — streams full `WidgetSnapshot` trees (bounds, padding, margin, accessibility attributes, and focus) after every rendered frame while a client is connected, and builds no snapshots when nobody is connected
- **Bidirectional highlight & selection** — accepts remote `Highlight`, `Select`, and `ClearSelection` commands and broadcasts `SelectionChanged` back to tools when the user picks elements in the running app
- **Frame profiling & GPU debug overlays** — streams compositor `FrameCapture` + CPU/damage/text-cache `WireFrameProfile` telemetry (`get_frame_stats`, plus per-pass GPU timestamps with the opt-in `gpu-profiler` feature) and switches GPU debug overlay modes (`debug-overlay` feature)
- **Structured tracing & binary flight recorder (`trace-capture`)** — forwards live spans/events (`TracingForwarder`), or records a bounded in-memory binary ring buffer (`TraceRingLayer` / `.lumina-trace` v1) with zero WebSocket or `tokio` dependencies, indexed analytics (`TraceSession`), and Perfetto / Chrome Trace JSON export (`export_chrome_trace_json`)
- **Protocol-driven input, screenshots, and motion continuity** — replays pointer/wheel/keyboard input in window-content coordinates, reads back swapchain PNG screenshots, and checks motion continuity across interactions
- **Browser WASM reverse-connect (`wasm-websocket`)** — `WasmDevToolsClient` dials out from browser-hosted Lumina apps to a listening desktop tool (such as Lumina Builder's **Listen for Browser** mode) with automatic reconnect backoff and `?devtools=<port|url|off>` overrides

## Quick Start

Apps built on `lumina-ui` with `--features devtools` wire devtools automatically: on desktop they start `DevToolsServer` on port `9229` by default (`AppBuilder::devtools_port(port)` or `LUMINA_DEVTOOLS_PORT`), and on `wasm32` they start `WasmDevToolsClient` dialing `ws://127.0.0.1:9229` (`AppBuilder::devtools_url(url)` or `?devtools=<port|url|off>`) to attach to Lumina Builder's **Listen for Browser** mode.

For custom `lumina` apps integrating `lumina-devtools` directly:

```toml
[dependencies]
lumina-devtools = "0.3"
```

```rust
use lumina_devtools::{DevToolsServer, InjectedInput, InspectorCommand};

// During setup (starts the WebSocket server and installs TracingForwarder):
let mut devtools = DevToolsServer::new(9229);
devtools
    .start_with_tracing()
    .expect("failed to start devtools server");
devtools.set_wake_hook(|| { /* wake idle event loop, e.g. window.request_redraw() */ });

// Top of each frame, before layout — replay tool-injected input and drain
// remote inspector commands (Highlight, Select, ClearSelection, RequestNodeStyle,
// SetProperty, ClearProperty, ClearAllProperties):
for input in devtools.drain_input(Some(&mut renderer)) {
    match input {
        InjectedInput::Window(event) => { /* your winit window_event handler */ }
        InjectedInput::Text(event) => {
            renderer.dispatch_text_input(&mut view_tree, event);
        }
    }
}
for cmd in devtools.drain_inspector_commands() {
    match cmd {
        InspectorCommand::Highlight { id } => { /* show hover box */ }
        InspectorCommand::Select { id } => { /* show selection box */ }
        InspectorCommand::ClearSelection => { /* clear highlight */ }
        _ => {}
    }
}

// When the user picks an element in-app (e.g. F12 inspector):
devtools.broadcast_selection(selected_id);

// After rendering:
devtools.tick(&view_tree, Some(&mut renderer));
```

Then connect from Lumina Builder, `lumina-mcp`, or any WebSocket client at `ws://127.0.0.1:9229`.

### Lightweight Flight-Recorder Tracing (Plain `lumina-engine` Apps)

Apps built directly on `lumina-engine` (without `lumina-ui` or a WebSocket server) can capture compact binary `.lumina-trace` dumps using the zero-WebSocket `trace-capture` feature:

```toml
[dependencies]
lumina-devtools = { version = "0.3", default-features = false, features = ["trace-capture"] }
```

```rust
use lumina_devtools::trace::{TraceRingConfig, install_flight_recorder};

let recorder = install_flight_recorder(
    TraceRingConfig::default().with_app_name("my-engine-app"),
)?;
// AppLoop enters `lumina.frame` automatically; custom loops can call `lumina::trace_frame_span`.
// On a hotkey or anomaly trigger:
recorder.dump_to_file("capture.lumina-trace")?;
```

Open `.lumina-trace` files in Lumina Builder's Live Connect **Trace Scope** tab, or export them to Perfetto / Chrome Trace JSON with `lumina_devtools::trace::export_chrome_trace_json(&capture.into_session())`.

## MCP server

`lumina-mcp` (feature `mcp`) lets an AI agent launch, inspect, drive, profile, and screenshot a Lumina app. Interaction never touches the OS input stack or needs the window's position on screen, so it works the same on Wayland, X11, macOS, and Windows:

- **Launch, connect, listen & windows** — `launch` (targets an `example`, `bin`, or default binary with optional `features`, `project_dir`, and `port` propagated via `LUMINA_DEVTOOLS_PORT`), `connect` (attaches to any `ws://` URL), `listen` (binds a local WebSocket listener on `127.0.0.1:9229` by default so browser/WASM Lumina apps built with `--features devtools` can dial in and be inspected, driven, continuity-checked, and screenshotted directly, automatically re-attaching across page reloads), `list_windows`, `select_window`, `list_elements` (with optional `window_id`), and `wait_for_idle`.
- **Input & batching** — `click`, `drag`, `hover`, `type_text`, `press_key`, `scroll`, `resize`, and `batch` (multi-step sequences including `list_windows`/`select_window` with optional `capture_frames: true` profiling). Input travels in window-content logical coordinates and is replayed through the app's own event path; each call returns once the app has dispatched the input and rendered a frame.
- **Window screenshots** (`screenshot`) — read back from the app's swapchain by the app itself (exact window content, no decorations, no overlapping windows). Pass optional `window_id` to select and capture a specific open window in multi-window apps. If the surface cannot be read back, the OS captures the screen instead, cropped to the window where the platform reports a position.
- **Full-screen screenshots** (`full_screen: true`) — captured through the OS. On Linux the XDG desktop portal is asked first (Wayland and X11), then `spectacle` (KDE), `gnome-screenshot`, `grim` (wlroots), and ImageMagick's `import` (X11) in turn. macOS uses `screencapture`. If the portal does not answer within 15 seconds, the fallbacks run.
- **Continuity** (`check_continuity`) — performs one interaction while the app records where every view is painted on each frame, and reports each region whose position, size, zoom, scroll, or opacity jumped instead of moving. A jump beside something that moved continuously flags a visual discontinuity as plain text without needing screenshots.
- **Profiling, overlays & tracing** — `get_frame_stats` (GPU/CPU phase percentiles, damage area, delta uploads, text-cache hit rate, plus optional raw JSONL dump), `set_debug_overlay` (`none`, `z_index`, `render_layer`, `material_id`, `wireframe`), `get_tracing_snapshot` (buffered spans and events), and binary flight-recorder trace diagnostics (`capture_trace`, `summarize_trace` with optional A/B baseline diff, and `inspect_trace_frame`).

Nothing X11-specific is required on Linux.

### Connecting an AI coding agent

1. Add an opt-in `devtools` feature to your `lumina-ui` app's `Cargo.toml` (so debug/agent runs start `DevToolsServer` on port `9229` while release binaries stay lean):

```toml
[features]
devtools = ["lumina-ui/devtools"]
```

2. Install `lumina-mcp` and register it with your MCP client:

```bash
cargo install lumina-devtools --features mcp

# Claude Code
claude mcp add lumina -- lumina-mcp
```

Or commit a project-local `.mcp.json`:

```json
{
  "mcpServers": {
    "lumina": {
      "command": "lumina-mcp"
    }
  }
}
```

3. Add a short note in your project's `CLAUDE.md` or `AGENTS.md` so the agent knows to use it:

```markdown
Use the `lumina` MCP server to test UI changes live: call `launch` with
`features: ["devtools"]` (or `connect` to a running `cargo run --features devtools`
app), inspect with `list_elements`, drive flows with `click`/`type_text`/`press_key`,
and verify with `screenshot`, `check_continuity`, and `get_frame_stats`.
```

## Architecture

```
Frontends (Lumina Builder, lumina-mcp, CLI)
    │
    ▼
lumina-devtools (this crate)
├── protocol          ── transport-agnostic JSON message types (public)
├── websocket         ── native background-thread WebSocket server (default port 9229)
├── wasm_websocket    ── browser reverse-connect WebSocket client (`wasm32`)
├── tracing_forwarder ── tracing_subscriber Layer forwarding spans & events
└── internal: input_replay (winit/Lumina event expansion) & mcp (`lumina-mcp` binary)
    │
    ▼
lumina-engine core (Inspector, ViewTree, InspectorData, ContinuityRecorder, FrameCapture)
```

See [docs/architecture.md](https://github.com/lumina-rs/lumina-devtools/blob/main/docs/architecture.md) for the full architecture documentation.

## Protocol

All messages are JSON objects tagged by `"type"`.

### App → Tool

- **Snapshot** — full widget tree after every rendered frame while a tool is connected (excluding internal highlight overlays)
- **SelectionChanged** — element selection changed in the running app (`id: u64 | null`)
- **NodeStyle** / **NodeStyleNotFound** — computed style + active live-override snapshot (`LiveStyleSnapshot`) for a requested node, or not-found response
- **FrameCapture** — per-frame compositor pass/GPU timing and optional CPU/damage/upload/text-cache `WireFrameProfile`
- **SpanOpen** / **SpanClose** / **TracingEvent** — forwarded `tracing` spans and log events
- **WindowInfo** — content-area size and scale (position too, where the platform exposes one)
- **WindowList** / **WindowSelected** / **WindowSelectFailed** — open window inventory (`WindowSummary`) and active multi-window target switching confirmation or error
- **InputAck** — an `InjectInput` was replayed and a frame rendered, or rejected with a reason
- **Screenshot** / **ScreenshotFailed** — swapchain frame read back as base64 PNG, or why it failed
- **ContinuityRecordingStarted** / **ContinuityReport** / **ContinuityFailed** — continuity recording baseline ack, analysis report, or error
- **TraceCaptureStarted** / **TraceDump** / **TraceDumpFailed** — binary flight-recorder capture ack, base64 `.lumina-trace` dump payload, or capture/dump error

### Tool → App

- **Command** — `RequestSnapshot`, `Highlight`, `Select`, `ClearSelection`, `RequestNodeStyle`, `SetProperty` (typed `LiveProperty`), `ClearProperty` (`LivePropertyField`), `ClearAllProperties`, `EnableFrameCapture`, `DisableFrameCapture`, `SetDebugOverlay`, `EnableTracing`, `DisableTracing`, `RequestWindowInfo`, `Resize`, `InjectInput`, `CaptureScreenshot`, `StartContinuityRecording`, `StopContinuityRecording`, `StartTraceCapture`, `StopTraceCapture`, `DumpTraceRing`, `ListWindows`, `SelectWindow`

See [docs/protocol.md](https://github.com/lumina-rs/lumina-devtools/blob/main/docs/protocol.md) for wire formats and examples.

## Features

| Feature | Default | Description |
|---------|---------|-------------|
| `websocket` | yes | Local WebSocket server (`DevToolsServer`) and synthetic input replay |
| `trace-capture` | no | Zero-WebSocket binary flight-recorder ring buffer, `.lumina-trace` v1 codec, `TraceSession` analyzer, and Perfetto JSON export |
| `auto-transport` | no | Target-aware transport (`DevToolsServer` on desktop, `WasmDevToolsClient` on `wasm32`) |
| `gpu-profiler` | no | Opt-in per-pass GPU timestamp forwarding (`lumina-engine/gpu-profiler`) into `WireFrameCapture` |
| `wasm-websocket` | no | Browser reverse-connect WebSocket client (`WasmDevToolsClient`) for `wasm32` apps |
| `debug-overlay` | no | Enables `SetDebugOverlay` GPU compositor debug modes (`z_index`, `render_layer`, `material_id`, `wireframe`) |
| `mcp` | no | `lumina-mcp` binary: MCP server for AI agents |

## Installing & Building

Install the MCP server binary from crates.io:

```bash
cargo install lumina-devtools --features mcp
```

Or build from a source checkout:

```bash
cargo build                                  # default library (websocket)
cargo build --release --features mcp --bin lumina-mcp
cargo test --all-features
cargo check --no-default-features --features wasm-websocket,debug-overlay --target wasm32-unknown-unknown
```

## Contributing

Bug reports and feature requests are welcome without a patch — open an [issue](https://github.com/lumina-rs/lumina-devtools/issues). See [CONTRIBUTING.md](CONTRIBUTING.md) for the design constraints every change must keep, how protocol changes are coordinated with lumina, and how to run the end-to-end test.

## AI built, human stewarded

Lumina devtools is written with AI, and stewarded by a person. Direction, architecture,
review, and the decision to merge anything are human, and someone who can say
why the code is there answers for it when it turns out to be wrong.

That is said here rather than left to be inferred from the commit history.
Judge it the way you would judge any dependency you are thinking of taking on:
read the source, run the tests, point it at the thing you actually need to
build. Where it falls short, [open an issue](https://github.com/lumina-rs/lumina-devtools/issues)
and it gets fixed.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <http://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
