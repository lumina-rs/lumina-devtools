//! Inspector protocol message types.
//!
//! Defines the JSON messages exchanged between a Lumina app and external
//! inspection tools. All types are serializable and transport-agnostic.
//!
//! The devtools protocol types use internally-tagged serde representations
//! (e.g., `#[serde(tag = "event")]`) for a cleaner wire format, while lumina's
//! core types use the default externally-tagged representation. `From` impls
//! handle conversion between the two.

use serde::{Deserialize, Serialize};

// Type aliases for lumina's core types
use lumina::tools::InspectorCommand as LuminaCommand;
use lumina::tools::InspectorEvent as LuminaEvent;
use lumina::tools::WidgetSnapshot as LuminaSnapshot;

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

// =============================================================================
// Conversions: lumina core types <-> devtools wire types
// =============================================================================

impl From<LuminaSnapshot> for WidgetSnapshot {
    fn from(s: LuminaSnapshot) -> Self {
        Self {
            id: s.id,
            type_name: s.type_name,
            display_label: s.display_label,
            bounds: s.bounds,
            padding: s.padding,
            margin: s.margin,
            children: s.children.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<WidgetSnapshot> for LuminaSnapshot {
    fn from(s: WidgetSnapshot) -> Self {
        Self {
            id: s.id,
            type_name: s.type_name,
            display_label: s.display_label,
            bounds: s.bounds,
            padding: s.padding,
            margin: s.margin,
            children: s.children.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<LuminaEvent> for InspectorEvent {
    fn from(e: LuminaEvent) -> Self {
        match e {
            LuminaEvent::TreeRebuilt => Self::TreeRebuilt,
            LuminaEvent::NodeAdded { parent_id, node } => Self::NodeAdded {
                parent_id,
                node: node.into(),
            },
            LuminaEvent::NodeRemoved { id } => Self::NodeRemoved { id },
            LuminaEvent::PropertyChanged { id, key, value } => {
                Self::PropertyChanged { id, key, value }
            }
            LuminaEvent::LayoutChanged { id, bounds } => Self::LayoutChanged { id, bounds },
        }
    }
}

impl From<InspectorCommand> for LuminaCommand {
    fn from(c: InspectorCommand) -> Self {
        match c {
            InspectorCommand::RequestSnapshot => Self::RequestSnapshot,
            InspectorCommand::Highlight { id } => Self::Highlight { id },
            InspectorCommand::Select { id } => Self::Select { id },
            InspectorCommand::ClearSelection => Self::ClearSelection,
            InspectorCommand::SetProperty { id, key, value } => {
                Self::SetProperty { id, key, value }
            }
        }
    }
}

impl From<LuminaCommand> for InspectorCommand {
    fn from(c: LuminaCommand) -> Self {
        match c {
            LuminaCommand::RequestSnapshot => Self::RequestSnapshot,
            LuminaCommand::Highlight { id } => Self::Highlight { id },
            LuminaCommand::Select { id } => Self::Select { id },
            LuminaCommand::ClearSelection => Self::ClearSelection,
            LuminaCommand::SetProperty { id, key, value } => Self::SetProperty { id, key, value },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> LuminaSnapshot {
        LuminaSnapshot {
            id: 1,
            type_name: "Button".to_string(),
            display_label: "Submit".to_string(),
            bounds: [10.0, 20.0, 100.0, 40.0],
            padding: [4.0, 8.0, 4.0, 8.0],
            margin: [0.0; 4],
            children: vec![LuminaSnapshot {
                id: 2,
                type_name: "Label".to_string(),
                display_label: "Submit".to_string(),
                bounds: [14.0, 24.0, 92.0, 32.0],
                padding: [0.0; 4],
                margin: [0.0; 4],
                children: vec![],
            }],
        }
    }

    #[test]
    fn snapshot_conversion_preserves_fields() {
        let lumina = sample_snapshot();
        let wire: WidgetSnapshot = lumina.clone().into();

        assert_eq!(wire.id, lumina.id);
        assert_eq!(wire.type_name, lumina.type_name);
        assert_eq!(wire.display_label, lumina.display_label);
        assert_eq!(wire.bounds, lumina.bounds);
        assert_eq!(wire.padding, lumina.padding);
        assert_eq!(wire.margin, lumina.margin);
        assert_eq!(wire.children.len(), 1);
        assert_eq!(wire.children[0].id, 2);
    }

    #[test]
    fn snapshot_round_trips_through_conversion() {
        let original = sample_snapshot();
        let wire: WidgetSnapshot = original.clone().into();
        let back: LuminaSnapshot = wire.into();

        assert_eq!(back.id, original.id);
        assert_eq!(back.type_name, original.type_name);
        assert_eq!(back.children.len(), original.children.len());
    }

    #[test]
    fn event_conversion() {
        let events = vec![
            LuminaEvent::TreeRebuilt,
            LuminaEvent::NodeRemoved { id: 42 },
            LuminaEvent::PropertyChanged {
                id: 1,
                key: "label".into(),
                value: "Hello".into(),
            },
            LuminaEvent::LayoutChanged {
                id: 1,
                bounds: [0.0, 0.0, 200.0, 100.0],
            },
        ];

        for event in events {
            let wire: InspectorEvent = event.into();
            // Verify it serializes with the internally-tagged format
            let json = serde_json::to_string(&wire).unwrap();
            assert!(json.contains("\"event\""));
        }
    }

    #[test]
    fn command_conversion_round_trips() {
        let commands = vec![
            InspectorCommand::RequestSnapshot,
            InspectorCommand::Highlight { id: 1 },
            InspectorCommand::Select { id: 2 },
            InspectorCommand::ClearSelection,
            InspectorCommand::SetProperty {
                id: 3,
                key: "width".into(),
                value: "100.0".into(),
            },
        ];

        for cmd in commands {
            let lumina: LuminaCommand = cmd.clone().into();
            let back: InspectorCommand = lumina.into();
            let json_original = serde_json::to_string(&cmd).unwrap();
            let json_back = serde_json::to_string(&back).unwrap();
            assert_eq!(json_original, json_back);
        }
    }

    #[test]
    fn protocol_message_snapshot_wire_format() {
        let snapshot: WidgetSnapshot = sample_snapshot().into();
        let msg = ProtocolMessage::Snapshot { root: snapshot };
        let json = serde_json::to_string(&msg).unwrap();

        assert!(json.contains("\"type\":\"Snapshot\""));
        assert!(json.contains("\"root\""));
        assert!(json.contains("\"type_name\":\"Button\""));
    }

    #[test]
    fn protocol_message_command_wire_format() {
        let cmd = InspectorCommand::Highlight { id: 42 };
        let msg = ProtocolMessage::Command(cmd);
        let json = serde_json::to_string(&msg).unwrap();

        assert!(json.contains("\"type\":\"Command\""));
        assert!(json.contains("\"method\":\"Highlight\""));
    }

    #[test]
    fn protocol_message_event_wire_format() {
        let event = InspectorEvent::TreeRebuilt;
        let msg = ProtocolMessage::Event(event);
        let json = serde_json::to_string(&msg).unwrap();

        assert!(json.contains("\"type\":\"Event\""));
        assert!(json.contains("\"event\":\"TreeRebuilt\""));
    }

    #[test]
    fn protocol_message_round_trips_json() {
        let snapshot: WidgetSnapshot = sample_snapshot().into();
        let msg = ProtocolMessage::Snapshot { root: snapshot };
        let json = serde_json::to_string(&msg).unwrap();
        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();

        match deserialized {
            ProtocolMessage::Snapshot { root } => {
                assert_eq!(root.id, 1);
                assert_eq!(root.children.len(), 1);
            }
            _ => panic!("expected Snapshot"),
        }
    }
}
