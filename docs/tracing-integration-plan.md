# Tracing Integration Plan

Integration plan for bridging lumina's structured tracing and rendering diagnostics into the devtools transport layer.

## Background

Lumina core recently migrated from `log` to `tracing` (b1b851b) and added advanced rendering diagnostics (0ad668c):

- **Structured spans** on every hot path: compositor render passes, layout computation, engine tick, text/quad generation — all with typed fields (`quads`, `frame_time_ms`, `width`, `height`, `glyphs`, `batches`, etc.)
- **Buffer upload tracing** — `QuadUploadSummary` and `TextUploadSummary` with zero-cost `tracing::enabled!` guards
- **Frame capture** — `FrameCapture`/`CapturePhase` types with per-frame render metadata, subscribed via `Compositor::on_frame_capture(callback)`
- **Debug overlay** — `DebugOverlayMode` enum (ZIndexHeatmap, RenderLayerView, MaterialIdView, Wireframe) controlled via `Compositor::set_debug_overlay()`

All types are publicly exported from `lumina`. None of this data currently crosses the devtools wire — the protocol only carries widget tree snapshots, events, and commands.

## Work Items

### 1. Migrate devtools from `log` to `tracing`

**Scope**: Small
**Priority**: Do first — unblocks everything else

`websocket.rs` imports `log::{debug, error, info, warn}`. Lumina core uses `tracing`. The devtools crate should participate in the same subscriber so a single `RUST_LOG` filter controls the entire stack.

#### Changes

- `Cargo.toml`: Replace `log = "0.4"` with `tracing = "0.1"` in the non-optional dependencies. Remove the optional `tracing` dep from the `[mcp]` feature (it becomes always-on).
- `websocket.rs`: Replace `use log::{debug, error, info, warn}` with `use tracing::{debug, error, info, warn}`. The macro signatures are compatible — no call-site changes needed beyond the import.
- Add a `tracing::info_span!("devtools_ws_server", port = port)` in the server thread entry point for observability.
- Verify the MCP binary's `tracing-subscriber` init still works (it already sets up `fmt::init()`).

#### Validation

- `cargo build` and `cargo build --features mcp` both compile.
- `RUST_LOG=lumina_devtools=debug cargo test` shows tracing output from the WS server.

---

### 2. Add frame capture to the wire protocol

**Scope**: Medium
**Priority**: High — lowest-hanging fruit for a "Performance" panel in Builder

Lumina's `Compositor::on_frame_capture(callback)` produces `FrameCapture` structs with per-frame phase breakdown, draw call counts, and resource usage. Nothing bridges this to WebSocket clients today.

#### Protocol additions

New wire types in `protocol.rs`:

```rust
/// Per-frame rendering performance data from the compositor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireFrameCapture {
    pub frame_number: u64,
    pub phases: Vec<WireCapturePhase>,
    pub quad_count: u32,
    pub text_region_count: u32,
    pub render_target_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCapturePhase {
    pub name: String,
    pub draw_calls: u32,
    pub instances: u32,
    pub render_target_size: (u32, u32),
}
```

New `ProtocolMessage` variant:

```rust
pub enum ProtocolMessage {
    Command(InspectorCommand),
    Snapshot { root: WidgetSnapshot },
    Event(InspectorEvent),
    FrameCapture(WireFrameCapture),  // new
}
```

#### Server-side integration

`DevToolsServer` gains:

```rust
/// Broadcasts a frame capture to all connected clients.
pub fn broadcast_frame_capture(&self, capture: &lumina::FrameCapture) { ... }
```

The app integration point becomes:

```rust
// App registers the bridge:
let outbound_tx = devtools.frame_capture_sender();
compositor.on_frame_capture(move |capture| {
    let _ = outbound_tx.send(capture.into());
});
```

Alternatively, `DevToolsServer` could accept a `&Compositor` reference and register the callback itself — but that couples it to the compositor type. Prefer the explicit bridge pattern above.

#### Flow control

Frame captures fire every frame (potentially 60-144 Hz). Options:
- **Default off**: Only start forwarding when a client sends `EnableFrameCapture`. Add this as a new `InspectorCommand` variant.
- **Decimation**: Forward every Nth capture (e.g., every 10th frame) to avoid flooding the WebSocket.
- **Latest-wins**: Replace pending unsent captures in the channel so slow clients don't cause backpressure.

Recommend: default off + latest-wins when enabled.

#### New commands

```rust
pub enum InspectorCommand {
    // ... existing variants ...
    EnableFrameCapture,   // start streaming frame captures
    DisableFrameCapture,  // stop streaming
}
```

#### Validation

- Unit test: `WireFrameCapture` round-trips through JSON.
- Integration test: connect a WS client, send `EnableFrameCapture`, verify `FrameCapture` messages arrive.

---

### 3. Add debug overlay command

**Scope**: Small
**Priority**: High — pairs naturally with frame capture work

`Compositor::set_debug_overlay(DebugOverlayMode)` exists but no remote tool can invoke it. Builder, CLI debuggers, and MCP agents all need this.

#### Protocol additions

New `InspectorCommand` variant:

```rust
pub enum InspectorCommand {
    // ... existing variants ...
    SetDebugOverlay { mode: String },  // "none", "z_index", "render_layer", "material_id", "wireframe"
    QueryDebugOverlay,                 // request current mode
}
```

New `InspectorEvent` variant:

```rust
pub enum InspectorEvent {
    // ... existing variants ...
    DebugOverlayChanged { mode: String },
}
```

Use strings rather than a numeric enum on the wire for forward compatibility — new overlay modes can be added without breaking existing clients.

#### App-side handling

In the app's `process_commands` callback:

```rust
InspectorCommand::SetDebugOverlay { mode } => {
    if let Some(overlay_mode) = parse_debug_overlay(&mode) {
        compositor.set_debug_overlay(overlay_mode);
    }
}
InspectorCommand::QueryDebugOverlay => {
    devtools.broadcast_event(InspectorEvent::DebugOverlayChanged {
        mode: format_debug_overlay(compositor.debug_overlay()),
    });
}
```

Helper functions `parse_debug_overlay` / `format_debug_overlay` live in the protocol module and convert between the wire string and `lumina::DebugOverlayMode`.

#### Validation

- Round-trip test: send `SetDebugOverlay { mode: "wireframe" }`, receive `DebugOverlayChanged { mode: "wireframe" }`.

---

### 4. Tracing subscriber bridge (`TracingForwarder` Layer)

**Scope**: Large
**Priority**: Medium — high value but requires careful design

A custom `tracing::Layer` that captures lumina's structured spans and events, serializes them, and forwards them through the devtools WebSocket channel. This turns local tracing into a remote-accessible live profiler stream.

#### Design

```
lumina core (spans + events)
    │
    ▼
TracingForwarder (tracing::Layer)
    │ serialize + filter
    ▼
mpsc channel → DevToolsServer → WebSocket clients
```

#### Wire format

New `ProtocolMessage` variants:

```rust
pub enum ProtocolMessage {
    // ... existing variants ...
    SpanOpen {
        id: u64,
        parent_id: Option<u64>,
        name: String,
        target: String,         // e.g. "lumina::compositor"
        level: String,          // "TRACE", "DEBUG", "INFO", etc.
        fields: HashMap<String, serde_json::Value>,
        timestamp_us: u64,      // microseconds since session start
    },
    SpanClose {
        id: u64,
        duration_us: u64,
    },
    TracingEvent {
        span_id: Option<u64>,   // parent span, if any
        target: String,
        level: String,
        message: String,
        fields: HashMap<String, serde_json::Value>,
        timestamp_us: u64,
    },
}
```

#### Layer implementation

```rust
pub struct TracingForwarder {
    tx: Sender<String>,
    session_start: Instant,
    enabled: Arc<AtomicBool>,           // toggled by EnableTracing command
    target_filter: Arc<Mutex<String>>,  // e.g. "lumina::" prefix filter
}

impl<S: Subscriber> Layer<S> for TracingForwarder {
    fn on_new_span(&self, attrs: &Attributes, id: &Id, ctx: Context<S>) { ... }
    fn on_enter(&self, id: &Id, ctx: Context<S>) { ... }
    fn on_close(&self, id: Id, ctx: Context<S>) { ... }
    fn on_event(&self, event: &Event, ctx: Context<S>) { ... }
}
```

#### Flow control

Tracing data is extremely high volume at TRACE level. Safeguards:

- **Default off**: Only forward when a client sends `EnableTracing { level: "debug", target: "lumina::compositor" }`.
- **Ring buffer**: The channel uses a bounded ring buffer (e.g., 4096 entries). Overflows drop oldest entries, never block the render thread.
- **Client-side filtering**: The `target` and `level` fields let clients filter in their UI without server cooperation.
- **Batching**: Accumulate events for ~16ms and send as a JSON array to reduce WebSocket frame overhead.

#### New commands

```rust
pub enum InspectorCommand {
    // ... existing variants ...
    EnableTracing { level: String, target: Option<String> },
    DisableTracing,
}
```

#### Validation

- Unit test: `TracingForwarder` captures a span and produces valid `SpanOpen`/`SpanClose` JSON.
- Integration test: install the layer, run a mock render pass, verify span messages arrive on WS client with correct fields.
- Stress test: emit 10k spans/sec, verify no blocking on the render thread and the ring buffer drops gracefully.

---

### 5. MCP tools for diagnostics

**Scope**: Medium
**Priority**: Medium — enables AI agents to do automated performance debugging

Extend the MCP server with tools that expose the new diagnostics capabilities. These build on top of items 2, 3, and 4.

#### New MCP tools

**`get_frame_stats`** — Capture N frames of render statistics and return a summary.

```rust
#[derive(Debug, Deserialize, JsonSchema)]
pub struct FrameStatsParams {
    /// Number of frames to capture (default: 60).
    pub frame_count: Option<u32>,
}
```

Returns: average/min/max draw calls, quad counts, phase durations, render target usage. Useful for an AI agent to diagnose "why is this app slow?" without needing a visual profiler.

Implementation: sends `EnableFrameCapture` over WS, collects N `FrameCapture` messages, sends `DisableFrameCapture`, aggregates stats.

**`set_debug_overlay`** — Toggle GPU debug visualization.

```rust
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetDebugOverlayParams {
    /// Mode: "none", "z_index", "render_layer", "material_id", "wireframe".
    pub mode: String,
}
```

Returns: confirmation string. Paired with `screenshot` for visual verification.

**`get_tracing_snapshot`** — Capture a short burst of tracing data.

```rust
#[derive(Debug, Deserialize, JsonSchema)]
pub struct TracingSnapshotParams {
    /// Duration to capture in milliseconds (default: 1000).
    pub duration_ms: Option<u64>,
    /// Minimum tracing level: "trace", "debug", "info" (default: "debug").
    pub level: Option<String>,
    /// Target filter prefix (default: "lumina").
    pub target: Option<String>,
}
```

Returns: formatted span tree with durations, suitable for an AI agent to analyze bottlenecks. Implementation: sends `EnableTracing`, collects for the specified duration, sends `DisableTracing`, formats the span tree.

#### Validation

- Test each tool end-to-end with a running lumina example app.
- Verify `get_frame_stats` returns sane numbers for the `debug_overlay_demo` example.
- Verify `get_tracing_snapshot` captures compositor spans.

---

### 6. On-demand buffer diagnostics

**Scope**: Small
**Priority**: Low — nice-to-have for deep GPU debugging

Lumina's `QuadUploadSummary` / `TextUploadSummary` tracing is TRACE-level and guarded by `tracing::enabled!`. A remote tool should be able to toggle this dynamically.

#### Approach

This is a specialization of item 4's `EnableTracing` command. When a client sends:

```json
{
    "type": "Command",
    "method": "EnableTracing",
    "level": "trace",
    "target": "lumina::compositor::diagnostics"
}
```

The `TracingForwarder` layer adjusts its filter to include TRACE-level events from that target. The `tracing::enabled!` guards in lumina's diagnostics module will start passing, and the expensive `QuadUploadSummary` computations will run.

No additional protocol work needed beyond item 4. The MCP `get_tracing_snapshot` tool with `level: "trace"` and `target: "lumina::compositor::diagnostics"` covers the AI agent use case.

#### Validation

- Verify that with tracing disabled, the diagnostics computations don't run (measure overhead).
- Verify that enabling trace-level capture for the diagnostics target produces `QuadUploadSummary` events on the wire.

---

## Build Order

```
Phase 1 (foundation):
  [1] log → tracing migration

Phase 2 (protocol extensions):
  [3] debug overlay command    ─┐
  [2] frame capture transport  ─┤  can be done in parallel
                                │
Phase 3 (consumers):            │
  [5] MCP diagnostic tools  ◄──┘  depends on 2 + 3

Phase 4 (advanced):
  [4] tracing subscriber bridge
  [6] on-demand buffer diagnostics  (subset of 4)
```

Items 2 and 3 are independent of each other and can be developed in parallel. Item 5 depends on both. Items 4 and 6 are the most ambitious and should come last.

## Lumina-Side Changes

Some work items require changes in the `lumina` crate (not just devtools):

| Item | Lumina change needed |
|------|---------------------|
| 2 | Add `Serialize`/`Deserialize` derives to `FrameCapture` and `CapturePhase` if not already present |
| 3 | No changes — `set_debug_overlay()` API already exists |
| 4 | No changes — tracing spans already exist, the Layer hooks into the subscriber |
| 6 | No changes — `tracing::enabled!` guards already work dynamically |

## WASM Bridge Considerations

The WASM bridge (`wasm_bridge` module) should mirror the WebSocket protocol extensions:

- `get_frame_capture()` JS export for item 2
- `set_debug_overlay(mode)` JS export for item 3
- Tracing bridge (item 4) may not be practical in WASM — the `tracing` subscriber model works differently in browser contexts. Defer this to a follow-up investigation.
