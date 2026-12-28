# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-12-28

### Breaking
- **Bumped MSRV from Rust `1.94` to `1.96`** (matching `lumina-engine 0.4`).
- **SemVer hygiene sweep (`#[non_exhaustive]` across `trace/*` and `mcp`):**
  - Marked all `trace/*` configuration, enum, record, and summary types `#[non_exhaustive]`: `TraceRingConfig`, `TraceAnalyzerConfig`, `TraceBudget`, `DominantPhase`, `AnomalyKind`, `SwimlaneTrack`, `FrameAnomaly`, `LayoutDiffStats`, `GpuPassSummary`, `QuadUploadRecord`, `TextUploadRecord`, `IndexedEvent`, `IndexedSpan`, `StateSwimlaneEvent`, `CustomCounterSample`, `SpanHotspot`, `SpanDiffEntry`, `TraceDiff`, `FrameSummary`, `BaselineStats`, `FrameSpikeInfo`, `CallsiteInfo`, `FieldEntry`, `WireframeNode`, `FrameChunk`, and `TraceCapture`.
  - Added ergonomic `build(impl FnOnce(&mut Self)) -> Self` and `with(mut self, impl FnOnce(&mut Self)) -> Self` helpers on `TraceRingConfig`, `TraceAnalyzerConfig`, `TraceBudget`, and `TraceCaptureMetadata`, plus `new(...)` / `with(...)` constructors on `CallsiteInfo`, `FieldEntry`, `WireframeNode`, `FrameChunk`, and `TraceCapture`.
  - Marked `mcp` errors (`LaunchError`, `ScreenshotError`) and `BatchAction` `#[non_exhaustive]` (`pub mod mcp` remains `#[doc(hidden)]`).

## [0.3.1] - 2026-12-27

### Added
- **Multi-window inspection and screenshot targeting (`protocol`, `websocket`, `wasm_websocket`, `mcp`):** added `WindowSummary` (re-exported at crate root), `InspectorCommand::{ListWindows, SelectWindow}`, and `ProtocolMessage::{WindowList, WindowSelected, WindowSelectFailed}` with matching `DevToolsServer` and `WasmDevToolsClient` helpers (`set_windows`, `take_pending_window_select`, `send_window_selected`, `send_window_select_failed`) plus an automatic single-window `"primary"` fallback for existing apps. Added `list_windows` and `select_window` tools (and matching `batch` actions) plus optional `window_id` targeting on `screenshot` and `list_elements` in `lumina-mcp` while preserving `full_screen: true` OS display capture.

## [0.3.0] - 2026-12-22

### Breaking
- Removed the deprecated `wasm-bridge` Cargo feature and `wasm_bridge` module (superseded by `wasm-websocket` / `WasmDevToolsClient`).
- Removed `gpu-profiler` from `default` features (`default = ["websocket"]`); `gpu-profiler` (`lumina/gpu-profiler`) is now strictly opt-in so default builds do not allocate GPU timestamp query sets or forward per-pass GPU timings unless explicitly enabled.

### Added
- **Binary flight-recorder tracing (`trace` module, opt-in `trace-capture` feature with zero WebSocket/`tokio` deps):** added `TraceRingLayer` + `TraceRecorderHandle` + `install_flight_recorder` for pre-allocated per-frame binary capture (with `DEFAULT_EXCLUDED_TARGET_PREFIXES` dependency filtering and `.include_all_dependencies()` opt-in), deterministic `.lumina-trace` v1 encode/decode (`encode_trace`, `decode_trace`, `fuzz_decode_trace`), indexed `TraceSession` analytics (dominant phase, rolling median baseline, exclusive `self_us`, GPU pass alignment, damage/diff/upload counters, anomaly pins, and state-machine swimlanes), and Perfetto / Chrome Trace Event JSON export (`export_chrome_trace_json`, `write_chrome_trace_json`).
- **Workflow & customization extensions (`trace` module + `DevToolsServer::start_with_trace_config`):** added zero-config user instrumentation (`lumina.swimlane`, `lumina.counter`, `lumina.anomaly`, `lumina.marker` / `TraceRecorderHandle::mark`), `TraceAnalyzerConfig` custom phase rules, `TraceRingConfig::on_frame_spike` auto-snapshot hitch triggers, `TraceRecorderHandle::install_panic_dump`, privacy-safe `TraceCapture::redact_strings` (`dump_redacted_to_bytes` / `dump_redacted_to_file`), aggregated `TraceSession::hotspots()`, A/B `TraceSession::diff_against(&baseline)`, and headless CI `TraceSession::check_budget(&TraceBudget)` assertions.
- **Structured MCP trace tools (`mcp` feature):** added `capture_trace`, `summarize_trace` (with optional A/B baseline diff), and `inspect_trace_frame` to `lumina-mcp`, backed by `DevToolsClient::{start_trace_capture, stop_trace_capture, dump_trace_ring}`.
- **Remote trace dump protocol messages & target-aware `auto-transport` feature:** added `InspectorCommand::{StartTraceCapture, StopTraceCapture, DumpTraceRing}` and `ProtocolMessage::{TraceCaptureStarted, TraceDump, TraceDumpFailed}` wired through `DevToolsServer` and `WasmDevToolsClient`, plus `WasmDevToolsClient::trace_recorder()`.

## [0.2.2] - 2026-12-21

### Added
- **Protocol fuzz target & stable corpus replay (`fuzz/fuzz_targets/fuzz_protocol_decode.rs`, `tests/fuzz_corpus_replay.rs`, `.github/workflows/fuzz.yml`):** isolated `cargo-fuzz` target (excluded from crates.io tarballs) exercising raw WebSocket frame decoding and `input_replay::expand`, checked-in seed corpus replayed on stable CI, and nightly ASan fuzz workflow.
- **Protocol & input-replay `proptest` suites (`tests/proptest_protocol.rs`, `input_replay::tests::proptests`):** round-trip generated `ProtocolMessage` / `InspectorCommand` / `SyntheticInput` variants through JSON, fuzz malformed/truncated JSON and extreme numeric wire payloads, and verify `input_replay::expand` never panics on non-finite or out-of-range coordinates (configurable via `PROPTEST_CASES`).

### Fixed
- **`input_replay::expand` non-finite coordinate guard:** explicitly rejects non-finite (`NaN`/`Inf`) coordinates and scale factors instead of forwarding non-finite positions into synthetic `winit` pointer/scroll events.

## [0.2.1] - 2026-12-20

### Added
- Opt-in `gpu-profiler` Cargo feature (`lumina/gpu-profiler`, included in `default` during `0.2.x` for compatibility) gating `FrameCapture::gpu_timing` / `CapturePhase::gpu_us` wire forwarding so consumers depending on `lumina-devtools` with `default-features = false` (such as `lumina-ui` without `profiler` and `lumina-builder` release builds) no longer pull `wgpu-profiler` or execute GPU timestamp queries every frame.

### Changed
- Changed `lumina-mcp`'s `AppLauncher` fallback `project_dir` (when `LUMINA_PROJECT_DIR` is unset) from `../lumina` to `../lumina-ui`, and updated the `launch` tool schema to remove misleading `"devtools-server"` / raw `lumina` example hints.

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
