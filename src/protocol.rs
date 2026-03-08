//! Inspector protocol message types.
//!
//! Defines the JSON messages exchanged between a Lumina app and external
//! inspection tools. All types are serializable and transport-agnostic.

use serde::{Deserialize, Serialize};

/// A serializable snapshot of a single widget and its subtree.
///
/// Mirrors the data available from `lumina::Inspector::inspect()` and
/// `ViewTree` query APIs, structured as a tree for transmission.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WidgetSnapshot {
    /// Unique identifier for this widget (from ViewId).
    pub id: u64,
    /// Widget type name (e.g., "Button", "Column", "TextInput").
    pub type_name: String,
    /// Human-readable label inferred from accessibility attributes,
    /// role, or style summary.
    pub display_label: String,
    /// Absolute bounds: [x, y, width, height].
    pub bounds: [f32; 4],
    /// Computed padding: [top, right, bottom, left].
    pub padding: [f32; 4],
    /// Computed margin: [top, right, bottom, left].
    pub margin: [f32; 4],
    /// Child widgets.
    pub children: Vec<WidgetSnapshot>,
}

/// Events emitted by the inspected app to keep tools synchronized.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event")]
pub enum InspectorEvent {
    /// The widget tree was rebuilt. Tools should request a new snapshot.
    TreeRebuilt,
    /// A node was added to the tree.
    NodeAdded {
        parent_id: u64,
        node: WidgetSnapshot,
    },
    /// A node was removed from the tree.
    NodeRemoved { id: u64 },
    /// A property on a node changed.
    PropertyChanged { id: u64, key: String, value: String },
    /// A node's layout bounds changed.
    LayoutChanged { id: u64, bounds: [f32; 4] },
}

/// Commands sent from tools to the inspected app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method")]
pub enum InspectorCommand {
    /// Request a full widget tree snapshot.
    RequestSnapshot,
    /// Highlight a node in the running app's inspector overlay.
    Highlight { id: u64 },
    /// Select a node (persistent highlight + log info).
    Select { id: u64 },
    /// Clear the current highlight/selection.
    ClearSelection,
    /// Set a property value on a node (live editing).
    SetProperty { id: u64, key: String, value: String },
}

/// Top-level protocol message wrapper.
///
/// Every message on the wire is either a request (command from tool),
/// a response (snapshot from app), or an event (push notification from app).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ProtocolMessage {
    /// Command from an external tool to the app.
    Command(InspectorCommand),
    /// Full tree snapshot from the app.
    Snapshot { root: WidgetSnapshot },
    /// Incremental event from the app.
    Event(InspectorEvent),
}
