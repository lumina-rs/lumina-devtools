# AGENTS.md

This file provides guidance to coding agents working with code in this repository.

## Project Overview

`lumina-devtools` is a transport layer that exposes Lumina's in-process inspector API to external tools over WebSocket or WASM bridge. It does not reimplement inspection — it bridges the data that `lumina` core already provides (`Inspector`, `InspectorData`, `ViewTree` query APIs) to frontends like Lumina Builder, browser DevTools extensions, or CLI debuggers.

## Build & Run

```bash
cargo build                          # build (library crate, no binary)
cargo test                           # run tests
cargo clippy                         # lint
cargo fmt --check                    # check formatting
cargo check --no-default-features --features wasm-websocket,debug-overlay --target wasm32-unknown-unknown  # WASM reverse-WS client
cargo check --no-default-features --features wasm-bridge --target wasm32-unknown-unknown   # WASM bridge
```

**Requires sibling checkout** of `lumina` at `../lumina` (path dependency in Cargo.toml).

Rust edition 2024, minimum toolchain version 1.94.

## Architecture

```
Frontends (Lumina Builder, browser extension, CLI)
    │
    ▼
lumina-devtools (this crate)
├── protocol    ── WidgetSnapshot, InspectorCommand, ProtocolMessage
├── websocket      ── WebSocket server on background thread (feature: websocket, default)
├── wasm_websocket ── browser reverse-connect WebSocket client (feature: wasm-websocket, off by default)
└── wasm_bridge    ── deprecated wasm-bindgen exports (feature: wasm-bridge, off by default; use `wasm_websocket`)
    │
    ▼
lumina core (Inspector, ViewTree, InspectorData, WidgetSnapshot, InspectorCommand)
```

### Module Responsibilities

- **`protocol`** — Transport-agnostic JSON message types. No I/O, no threads, just serde types. This is the contract between apps and tools.
- **`websocket`** — Local WebSocket server (default port 9229). Spawns a background thread, communicates with the main render loop via channels. Uses `tungstenite`. `tick` sends a full snapshot every rendered frame while a tool is connected and builds none while nobody is; the tree is never sent as diffs (a rebuild gives every view a new id, so frames could not be matched). Also queues input injected by tools; the app replays it via `DevToolsServer::drain_input` and acknowledges it on the next `tick`.
- **`input_replay`** — Expands `SyntheticInput` (window-content coordinates) into winit `WindowEvent`s for pointer/wheel input and Lumina `TextInputEvent`s for keys (winit key events cannot be constructed outside winit).
- **`mcp`** — The `lumina-mcp` binary. Drives the app purely over the protocol: no OS-level input automation, no window positions. Supports dialing desktop apps (`connect`/`launch`) and binding a local WebSocket listener (`listen`, default `127.0.0.1:9229`, auto-reattaching across browser reloads) so browser (`wasm32`) apps can reverse-connect directly without `lumina-builder`. Window screenshots come from the app's own swapchain readback (`Renderer::request_screenshot`, async on `wasm32`); full-screen screenshots ask the XDG portal first, then `spectacle`, `gnome-screenshot`, `grim`, `import`. This is what keeps it working on Wayland and in browsers, where window positions do not exist and XTest injection is compositor-dependent.
- **`wasm_websocket`** — Reverse-connect `web_sys::WebSocket` client (`WasmDevToolsClient`) with capped exponential backoff, `?devtools=<port|url|off>` URL resolution, synthetic input replay (`drain_input`), continuity recording, and async swapchain screenshots, allowing browser-hosted Lumina apps to connect out to Lumina Builder's **Listen for Browser** mode or `lumina-mcp`'s `listen` tool over the same JSON protocol.
- **`wasm_bridge`** *(deprecated, scheduled for removal in `0.3.0`)* — Exposes inspector API to JavaScript via `wasm-bindgen` for browser DevTools extensions; superseded by `wasm_websocket`. Only compiled on `wasm32` targets.

### Key Types

- `WidgetSnapshot` — recursive tree node: id, type_name, display_label, bounds, padding, margin, children
- `InspectorCommand` — inbound from tools: `RequestSnapshot`, `Highlight`, `Select`, `ClearSelection`, `SetProperty`, `Resize`, `RequestWindowInfo`, `InjectInput`, `CaptureScreenshot`, `StartContinuityRecording`, `StopContinuityRecording`
- `SyntheticInput` — the input an `InjectInput` carries: pointer move/down/up/click, wheel scroll, key press, text
- `ProtocolMessage` — tagged union of every message on the wire, both directions

### Relationship to Sibling Crates

- **`lumina`** — provides `Inspector`, `InspectorData`, `ViewTree` query APIs, `WidgetSnapshot`, `InspectorCommand` (in `src/tools/inspector_protocol.rs`). This crate re-exports and transports those types.
- **`lumina-builder`** — primary consumer. Its "live connect" mode connects to a running app via the WebSocket adapter to show the live widget tree and enable bidirectional inspection.
- **`lumina-ui`** — optional dependent: its `devtools` feature starts this server in the app runner and ticks it every rendered frame.

## Dependencies

- `lumina` — local path dependency (`../lumina`), provides inspector types and ViewTree
- `serde` / `serde_json` — protocol serialization
- `tungstenite` — WebSocket implementation (feature-gated on `websocket`)
- `winit` — constructing replayed pointer events (feature-gated on `websocket`)
- `ashpd` — XDG desktop portal client for full-screen capture on Linux (feature-gated on `mcp`)
- `wasm-bindgen` — JS interop (feature-gated on `wasm-bridge`, wasm32 only)
- `log` — logging

## Design Constraints

- All protocol types must be `Serialize + Deserialize` and transport-agnostic
- The WebSocket server must never block the main render thread (background thread + channels)
- Default port 9229 (matches Node.js inspector convention), configurable via `DevToolsServer::new(port)`
- Zero overhead for apps that don't depend on this crate — inspection is strictly opt-in

## Working Style

**When you find an adjacent fix the current task actually depends on, do it inline.** Reflexive deferral — fragmenting a small, load-bearing fix into a TODO or follow-up plan to keep the current change "pure" — is its own failure mode, opposite to scope creep but no less wasteful. Quantify before you defer: count the lines, name the concepts. If the adjacent work is small, bounded, and required for the task to function end-to-end, it *is* part of the task. The cost of doing it now is small; the cost of context-switching back later — re-reading the code, re-deriving the design, re-loading the bug into your head — is almost always larger than the work itself. Disclose what you did and offer to split the commit if review hygiene matters.

## Git Worktrees

**Worktrees must be created in `<workspace>/` as siblings to the real project directories.** The projects depend on each other by relative path: `lumina` needs `../fontdf`, `lumina-ui` needs `../lumina` and `../lumina-devtools`, `lumina-builder` needs `../lumina` and `../lumina-ui`, `lumina-devtools` needs `../lumina`, and `lumina-website/demo` reaches two levels up for `lumina` and `lumina-ui`. A worktree in a nested or unrelated directory breaks those paths and the project won't compile.

## Commits

No `Co-Authored-By:` or `Claude-Session:` trailers on commits in this repo. That
the code is AI-written is stated deliberately and in one place — the "AI built,
human stewarded" section of the README, and the site's `/ai.html` — rather than
scattered through commit metadata, and a session URL is account-scoped metadata
that does not belong in a public history. Write the message as the author of the
change.

Keep `CHANGELOG.md` `## [Unreleased]` current: every user-visible feature, fix,
or breaking change gets a bullet under `## [Unreleased]` (`### Breaking`,
`### Added`, `### Changed`, or `### Fixed`) in the same commit. Skip purely
internal chores, CI tweaks, and refactors.

Keep documentation in sync as part of the same task (never wait to be asked):
- **Rustdoc & README:** update rustdoc on new or changed protocol types, MCP
  tools, and feature flags, plus `README.md` (tool table, CLI flags, transport
  modes).
- **Website (`../lumina-website`):** when adding or changing user-facing MCP
  tools, Live Connect modes, or setup flags, update `docs/getting-started.html`
  and `docs-src/builder/live-connect.md` in `../lumina-website` and run
  `./build.sh docs`. Skip internal refactors and narrow bugfixes.
