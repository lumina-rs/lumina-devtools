//! Inspector protocol message types.
//!
//! Defines the JSON messages exchanged between a Lumina app and external
//! inspection tools. All types are serializable and transport-agnostic.
//!
//! The devtools protocol types use internally-tagged serde representations
//! (e.g., `#[serde(tag = "type")]`) for a cleaner wire format, while lumina's
//! core types use the default externally-tagged representation. `From` impls
//! handle conversion between the two.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

// Type aliases for lumina's core types
use lumina::tools::InspectorCommand as LuminaCommand;
use lumina::tools::WidgetSnapshot as LuminaSnapshot;
pub use lumina::tools::{KeyStability, LiveProperty, LivePropertyField, LiveStyleSnapshot};

/// A serializable snapshot of a single widget and its subtree.
///
/// Mirrors the data available from `lumina::Inspector::inspect()` and
/// `ViewTree` query APIs, structured as a tree for transmission.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[non_exhaustive]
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

    // === Accessibility attributes ===
    /// Semantic role (e.g., "Button", "Tab", "MenuItem"). Absent for generic containers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Accessibility label set by the widget author.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Text content rendered by this view.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Current value (sliders, text fields).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Whether the element is disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// Whether the element is expanded (menus, accordions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// Whether the element is selected (tabs, list items).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    /// Whether the element is checked (checkboxes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// Whether the element currently holds keyboard focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
}

/// Per-frame rendering performance data from the compositor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireFrameCapture {
    pub frame_number: u64,
    pub phases: Vec<WireCapturePhase>,
    pub quad_count: u32,
    pub text_region_count: u32,
    pub render_target_count: u32,
    /// GPU timing from the previous frame (one frame delayed to avoid stalls).
    ///
    /// Present when the `gpu-profiler` feature is enabled on lumina and the
    /// device supports `TIMESTAMP_QUERY`. `None` on first frame or when unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_timing: Option<WireGpuFrameTiming>,
    /// CPU frame wall time, phase spans, damage tracking, buffer upload, and
    /// text cache telemetry. Present when the app is built with `profiler`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<WireFrameProfile>,
}

/// Per-frame CPU, damage, upload, and text-cache profiling metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireFrameProfile {
    /// Total CPU wall-clock time for the frame in microseconds (excluding vsync wait).
    pub wall_time_us: f64,
    /// Named CPU phase timings recorded during the frame (`app:rebuild`, `app:tick`,
    /// `app:layout`, and compositor phases).
    pub cpu_phases: Vec<WireCpuSpan>,
    /// Number of damaged regions this frame.
    pub damage_region_count: u32,
    /// Fraction of the viewport damaged (`0.0..=1.0`).
    pub damage_area_fraction: f32,
    /// Delta buffer upload statistics for this frame.
    pub delta_upload: WireDeltaUploadStats,
    /// Text instance cache statistics for this frame, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_cache: Option<WireTextCacheStats>,
}

/// One named CPU phase span within a frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCpuSpan {
    pub label: String,
    pub duration_us: f64,
}

/// Buffer delta-upload statistics for a single frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireDeltaUploadStats {
    pub total_instances: u32,
    pub dirty_instances: u32,
    pub bytes_uploaded: u64,
    pub full_upload: bool,
}

/// Text instance cache hit/miss counters for a single frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTextCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub stale_misses: u64,
    pub entries: usize,
}

/// A single render phase within a frame capture.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCapturePhase {
    pub name: String,
    pub draw_calls: u32,
    pub instances: u32,
    pub render_target_size: (u32, u32),
    /// GPU execution time for this phase in microseconds.
    ///
    /// Present when GPU profiling is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_us: Option<f64>,
}

/// GPU timing summary for an entire frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireGpuFrameTiming {
    /// Per-pass GPU timing results.
    pub passes: Vec<WireGpuPassTiming>,
    /// Total GPU frame time in microseconds.
    pub gpu_total_us: f64,
}

/// GPU timing for a single render pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireGpuPassTiming {
    /// Pass label (e.g., "sdf_render", "blur", "composite").
    pub label: String,
    /// GPU execution time in microseconds.
    pub gpu_us: f64,
}

/// Input replayed into the app as if the user had produced it.
///
/// Positions are logical pixels relative to the window's content area — the
/// same space as [`WidgetSnapshot::bounds`] — so a tool never needs to know
/// where the window sits on screen. That is what makes driving an app
/// possible on Wayland, which does not expose window positions to clients.
///
/// Pointer input is replayed as winit window events and takes the app's
/// real input path. Keyboard input enters at Lumina's key-event level
/// because winit key events cannot be constructed outside winit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "input")]
pub enum SyntheticInput {
    /// Move the pointer to a position.
    PointerMove { x: f32, y: f32 },
    /// Move the pointer to a position and press a button
    /// (0 = left, 1 = right, 2 = middle, 3 = back, 4 = forward).
    PointerDown { x: f32, y: f32, button: u8 },
    /// Move the pointer to a position and release a button.
    PointerUp { x: f32, y: f32, button: u8 },
    /// Move, press, and release: a full click at a position.
    Click { x: f32, y: f32, button: u8 },
    /// Turn the mouse wheel by whole lines, in winit's `LineDelta`
    /// convention: positive `lines_y` scrolls up, positive `lines_x` scrolls
    /// left. When a position is given the pointer moves there first;
    /// otherwise the wheel turns wherever the pointer last was.
    Scroll {
        x: Option<f32>,
        y: Option<f32>,
        lines_x: f32,
        lines_y: f32,
    },
    /// Press and release one key by name: `enter`, `tab`, `escape`, `space`,
    /// `backspace`, `delete`, arrows, `home`/`end`/`pageup`/`pagedown`,
    /// `f1`–`f12`, or a single character, with optional modifiers (`shift`,
    /// `ctrl`, `alt`, `cmd`/`meta`/`super`, `primary`).
    KeyPress {
        key: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    /// Type a string, one character event per character.
    Text { text: String },
}

/// Commands sent from tools to the inspected app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method")]
#[non_exhaustive]
pub enum InspectorCommand {
    /// Request a full widget tree snapshot.
    RequestSnapshot,
    /// Highlight a node in the running app's inspector overlay.
    Highlight { id: u64 },
    /// Select a node (persistent highlight + log info).
    Select { id: u64 },
    /// Clear the current highlight/selection.
    ClearSelection,
    /// Request the editable style snapshot for a single inspected node.
    RequestNodeStyle { id: u64 },
    /// Apply a typed live-editing property override on a node.
    SetProperty { id: u64, property: LiveProperty },
    /// Clear one live-editing property override on a node, restoring its base value.
    ClearProperty { id: u64, field: LivePropertyField },
    /// Clear every active live-editing property override across the app.
    ClearAllProperties,
    /// Start streaming frame capture data.
    EnableFrameCapture,
    /// Stop streaming frame capture data.
    DisableFrameCapture,
    /// Set the GPU debug overlay mode.
    SetDebugOverlay { mode: String },
    /// Query the current debug overlay mode.
    QueryDebugOverlay,
    /// Start forwarding tracing spans and events.
    EnableTracing {
        level: String,
        target: Option<String>,
    },
    /// Stop forwarding tracing data.
    DisableTracing,
    /// Request the window's position and content area size.
    RequestWindowInfo,
    /// Request a new window content size in logical pixels.
    ///
    /// This is a request to the windowing system: the window manager may
    /// clamp the size or apply it asynchronously. Query the actual size
    /// afterwards via `RequestWindowInfo` rather than assuming success.
    Resize {
        /// Target content width in logical pixels.
        width: f32,
        /// Target content height in logical pixels.
        height: f32,
    },
    /// Replay input into the app. The app answers with
    /// [`ProtocolMessage::InputAck`] carrying the same `seq` once the input
    /// has been dispatched and a frame rendered.
    InjectInput { seq: u64, input: SyntheticInput },
    /// Capture the window's next presented frame. The app answers with
    /// [`ProtocolMessage::Screenshot`] or [`ProtocolMessage::ScreenshotFailed`].
    CaptureScreenshot,
    /// Start recording where every view is painted, frame by frame, for the
    /// continuity test. The app samples the next frame it presents as the
    /// baseline and answers with [`ProtocolMessage::ContinuityRecordingStarted`];
    /// send the interaction under test only after that, or its first frame
    /// is the baseline and the change is never seen. Replaces a recording
    /// already running.
    StartContinuityRecording,
    /// Stop recording after the next presented frame, and analyse it. The
    /// app answers with [`ProtocolMessage::ContinuityReport`], or
    /// [`ProtocolMessage::ContinuityFailed`] when nothing was recording.
    StopContinuityRecording,
}

/// Top-level protocol message wrapper.
///
/// Every message on the wire is either a request (command from tool),
/// a response (snapshot from app), or an event (push notification from app).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
#[non_exhaustive]
pub enum ProtocolMessage {
    /// Command from an external tool to the app.
    Command(InspectorCommand),
    /// Full tree snapshot from the app.
    Snapshot { root: WidgetSnapshot },
    /// Per-frame render performance data.
    FrameCapture(WireFrameCapture),
    /// A tracing span was opened.
    SpanOpen {
        id: u64,
        parent_id: Option<u64>,
        name: String,
        target: String,
        level: String,
        fields: HashMap<String, serde_json::Value>,
        timestamp_us: u64,
    },
    /// A tracing span was closed.
    SpanClose { id: u64, duration_us: u64 },
    /// Window position and content area information.
    WindowInfo {
        /// Screen X of the content area's top-left corner.
        content_x: i32,
        /// Screen Y of the content area's top-left corner.
        content_y: i32,
        /// Content area width in physical pixels.
        content_width: u32,
        /// Content area height in physical pixels.
        content_height: u32,
        /// Display scale factor.
        scale_factor: f64,
    },
    /// A tracing event (log message within a span).
    TracingEvent {
        span_id: Option<u64>,
        target: String,
        level: String,
        message: String,
        fields: HashMap<String, serde_json::Value>,
        timestamp_us: u64,
    },
    /// Injected input was dispatched (and a frame rendered), or rejected.
    InputAck {
        /// The `seq` of the [`InspectorCommand::InjectInput`] this answers.
        seq: u64,
        /// Why the input could not be replayed, e.g. an unknown key name.
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// A frame read back from the app's swapchain.
    Screenshot {
        /// Width in physical pixels.
        width: u32,
        /// Height in physical pixels.
        height: u32,
        /// The frame as a base64-encoded PNG.
        png_base64: String,
    },
    /// The app could not read its frame back (no renderer, or the surface
    /// does not support readback).
    ScreenshotFailed { reason: String },
    /// A continuity recording has sampled its baseline frame.
    ContinuityRecordingStarted,
    /// What a continuity recording found.
    ContinuityReport {
        report: lumina::tools::ContinuityReport,
    },
    /// A continuity recording could not be reported.
    ContinuityFailed { reason: String },
    /// The inspected app's selected element changed (e.g. user picked an
    /// element in the running app with the F12 inspector).
    SelectionChanged {
        /// Newly selected widget ID, or `None` when selection was cleared.
        id: Option<u64>,
    },
    /// Authored editable style and active live-override state for a single
    /// inspected node, sent in response to [`InspectorCommand::RequestNodeStyle`]
    /// or after applying/clearing live overrides.
    NodeStyle { style: LiveStyleSnapshot },
    /// Response to [`InspectorCommand::RequestNodeStyle`] when `id` is no
    /// longer present in the live tree (e.g. stale after a rebuild).
    NodeStyleNotFound { id: u64 },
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
            role: s.role,
            label: s.label,
            text: s.text,
            value: s.value,
            disabled: s.disabled,
            expanded: s.expanded,
            selected: s.selected,
            checked: s.checked,
            focused: None,
        }
    }
}

impl From<WidgetSnapshot> for LuminaSnapshot {
    fn from(s: WidgetSnapshot) -> Self {
        let mut out = Self::default();
        out.id = s.id;
        out.type_name = s.type_name;
        out.display_label = s.display_label;
        out.bounds = s.bounds;
        out.padding = s.padding;
        out.margin = s.margin;
        out.children = s.children.into_iter().map(Into::into).collect();
        out.role = s.role;
        out.label = s.label;
        out.text = s.text;
        out.value = s.value;
        out.disabled = s.disabled;
        out.expanded = s.expanded;
        out.selected = s.selected;
        out.checked = s.checked;
        out
    }
}

impl InspectorCommand {
    /// Converts to a lumina core command, if this is a core inspector command.
    ///
    /// Returns `None` for devtools-only control commands (frame capture,
    /// debug overlay, tracing) that should be handled by the devtools layer.
    pub fn into_lumina_command(self) -> Option<LuminaCommand> {
        match self {
            Self::RequestSnapshot => Some(LuminaCommand::RequestSnapshot),
            Self::Highlight { id } => Some(LuminaCommand::Highlight { id }),
            Self::Select { id } => Some(LuminaCommand::Select { id }),
            Self::ClearSelection => Some(LuminaCommand::ClearSelection),
            Self::RequestNodeStyle { id } => Some(LuminaCommand::RequestNodeStyle { id }),
            Self::SetProperty { id, property } => Some(LuminaCommand::SetProperty { id, property }),
            Self::ClearProperty { id, field } => Some(LuminaCommand::ClearProperty { id, field }),
            Self::ClearAllProperties => Some(LuminaCommand::ClearAllProperties),
            Self::EnableFrameCapture
            | Self::DisableFrameCapture
            | Self::SetDebugOverlay { .. }
            | Self::QueryDebugOverlay
            | Self::EnableTracing { .. }
            | Self::DisableTracing
            | Self::RequestWindowInfo
            | Self::Resize { .. }
            | Self::InjectInput { .. }
            | Self::CaptureScreenshot
            | Self::StartContinuityRecording
            | Self::StopContinuityRecording => None,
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
            LuminaCommand::RequestNodeStyle { id } => Self::RequestNodeStyle { id },
            LuminaCommand::SetProperty { id, property } => Self::SetProperty { id, property },
            LuminaCommand::ClearProperty { id, field } => Self::ClearProperty { id, field },
            LuminaCommand::ClearAllProperties => Self::ClearAllProperties,
            LuminaCommand::RequestWindowInfo => Self::RequestWindowInfo,
            LuminaCommand::Resize { width, height } => Self::Resize { width, height },
            _ => Self::RequestSnapshot,
        }
    }
}

// =============================================================================
// Frame capture conversions
// =============================================================================

impl WireFrameCapture {
    /// Builds a wire frame capture from a compositor [`lumina::FrameCapture`]
    /// and an optional [`lumina::FrameProfile`] from the same frame.
    pub fn from_capture_and_profile(
        fc: lumina::FrameCapture,
        profile: Option<&lumina::FrameProfile>,
    ) -> Self {
        let mut wire = Self::from(fc);
        wire.profile = profile.map(WireFrameProfile::from);
        wire
    }
}

impl From<&lumina::FrameProfile> for WireFrameProfile {
    fn from(fp: &lumina::FrameProfile) -> Self {
        Self {
            wall_time_us: fp.wall_time_us,
            cpu_phases: fp
                .cpu_phases
                .iter()
                .map(|s| WireCpuSpan {
                    label: s.label.to_string(),
                    duration_us: s.duration_us,
                })
                .collect(),
            damage_region_count: fp.damage_region_count,
            damage_area_fraction: fp.damage_area_fraction,
            delta_upload: WireDeltaUploadStats {
                total_instances: fp.delta_upload.total_instances,
                dirty_instances: fp.delta_upload.dirty_instances,
                bytes_uploaded: fp.delta_upload.bytes_uploaded,
                full_upload: fp.delta_upload.full_upload,
            },
            text_cache: fp.text_cache.as_ref().map(|tc| WireTextCacheStats {
                hits: tc.hits,
                misses: tc.misses,
                stale_misses: tc.stale_misses,
                entries: tc.entries,
            }),
        }
    }
}

impl From<lumina::FrameCapture> for WireFrameCapture {
    fn from(fc: lumina::FrameCapture) -> Self {
        let gpu_timing = fc.gpu_timing.map(|t| WireGpuFrameTiming {
            passes: t
                .passes
                .into_iter()
                .map(|p| WireGpuPassTiming {
                    label: p.label.to_string(),
                    gpu_us: p.gpu_us,
                })
                .collect(),
            gpu_total_us: t.gpu_total_us,
        });

        Self {
            frame_number: fc.frame_number,
            phases: fc.phases.into_iter().map(Into::into).collect(),
            quad_count: fc.quad_count,
            text_region_count: fc.text_region_count,
            render_target_count: fc.render_target_count,
            gpu_timing,
            profile: None,
        }
    }
}

impl From<lumina::CapturePhase> for WireCapturePhase {
    fn from(cp: lumina::CapturePhase) -> Self {
        Self {
            name: cp.name,
            draw_calls: cp.draw_calls,
            instances: cp.instances,
            render_target_size: cp.render_target_size,
            gpu_us: cp.gpu_us,
        }
    }
}

// =============================================================================
// Debug overlay helpers
// =============================================================================

/// Returns `true` if the given string is a valid debug overlay mode.
pub fn is_valid_debug_overlay(mode: &str) -> bool {
    matches!(
        mode,
        "none" | "z_index" | "render_layer" | "material_id" | "wireframe"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> LuminaSnapshot {
        let mut child = LuminaSnapshot::default();
        child.id = 2;
        child.type_name = "Label".to_string();
        child.display_label = "Submit".to_string();
        child.bounds = [14.0, 24.0, 92.0, 32.0];
        child.label = Some("Submit".to_string());
        child.text = Some("Submit".to_string());

        let mut root = LuminaSnapshot::default();
        root.id = 1;
        root.type_name = "Button".to_string();
        root.display_label = "Submit".to_string();
        root.bounds = [10.0, 20.0, 100.0, 40.0];
        root.padding = [4.0, 8.0, 4.0, 8.0];
        root.children = vec![child];
        root.role = Some("Button".to_string());
        root.label = Some("Submit".to_string());
        root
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
    fn command_conversion_round_trips() {
        let commands = vec![
            InspectorCommand::RequestSnapshot,
            InspectorCommand::Highlight { id: 1 },
            InspectorCommand::Select { id: 2 },
            InspectorCommand::ClearSelection,
            InspectorCommand::RequestNodeStyle { id: 3 },
            InspectorCommand::SetProperty {
                id: 3,
                property: LiveProperty::Width(lumina::Dimension::Px(100.0)),
            },
            InspectorCommand::ClearProperty {
                id: 3,
                field: LivePropertyField::Width,
            },
            InspectorCommand::ClearAllProperties,
        ];

        for cmd in commands {
            let lumina: LuminaCommand = cmd.clone().into_lumina_command().unwrap();
            let back: InspectorCommand = lumina.into();
            let json_original = serde_json::to_string(&cmd).unwrap();
            let json_back = serde_json::to_string(&back).unwrap();
            assert_eq!(json_original, json_back);
        }
    }

    #[test]
    fn devtools_only_commands_return_none() {
        let commands = vec![
            InspectorCommand::EnableFrameCapture,
            InspectorCommand::DisableFrameCapture,
            InspectorCommand::SetDebugOverlay {
                mode: "wireframe".into(),
            },
            InspectorCommand::QueryDebugOverlay,
            InspectorCommand::EnableTracing {
                level: "debug".into(),
                target: None,
            },
            InspectorCommand::DisableTracing,
            InspectorCommand::Resize {
                width: 600.0,
                height: 400.0,
            },
            InspectorCommand::InjectInput {
                seq: 1,
                input: SyntheticInput::Click {
                    x: 1.0,
                    y: 2.0,
                    button: 0,
                },
            },
            InspectorCommand::CaptureScreenshot,
        ];

        for cmd in commands {
            assert!(cmd.into_lumina_command().is_none());
        }
    }

    #[test]
    fn inject_input_wire_format() {
        let cmd = ProtocolMessage::Command(InspectorCommand::InjectInput {
            seq: 7,
            input: SyntheticInput::Scroll {
                x: Some(10.0),
                y: None,
                lines_x: 0.0,
                lines_y: -3.0,
            },
        });
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(
            json,
            r#"{"type":"Command","method":"InjectInput","seq":7,"input":{"input":"Scroll","x":10.0,"y":null,"lines_x":0.0,"lines_y":-3.0}}"#
        );
        let back: ProtocolMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            ProtocolMessage::Command(InspectorCommand::InjectInput { seq: 7, .. })
        ));
    }

    #[test]
    fn synthetic_input_round_trips_every_variant() {
        let inputs = vec![
            SyntheticInput::PointerMove { x: 1.0, y: 2.0 },
            SyntheticInput::PointerDown {
                x: 1.0,
                y: 2.0,
                button: 1,
            },
            SyntheticInput::PointerUp {
                x: 1.0,
                y: 2.0,
                button: 1,
            },
            SyntheticInput::Click {
                x: 3.0,
                y: 4.0,
                button: 0,
            },
            SyntheticInput::Scroll {
                x: None,
                y: None,
                lines_x: 1.0,
                lines_y: 0.0,
            },
            SyntheticInput::KeyPress {
                key: "enter".into(),
                modifiers: Vec::new(),
            },
            SyntheticInput::KeyPress {
                key: "z".into(),
                modifiers: vec!["cmd".into(), "shift".into()],
            },
            SyntheticInput::Text {
                text: "hello".into(),
            },
        ];
        for input in inputs {
            let json = serde_json::to_string(&input).unwrap();
            let back: SyntheticInput = serde_json::from_str(&json).unwrap();
            assert_eq!(back, input);
        }
    }

    #[test]
    fn input_ack_omits_absent_error() {
        let ok = ProtocolMessage::InputAck {
            seq: 3,
            error: None,
        };
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"type":"InputAck","seq":3}"#
        );
        let rejected = ProtocolMessage::InputAck {
            seq: 4,
            error: Some("unrecognized key".into()),
        };
        assert_eq!(
            serde_json::to_string(&rejected).unwrap(),
            r#"{"type":"InputAck","seq":4,"error":"unrecognized key"}"#
        );
    }

    #[test]
    fn key_press_without_modifiers_is_backward_compatible() {
        let legacy = r#"{"input":"KeyPress","key":"enter"}"#;
        let parsed: SyntheticInput = serde_json::from_str(legacy).unwrap();
        assert_eq!(
            parsed,
            SyntheticInput::KeyPress {
                key: "enter".into(),
                modifiers: Vec::new(),
            }
        );
        // Empty modifiers are omitted on the wire.
        assert_eq!(serde_json::to_string(&parsed).unwrap(), legacy);

        let chord = SyntheticInput::KeyPress {
            key: "z".into(),
            modifiers: vec!["cmd".into(), "shift".into()],
        };
        let json = serde_json::to_string(&chord).unwrap();
        assert_eq!(
            json,
            r#"{"input":"KeyPress","key":"z","modifiers":["cmd","shift"]}"#
        );
        assert_eq!(
            serde_json::from_str::<SyntheticInput>(&json).unwrap(),
            chord
        );
    }

    #[test]
    fn screenshot_messages_wire_format() {
        let shot = ProtocolMessage::Screenshot {
            width: 2,
            height: 1,
            png_base64: "AAAA".into(),
        };
        assert_eq!(
            serde_json::to_string(&shot).unwrap(),
            r#"{"type":"Screenshot","width":2,"height":1,"png_base64":"AAAA"}"#
        );
        let failed = ProtocolMessage::ScreenshotFailed {
            reason: "no COPY_SRC".into(),
        };
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"type":"ScreenshotFailed","reason":"no COPY_SRC"}"#
        );
        assert_eq!(
            serde_json::to_string(&ProtocolMessage::Command(
                InspectorCommand::CaptureScreenshot
            ))
            .unwrap(),
            r#"{"type":"Command","method":"CaptureScreenshot"}"#
        );
    }

    #[test]
    fn resize_command_wire_format() {
        let cmd = InspectorCommand::Resize {
            width: 600.0,
            height: 400.0,
        };
        let msg = ProtocolMessage::Command(cmd);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"method\":\"Resize\""));

        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            ProtocolMessage::Command(InspectorCommand::Resize { width, height }) => {
                assert_eq!(width, 600.0);
                assert_eq!(height, 400.0);
            }
            _ => panic!("expected Resize command"),
        }
    }

    #[test]
    fn resize_command_converts_from_lumina() {
        let lumina_cmd = LuminaCommand::Resize {
            width: 1024.0,
            height: 768.0,
        };
        let wire: InspectorCommand = lumina_cmd.into();
        match wire {
            InspectorCommand::Resize { width, height } => {
                assert_eq!(width, 1024.0);
                assert_eq!(height, 768.0);
            }
            _ => panic!("expected Resize"),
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

    #[test]
    fn continuity_report_round_trips_json() {
        use lumina::tools::{Change, ContinuityReport, Discontinuity};

        let report = ContinuityReport {
            beside_motion: vec![Discontinuity {
                name: "workshop-canvas".into(),
                key: "workshop-canvas".into(),
                frame: 1,
                changes: vec![Change::Resized],
                before: Some([0.0, 0.0, 848.0, 720.0]),
                after: Some([0.0, 0.0, 1200.0, 720.0]),
            }],
            instant: Vec::new(),
            frames: 6,
            truncated: false,
        };
        let msg = ProtocolMessage::ContinuityReport {
            report: report.clone(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"ContinuityReport\""));
        match serde_json::from_str::<ProtocolMessage>(&json).unwrap() {
            ProtocolMessage::ContinuityReport { report: back } => assert_eq!(back, report),
            other => panic!("expected ContinuityReport, got {other:?}"),
        }

        let json = serde_json::to_string(&ProtocolMessage::Command(
            InspectorCommand::StartContinuityRecording,
        ))
        .unwrap();
        assert!(json.contains("\"method\":\"StartContinuityRecording\""));
    }

    #[test]
    fn wire_frame_capture_round_trips_json() {
        let capture = WireFrameCapture {
            frame_number: 42,
            phases: vec![WireCapturePhase {
                name: "shape_pass".into(),
                draw_calls: 5,
                instances: 120,
                render_target_size: (1920, 1080),
                gpu_us: None,
            }],
            quad_count: 200,
            text_region_count: 15,
            render_target_count: 3,
            gpu_timing: None,
            profile: None,
        };
        let msg = ProtocolMessage::FrameCapture(capture);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"FrameCapture\""));
        assert!(!json.contains("\"profile\""));

        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            ProtocolMessage::FrameCapture(fc) => {
                assert_eq!(fc.frame_number, 42);
                assert_eq!(fc.phases.len(), 1);
                assert_eq!(fc.phases[0].draw_calls, 5);
                assert!(fc.profile.is_none());
            }
            _ => panic!("expected FrameCapture"),
        }
    }

    #[test]
    fn wire_frame_capture_with_profile_round_trips_json() {
        let capture = WireFrameCapture {
            frame_number: 7,
            phases: vec![],
            quad_count: 40,
            text_region_count: 6,
            render_target_count: 2,
            gpu_timing: None,
            profile: Some(WireFrameProfile {
                wall_time_us: 3250.5,
                cpu_phases: vec![
                    WireCpuSpan {
                        label: "app:rebuild".into(),
                        duration_us: 420.0,
                    },
                    WireCpuSpan {
                        label: "app:layout".into(),
                        duration_us: 810.0,
                    },
                ],
                damage_region_count: 2,
                damage_area_fraction: 0.25,
                delta_upload: WireDeltaUploadStats {
                    total_instances: 120,
                    dirty_instances: 12,
                    bytes_uploaded: 816,
                    full_upload: false,
                },
                text_cache: Some(WireTextCacheStats {
                    hits: 50,
                    misses: 2,
                    stale_misses: 0,
                    entries: 64,
                }),
            }),
        };
        let json = serde_json::to_string(&ProtocolMessage::FrameCapture(capture)).unwrap();
        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            ProtocolMessage::FrameCapture(fc) => {
                let prof = fc.profile.expect("profile should round-trip");
                assert!((prof.wall_time_us - 3250.5).abs() < 1e-6);
                assert_eq!(prof.cpu_phases.len(), 2);
                assert_eq!(prof.damage_region_count, 2);
                assert!((prof.damage_area_fraction - 0.25).abs() < 1e-6);
                assert_eq!(prof.delta_upload.dirty_instances, 12);
                assert_eq!(prof.text_cache.unwrap().hits, 50);
            }
            _ => panic!("expected FrameCapture"),
        }
    }

    #[test]
    fn frame_capture_command_wire_format() {
        let cmd = InspectorCommand::EnableFrameCapture;
        let msg = ProtocolMessage::Command(cmd);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"method\":\"EnableFrameCapture\""));

        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            ProtocolMessage::Command(InspectorCommand::EnableFrameCapture) => {}
            _ => panic!("expected EnableFrameCapture command"),
        }
    }

    #[test]
    fn debug_overlay_command_wire_format() {
        let cmd = InspectorCommand::SetDebugOverlay {
            mode: "wireframe".into(),
        };
        let msg = ProtocolMessage::Command(cmd);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"method\":\"SetDebugOverlay\""));
        assert!(json.contains("\"wireframe\""));
    }

    #[test]
    fn tracing_command_wire_format() {
        let cmd = InspectorCommand::EnableTracing {
            level: "debug".into(),
            target: Some("lumina::compositor".into()),
        };
        let msg = ProtocolMessage::Command(cmd);
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"method\":\"EnableTracing\""));

        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            ProtocolMessage::Command(InspectorCommand::EnableTracing { level, target }) => {
                assert_eq!(level, "debug");
                assert_eq!(target.as_deref(), Some("lumina::compositor"));
            }
            _ => panic!("expected EnableTracing command"),
        }
    }

    #[test]
    fn span_open_wire_format() {
        let mut fields = std::collections::HashMap::new();
        fields.insert("quads".into(), serde_json::json!(42));
        let msg = ProtocolMessage::SpanOpen {
            id: 1,
            parent_id: None,
            name: "render_pass".into(),
            target: "lumina::compositor".into(),
            level: "INFO".into(),
            fields,
            timestamp_us: 12345,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"SpanOpen\""));

        let deserialized: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match deserialized {
            ProtocolMessage::SpanOpen { id, name, .. } => {
                assert_eq!(id, 1);
                assert_eq!(name, "render_pass");
            }
            _ => panic!("expected SpanOpen"),
        }
    }

    #[test]
    fn valid_debug_overlay_modes() {
        assert!(is_valid_debug_overlay("none"));
        assert!(is_valid_debug_overlay("z_index"));
        assert!(is_valid_debug_overlay("render_layer"));
        assert!(is_valid_debug_overlay("material_id"));
        assert!(is_valid_debug_overlay("wireframe"));
        assert!(!is_valid_debug_overlay("invalid"));
    }

    #[test]
    fn selection_changed_wire_format() {
        let selected = ProtocolMessage::SelectionChanged { id: Some(42) };
        let json = serde_json::to_string(&selected).unwrap();
        assert_eq!(json, r#"{"type":"SelectionChanged","id":42}"#);
        let back: ProtocolMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            ProtocolMessage::SelectionChanged { id: Some(42) }
        ));

        let cleared = ProtocolMessage::SelectionChanged { id: None };
        let json = serde_json::to_string(&cleared).unwrap();
        assert_eq!(json, r#"{"type":"SelectionChanged","id":null}"#);
        let back: ProtocolMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            ProtocolMessage::SelectionChanged { id: None }
        ));
    }
}
