# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Optional `wasm-websocket` feature and `WasmDevToolsClient` reverse-connect browser WebSocket adapter (`resolve_devtools_url`, `current_browser_devtools_url`) so browser/WASM Lumina apps can connect out to desktop tools such as Lumina Builder's Live Connect listener with automatic reconnect backoff.

## [0.1.0] - 2026-12-17

### Added
- Transport-agnostic JSON inspection protocol (`WidgetSnapshot`, `InspectorCommand`, `ProtocolMessage`, `SyntheticInput`, `WireFrameCapture`, `WireFrameProfile`, `WireDebugOverlayMode`) bridging `lumina-engine`'s in-process inspector to external frontends.
- Background-thread WebSocket server (`DevToolsServer`, default port 9229) with synthetic input replay (`InjectedInput`), live style property editing, frame capture/profiling telemetry, continuity recording, and live `TracingForwarder` with runtime `TracingFilter` level/target updates.
- Optional `wasm-bridge` feature exposing snapshot and command hooks to browser DevTools extensions on `wasm32`.
- Optional `lumina-mcp` binary (`mcp` feature) for driving, screenshotting, and profiling running Lumina apps over MCP.
