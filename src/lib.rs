//! Developer tooling and remote inspection for Lumina UIs.
//!
//! `lumina-devtools` provides transport adapters that expose Lumina's inspector
//! API to external tools over WebSocket or WASM bridge. It sits between the
//! `lumina` core (which produces widget tree snapshots and events) and frontends
//! like Lumina Builder, browser DevTools extensions, or CLI debuggers.
//!
//! # Architecture
//!
//! ```text
//! Frontends (Lumina Builder, browser extension, CLI)
//!     │
//!     ▼
//! lumina-devtools (this crate)
//! ├── protocol    ── JSON message format
//! ├── websocket   ── WebSocket server adapter
//! └── wasm_bridge ── WASM/JS bridge adapter
//!     │
//!     ▼
//! lumina core (Inspector, ViewTree, InspectorData)
//! ```
//!
//! # Quick Start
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

pub mod protocol;
pub mod tracing_forwarder;

#[cfg(feature = "websocket")]
mod input_replay;
#[cfg(feature = "websocket")]
pub mod websocket;

#[cfg(feature = "wasm-bridge")]
pub mod wasm_bridge;

#[cfg(feature = "wasm-websocket")]
pub mod wasm_websocket;

#[cfg(feature = "mcp")]
#[doc(hidden)]
pub mod mcp;

// Re-export protocol types at crate root for convenience
pub use protocol::{
    InspectorCommand, KeyStability, LiveProperty, LivePropertyField, LiveStyleSnapshot,
    ProtocolMessage, SyntheticInput, WidgetSnapshot, WireCapturePhase, WireCpuSpan,
    WireDebugOverlayMode, WireDeltaUploadStats, WireFrameCapture, WireFrameProfile,
    WireGpuFrameTiming, WireGpuPassTiming, WireTextCacheStats,
};
pub use tracing_forwarder::{TracingFilter, TracingForwarder};

// Re-export the primary WebSocket server API
#[cfg(feature = "websocket")]
pub use input_replay::InjectedInput;
#[cfg(feature = "websocket")]
pub use websocket::{DevToolsError, DevToolsServer};

#[cfg(feature = "wasm-websocket")]
pub use wasm_websocket::WasmDevToolsClient;
