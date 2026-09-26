# Lumina DevTools

Remote inspection and debugging for [Lumina](https://github.com/lumina-rs/lumina) UIs.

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

// At the top of each frame, before layout — replay input that tools
// (such as the MCP server) injected, through your normal event path:
for input in devtools.drain_input(Some(&mut renderer)) {
    match input {
        InjectedInput::Window(event) => { /* your winit window_event handler */ }
        InjectedInput::Text(event) => { renderer.dispatch_text_input(&mut view_tree, event); }
    }
}

// After rendering:
devtools.tick(&view_tree, Some(&mut renderer));
```

Then connect from Lumina Builder (or any WebSocket client) at `ws://localhost:9229`.

## MCP server

`lumina-mcp` (feature `mcp`) lets an AI agent launch, inspect, drive, and
screenshot a Lumina app. Interaction never touches the OS input stack or
needs the window's position on screen, so it works the same on Wayland, X11,
macOS, and Windows:

- **Input** (`click`, `hover`, `type_text`, `press_key`, `scroll`) is sent
  over the protocol in window-content coordinates and replayed by the app
  through its own event path. A tool call returns once the app has
  dispatched the input and rendered a frame.
- **Window screenshots** are read back from the app's swapchain by the app
  itself — exact window content, no decorations, no overlapping windows. If
  the surface cannot be read back, the OS captures the screen instead,
  cropped to the window where the platform reports a position.
- **Full-screen screenshots** (`full_screen: true`) go through the OS. On
  Linux the XDG desktop portal is asked first — it works on every Wayland
  compositor and on X11 — then `spectacle` (KDE), `gnome-screenshot`,
  `grim` (wlroots), and ImageMagick's `import` (X11) in turn. macOS uses
  `screencapture`. The first portal use may show a permission prompt; if
  nobody answers it within 15 seconds the fallbacks run.

- **Continuity** (`check_continuity`) performs one interaction while the
  app records where every view is painted on each frame, and reports each
  region whose position, size, zoom, scroll or opacity jumped instead of
  moving. A jump beside something that moved continuously is the design
  guide's "a change moves as one thing" failure, found without anyone
  watching for it. The report is text, so it is cheap to run after every
  interaction a walkthrough makes.

Nothing X11-specific is required on Linux.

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
- **WindowInfo** — content-area size and scale (position too, where the platform exposes one)
- **InputAck** — an `InjectInput` was replayed and a frame rendered, or rejected with a reason
- **Screenshot** / **ScreenshotFailed** — the frame read back from the swapchain as PNG, or why it could not be
- **ContinuityRecordingStarted** / **ContinuityReport** / **ContinuityFailed** — a continuity recording sampled its baseline; what it found; or why it could not report

### Tool → App

- **Command** — `RequestSnapshot`, `Highlight`, `Select`, `ClearSelection`, `SetProperty`, `Resize`, `RequestWindowInfo`, `InjectInput`, `CaptureScreenshot`, `StartContinuityRecording`, `StopContinuityRecording`

See [docs/protocol.md](docs/protocol.md) for message format details and examples.

## Features

| Feature | Default | Description |
|---------|---------|-------------|
| `websocket` | yes | WebSocket server for LAN/localhost inspection |
| `wasm-bridge` | no | `wasm-bindgen` exports for browser DevTools extensions |
| `mcp` | no | `lumina-mcp` binary: MCP server for AI agents (launch, inspect, drive, screenshot) |

## Building

```bash
cargo build
```

Requires a sibling checkout of `lumina` at `../lumina`.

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
