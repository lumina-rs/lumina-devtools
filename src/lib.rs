//! Developer tooling and remote inspection for Lumina UIs.
//!
//! `lumina-devtools` provides transport adapters that expose Lumina's inspector
//! API to external tools over WebSocket (both native server and browser WASM
//! reverse-connect client). It sits between the `lumina` core (which produces
//! widget tree snapshots and events) and frontends like Lumina Builder,
//! `lumina-mcp`, or CLI debuggers.
//!
//! # Architecture
//!
//! ```text
//! Frontends (Lumina Builder, lumina-mcp, CLI)
//!     │
//!     ▼
//! lumina-devtools (this crate)
//! ├── protocol       ── JSON message format
//! ├── trace          ── binary flight-recorder ring buffer & `.lumina-trace` analytics (`trace-capture`)
//! ├── websocket      ── native WebSocket server adapter (`DevToolsServer`)
//! └── wasm_websocket ── browser reverse-connect WS client (`WasmDevToolsClient`)
//!     │
//!     ▼
//! lumina core (Inspector, ViewTree, InspectorData)
//! ```
//!
//! # Quick Start
//!
//! ## Desktop (native WebSocket server, default `websocket` feature)
//!
//! ```ignore
//! use lumina_devtools::DevToolsServer;
//!
//! // In your Lumina app setup (one call — starts server + tracing):
//! let mut devtools = DevToolsServer::new(9229);
//! devtools.start_with_tracing().expect("failed to start devtools server");
//!
//! // In your render loop (one call per frame):
//! devtools.tick(&view_tree, Some(&mut renderer));
//! ```
//!
//! ## Browser / WASM (reverse-connect client, `wasm-websocket` feature)
//!
//! Browsers cannot bind a listening TCP socket, so desktop tools like Lumina
//! Builder listen locally (default `ws://127.0.0.1:9229`) while browser apps
//! dial out with `WasmDevToolsClient`:
//!
//! ```ignore
//! use lumina_devtools::wasm_websocket::{WasmDevToolsClient, current_browser_devtools_url};
//!
//! if let Some(url) = current_browser_devtools_url(None, None) {
//!     let devtools = WasmDevToolsClient::new(url);
//!     devtools.set_wake_hook(|| { /* window.request_redraw() */ });
//!     let _ = devtools.start();
//!     // Each frame: drain_inspector_commands() before layout, tick() after render.
//! }
//! ```

pub mod protocol;
#[cfg(feature = "trace-capture")]
pub mod trace;
pub mod tracing_forwarder;

#[cfg(any(
    feature = "websocket",
    feature = "wasm-websocket",
    feature = "auto-transport"
))]
mod input_replay;
#[cfg(any(
    feature = "websocket",
    all(feature = "auto-transport", not(target_arch = "wasm32"))
))]
pub mod websocket;

#[cfg(any(
    feature = "wasm-websocket",
    all(feature = "auto-transport", target_arch = "wasm32")
))]
pub mod wasm_websocket;

#[cfg(feature = "mcp")]
#[doc(hidden)]
pub mod mcp;

// Re-export protocol types at crate root for convenience
pub use protocol::{
    InspectorCommand, KeyStability, LiveProperty, LivePropertyField, LiveStyleSnapshot,
    ProtocolMessage, SyntheticInput, WidgetSnapshot, WindowSummary, WireCapturePhase, WireCpuSpan,
    WireDebugOverlayMode, WireDeltaUploadStats, WireFrameCapture, WireFrameProfile,
    WireGpuFrameTiming, WireGpuPassTiming, WireTextCacheStats,
};
pub use tracing_forwarder::{TracingFilter, TracingForwarder};

#[cfg(feature = "trace-capture")]
pub use trace::{
    CustomCounterSample, FrameSpikeInfo, SpanDiffEntry, SpanHotspot, TraceAnalyzerConfig,
    TraceBudget, TraceCapture, TraceDiff, TraceError, TraceRecorderHandle, TraceRingConfig,
    TraceRingLayer, TraceSession,
};

// Re-export the primary WebSocket server API
#[cfg(any(
    feature = "websocket",
    feature = "wasm-websocket",
    feature = "auto-transport"
))]
pub use input_replay::InjectedInput;
#[cfg(any(
    feature = "websocket",
    all(feature = "auto-transport", not(target_arch = "wasm32"))
))]
pub use websocket::{DevToolsError, DevToolsServer};

#[cfg(any(
    feature = "wasm-websocket",
    all(feature = "auto-transport", target_arch = "wasm32")
))]
pub use wasm_websocket::WasmDevToolsClient;

/// Fuzzing & regression-corpus entry point exercising WebSocket frame decoding
/// (`ProtocolMessage` and `InspectorCommand`) plus `input_replay::expand`.
#[doc(hidden)]
pub fn fuzz_decode_frame(data: &[u8]) {
    if let Ok(msg) = serde_json::from_slice::<ProtocolMessage>(data) {
        let _ = serde_json::to_vec(&msg);
    }
    if let Ok(cmd) = serde_json::from_slice::<InspectorCommand>(data) {
        let _ = serde_json::to_vec(&cmd);
        #[cfg(any(
            feature = "websocket",
            feature = "wasm-websocket",
            feature = "auto-transport"
        ))]
        if let InspectorCommand::InjectInput { ref input, .. } = cmd {
            let _ = input_replay::expand(input, 2.0);
        }
    }
    #[cfg(feature = "trace-capture")]
    trace::fuzz_decode_trace(data);
}
