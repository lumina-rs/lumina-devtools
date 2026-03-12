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
//!
//! # Usage
//!
//! From the Rust (host app) side:
//!
//! ```ignore
//! use lumina_devtools::wasm_bridge;
//!
//! // After layout, push the current snapshot:
//! let snapshot = view_tree.snapshot().into();
//! wasm_bridge::update_snapshot(&snapshot);
//!
//! // In your event loop, drain commands from JS:
//! for cmd in wasm_bridge::drain_commands() {
//!     // handle InspectorCommand
//! }
//! ```
//!
//! From the JavaScript side:
//!
//! ```js
//! // Get the current widget tree as JSON
//! const json = wasm.get_widget_tree();
//! const tree = JSON.parse(json);
//!
//! // Send a command
//! wasm.send_command(JSON.stringify({ type: "Command", method: "Highlight", id: 42 }));
//!
//! // Subscribe to events
//! wasm.subscribe_events((json) => {
//!     const event = JSON.parse(json);
//!     console.log("Inspector event:", event);
//! });
//! ```

use std::cell::RefCell;

use wasm_bindgen::prelude::*;

use crate::protocol::{InspectorCommand, InspectorEvent, ProtocolMessage, WidgetSnapshot};

thread_local! {
    /// The latest serialized widget tree snapshot (JSON string).
    static CURRENT_SNAPSHOT: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Pending commands from JS that the app should process.
    static PENDING_COMMANDS: RefCell<Vec<InspectorCommand>> = const { RefCell::new(Vec::new()) };
    /// JS callbacks registered for event notifications.
    static EVENT_CALLBACKS: RefCell<Vec<js_sys::Function>> = const { RefCell::new(Vec::new()) };
}

// =============================================================================
// Rust-side API (called by the host Lumina app)
// =============================================================================

/// Pushes a new widget tree snapshot, making it available to JS via
/// [`get_widget_tree`].
pub fn update_snapshot(snapshot: &WidgetSnapshot) {
    let msg = ProtocolMessage::Snapshot {
        root: snapshot.clone(),
    };
    if let Ok(json) = serde_json::to_string(&msg) {
        CURRENT_SNAPSHOT.with(|s| *s.borrow_mut() = Some(json));
    }
}

/// Drains all pending commands sent from JS via [`send_command`].
pub fn drain_commands() -> Vec<InspectorCommand> {
    PENDING_COMMANDS.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// Emits an inspector event to all registered JS callbacks.
pub fn emit_event(event: &InspectorEvent) {
    let msg = ProtocolMessage::Event(event.clone());
    if let Ok(json) = serde_json::to_string(&msg) {
        EVENT_CALLBACKS.with(|cbs| {
            let callbacks = cbs.borrow();
            let js_str = JsValue::from_str(&json);
            for cb in callbacks.iter() {
                if let Err(e) = cb.call1(&JsValue::NULL, &js_str) {
                    tracing::warn!("Event callback error: {:?}", e);
                }
            }
        });
    }
}

// =============================================================================
// JavaScript-side API (exported via wasm-bindgen)
// =============================================================================

/// Returns the current widget tree snapshot as a JSON string,
/// or `undefined` if no snapshot has been pushed yet.
#[wasm_bindgen]
pub fn get_widget_tree() -> Option<String> {
    CURRENT_SNAPSHOT.with(|s| s.borrow().clone())
}

/// Sends an inspector command from JS to the Lumina app.
///
/// Expects a JSON string matching the `ProtocolMessage::Command` format:
/// ```json
/// { "type": "Command", "method": "Highlight", "id": 42 }
/// ```
#[wasm_bindgen]
pub fn send_command(json: &str) {
    match serde_json::from_str::<ProtocolMessage>(json) {
        Ok(ProtocolMessage::Command(cmd)) => {
            PENDING_COMMANDS.with(|c| c.borrow_mut().push(cmd));
        }
        Ok(_) => {
            tracing::warn!("send_command: expected Command, got different message type");
        }
        Err(e) => {
            tracing::warn!("send_command: invalid JSON: {}", e);
        }
    }
}

/// Registers a JS callback to receive inspector events.
///
/// The callback receives a single argument: a JSON string representing
/// a `ProtocolMessage::Event`.
#[wasm_bindgen]
pub fn subscribe_events(callback: js_sys::Function) {
    EVENT_CALLBACKS.with(|cbs| cbs.borrow_mut().push(callback));
}

/// Removes all registered event callbacks.
#[wasm_bindgen]
pub fn clear_event_subscriptions() {
    EVENT_CALLBACKS.with(|cbs| cbs.borrow_mut().clear());
}
