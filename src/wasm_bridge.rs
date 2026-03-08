//! WASM/JavaScript bridge for the inspector protocol.
//!
//! Exposes the inspector API to JavaScript via `wasm-bindgen`, allowing
//! browser extensions to inspect Lumina UIs running as WASM modules.
//!
//! # How It Works
//!
//! When a Lumina app is compiled to WASM and rendered in a `<canvas>`,
//! the browser sees only an opaque canvas element — it can't inspect
//! individual widgets. This bridge exposes the widget tree to JavaScript
//! so a browser DevTools extension can display it.
//!
//! ```text
//! Browser DevTools Extension
//!     │
//!     ▼ (JavaScript API)
//! wasm_bridge (this module, via wasm-bindgen)
//!     │
//!     ▼
//! lumina Inspector + ViewTree (in WASM)
//! ```

// TODO: Implement WASM bridge
//
// Implementation plan:
// 1. #[wasm_bindgen] function get_widget_tree() -> JsValue
//    — serializes WidgetSnapshot to JSON, returns to JS
// 2. #[wasm_bindgen] function send_command(json: &str)
//    — parses InspectorCommand from JS, forwards to Inspector
// 3. #[wasm_bindgen] function subscribe_events(callback: &js_sys::Function)
//    — registers a JS callback that receives InspectorEvent as JSON
// 4. #[wasm_bindgen] function highlight_at(x: f32, y: f32)
//    — convenience for hit-testing from JS (calls ViewTree::node_at)
