# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Deprecated
- `wasm-bridge` feature and `wasm_bridge` module: superseded by `wasm-websocket` (`WasmDevToolsClient`), which provides full protocol parity for browser apps without a custom DevTools extension; scheduled for removal in `0.3.0`.

## [0.2.0] - 2026-12-19

### Changed
- Updated `lumina-engine` dependency to `0.2` (lockstep core stack `0.2` release).

### Added
- Optional `wasm-websocket` feature and `WasmDevToolsClient` reverse-connect browser WebSocket adapter (`resolve_devtools_url`, `current_browser_devtools_url`) with full protocol parity — widget snapshots, live style editing, F12 selection sync, synthetic input replay (`drain_input` / `InjectedInput`), motion continuity recording (`StartContinuityRecording` / `StopContinuityRecording`), and async swapchain PNG screenshots (`CaptureScreenshot`) — plus automatic reconnect backoff.
- `listen` MCP tool on `lumina-mcp` (`port`, `host`, `wait`, `timeout_secs`) binding a local WebSocket listener (loopback `127.0.0.1:9229` by default) so AI agents can attach to, inspect, drive, check continuity on, and screenshot browser (WASM) Lumina apps directly without `lumina-builder`, automatically re-attaching across browser page reloads.

## [0.1.0] - 2026-12-17

### Added
- Transport-agnostic JSON inspection protocol (`WidgetSnapshot`, `InspectorCommand`, `ProtocolMessage`, `SyntheticInput`, `WireFrameCapture`, `WireFrameProfile`, `WireDebugOverlayMode`) bridging `lumina-engine`'s in-process inspector to external frontends.
- Background-thread WebSocket server (`DevToolsServer`, default port 9229) with synthetic input replay (`InjectedInput`), live style property editing, frame capture/profiling telemetry, continuity recording, and live `TracingForwarder` with runtime `TracingFilter` level/target updates.
- Optional `wasm-bridge` feature exposing snapshot and command hooks to browser DevTools extensions on `wasm32`.
- Optional `lumina-mcp` binary (`mcp` feature) for driving, screenshotting, and profiling running Lumina apps over MCP.
