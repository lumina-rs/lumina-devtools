//! Inspector protocol message types.
//!
//! Defines the JSON messages exchanged between a Lumina app and external
//! inspection tools. All types are serializable and transport-agnostic.
//!
//! The devtools protocol types use internally-tagged serde representations
//! (e.g., `#[serde(tag = "type")]`, `#[serde(tag = "method")]`) for a cleaner
//! wire format. Core data types ([`WidgetSnapshot`], [`LiveProperty`],
//! [`LiveStyleSnapshot`]) are re-exported directly from `lumina::tools`, while
//! [`InspectorCommand`] maps its core variants 1:1 with
//! `lumina::tools::InspectorCommand`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use lumina::tools::InspectorCommand as LuminaCommand;
pub use lumina::tools::{
    KeyStability, LiveProperty, LivePropertyField, LiveStyleSnapshot, WidgetSnapshot,
};

/// Summary of an open application window exposed over the devtools protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WindowSummary {
    /// Stable app-assigned window identifier (e.g. `"primary"` or `"window-2"`).
    pub id: String,
    /// Human-readable window title.
    pub title: String,
    /// Content area width in physical pixels.
    pub width: u32,
    /// Content area height in physical pixels.
    pub height: u32,
    /// Display scale factor (physical pixels per logical pixel).
    pub scale_factor: f64,
    /// Whether this is the application's primary window.
    pub is_primary: bool,
    /// Whether this window currently holds OS input focus.
    pub is_focused: bool,
}

impl WindowSummary {
    /// Creates a new [`WindowSummary`].
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        width: u32,
        height: u32,
        scale_factor: f64,
        is_primary: bool,
        is_focused: bool,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            width,
            height,
            scale_factor,
            is_primary,
            is_focused,
        }
    }
}

/// Per-frame rendering performance data from the compositor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WireFrameCapture {
    /// Monotonic frame index reported by the compositor.
    pub frame_number: u64,
    /// Per-phase draw/instance breakdown for this frame.
    pub phases: Vec<WireCapturePhase>,
    /// Total quads submitted this frame.
    pub quad_count: u32,
    /// Total text regions submitted this frame.
    pub text_region_count: u32,
    /// Number of render targets used this frame.
    pub render_target_count: u32,
    /// GPU timing from the previous frame (one frame delayed to avoid stalls).
    ///
    /// Present when the `gpu-profiler` feature is enabled on both `lumina-devtools`
    /// and `lumina-engine` and the device supports `TIMESTAMP_QUERY`. `None` on first
    /// frame or when unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_timing: Option<WireGpuFrameTiming>,
    /// CPU frame wall time, phase spans, damage tracking, buffer upload, and
    /// text cache telemetry. Present when the app is built with `profiler`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<WireFrameProfile>,
}

/// Per-frame CPU, damage, upload, and text-cache profiling metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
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
#[non_exhaustive]
pub struct WireCpuSpan {
    /// Phase label (e.g., `"app:layout"`, `"compositor:prepare"`).
    pub label: String,
    /// Elapsed CPU time for this span in microseconds.
    pub duration_us: f64,
}

/// Buffer delta-upload statistics for a single frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WireDeltaUploadStats {
    /// Total instances in the frame buffer.
    pub total_instances: u32,
    /// Instances rewritten by the delta uploader this frame.
    pub dirty_instances: u32,
    /// Total bytes written to GPU buffers this frame.
    pub bytes_uploaded: u64,
    /// Whether the entire buffer was re-uploaded rather than patched incrementally.
    pub full_upload: bool,
}

/// Text instance cache hit/miss counters for a single frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WireTextCacheStats {
    /// Cache hits for unchanged text regions.
    pub hits: u64,
    /// Cache misses requiring glyph re-shaping/re-emission.
    pub misses: u64,
    /// Misses caused by stale/invalidated entries.
    pub stale_misses: u64,
    /// Total entries currently resident in the text cache.
    pub entries: u64,
}

/// A single render phase within a frame capture.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WireCapturePhase {
    /// Name of the render phase.
    pub name: String,
    /// Number of draw calls issued in this phase.
    pub draw_calls: u32,
    /// Number of primitive instances drawn in this phase.
    pub instances: u32,
    /// Render target dimensions `(width, height)` in physical pixels.
    pub render_target_size: (u32, u32),
    /// GPU execution time for this phase in microseconds.
    ///
    /// Present when GPU profiling is active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_us: Option<f64>,
}

/// GPU timing summary for an entire frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WireGpuFrameTiming {
    /// Per-pass GPU timing results.
    pub passes: Vec<WireGpuPassTiming>,
    /// Total GPU frame time in microseconds.
    pub gpu_total_us: f64,
}

/// GPU timing for a single render pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[non_exhaustive]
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
#[non_exhaustive]
pub enum SyntheticInput {
    /// Move the pointer to a position.
    PointerMove {
        /// X coordinate in logical window-content pixels.
        x: f32,
        /// Y coordinate in logical window-content pixels.
        y: f32,
    },
    /// Move the pointer to a position and press a button
    /// (0 = left, 1 = right, 2 = middle, 3 = back, 4 = forward).
    PointerDown {
        /// X coordinate in logical window-content pixels.
        x: f32,
        /// Y coordinate in logical window-content pixels.
        y: f32,
        /// Mouse button index (`0` = left, `1` = right, `2` = middle, `3` = back, `4` = forward).
        button: u8,
    },
    /// Move the pointer to a position and release a button.
    PointerUp {
        /// X coordinate in logical window-content pixels.
        x: f32,
        /// Y coordinate in logical window-content pixels.
        y: f32,
        /// Mouse button index (`0` = left, `1` = right, `2` = middle, `3` = back, `4` = forward).
        button: u8,
    },
    /// Move, press, and release: a full click at a position.
    Click {
        /// X coordinate in logical window-content pixels.
        x: f32,
        /// Y coordinate in logical window-content pixels.
        y: f32,
        /// Mouse button index (`0` = left, `1` = right, `2` = middle, `3` = back, `4` = forward).
        button: u8,
    },
    /// Turn the mouse wheel by whole lines, in winit's `LineDelta`
    /// convention: positive `lines_y` scrolls up, positive `lines_x` scrolls
    /// left. When a position is given the pointer moves there first;
    /// otherwise the wheel turns wherever the pointer last was.
    Scroll {
        /// Optional target X in logical window-content pixels.
        x: Option<f32>,
        /// Optional target Y in logical window-content pixels.
        y: Option<f32>,
        /// Horizontal scroll delta in lines (positive = left).
        lines_x: f32,
        /// Vertical scroll delta in lines (positive = up).
        lines_y: f32,
    },
    /// Press and release one key by name: `enter`, `tab`, `escape`, `space`,
    /// `backspace`, `delete`, arrows, `home`/`end`/`pageup`/`pagedown`,
    /// `f1`–`f12`, or a single character, with optional modifiers (`shift`,
    /// `ctrl`, `alt`, `cmd`/`meta`/`super`, `primary`).
    KeyPress {
        /// Key name or single character to press.
        key: String,
        /// Optional modifier names held during the press.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    /// Type a string, one character event per character.
    Text {
        /// UTF-8 text to dispatch as character events.
        text: String,
    },
}

/// GPU compositor debug overlay mode transmitted on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WireDebugOverlayMode {
    /// No debug overlay active.
    #[default]
    None,
    /// Z-index heatmap visualization.
    ZIndex,
    /// Render layer visualization.
    RenderLayer,
    /// Material ID visualization.
    MaterialId,
    /// Wireframe outline visualization.
    Wireframe,
}

impl WireDebugOverlayMode {
    /// Returns the canonical wire string name for this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ZIndex => "z_index",
            Self::RenderLayer => "render_layer",
            Self::MaterialId => "material_id",
            Self::Wireframe => "wireframe",
        }
    }
}

impl std::fmt::Display for WireDebugOverlayMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error returned when parsing an unrecognized [`WireDebugOverlayMode`] name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseDebugOverlayModeError {
    invalid: String,
}

impl std::fmt::Display for ParseDebugOverlayModeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid debug overlay mode {:?}; expected one of: none, z_index, render_layer, material_id, wireframe",
            self.invalid
        )
    }
}

impl std::error::Error for ParseDebugOverlayModeError {}

impl std::str::FromStr for WireDebugOverlayMode {
    type Err = ParseDebugOverlayModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "none" => Ok(Self::None),
            "z_index" => Ok(Self::ZIndex),
            "render_layer" => Ok(Self::RenderLayer),
            "material_id" => Ok(Self::MaterialId),
            "wireframe" => Ok(Self::Wireframe),
            other => Err(ParseDebugOverlayModeError {
                invalid: other.to_string(),
            }),
        }
    }
}

#[cfg(feature = "debug-overlay")]
impl From<WireDebugOverlayMode> for lumina::DebugOverlayMode {
    fn from(mode: WireDebugOverlayMode) -> Self {
        match mode {
            WireDebugOverlayMode::None => Self::None,
            WireDebugOverlayMode::ZIndex => Self::ZIndexHeatmap,
            WireDebugOverlayMode::RenderLayer => Self::RenderLayerView,
            WireDebugOverlayMode::MaterialId => Self::MaterialIdView,
            WireDebugOverlayMode::Wireframe => Self::Wireframe,
        }
    }
}

/// Error returned by [`TryFrom<lumina::tools::InspectorCommand>`] when a newer
/// `lumina` core command variant is not recognized by this version of
/// `lumina-devtools`.
#[derive(Debug, Clone)]
pub struct UnsupportedCommandError {
    command: LuminaCommand,
}

impl UnsupportedCommandError {
    /// Returns the unrecognized core command.
    pub fn into_inner(self) -> LuminaCommand {
        self.command
    }
}

impl std::fmt::Display for UnsupportedCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "unsupported lumina inspector command: {:?}",
            self.command
        )
    }
}

impl std::error::Error for UnsupportedCommandError {}

/// Generates [`InspectorCommand`] together with bidirectional conversions to
/// `lumina::tools::InspectorCommand` from a single table so core variants
/// cannot drift between the enum, `into_lumina_command`, and `TryFrom`.
macro_rules! define_inspector_commands {
    (
        core: {
            $(
                $(#[$core_meta:meta])*
                $core_var:ident $({
                    $(
                        $(#[$core_field_meta:meta])*
                        $core_field:ident : $core_ty:ty
                    ),* $(,)?
                })?,
            )*
        },
        devtools: {
            $(
                $(#[$dt_meta:meta])*
                $dt_var:ident $({
                    $(
                        $(#[$dt_field_meta:meta])*
                        $dt_field:ident : $dt_ty:ty
                    ),* $(,)?
                })?,
            )*
        } $(,)?
    ) => {
        /// Commands sent from tools to the inspected app.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        #[serde(tag = "method")]
        #[non_exhaustive]
        pub enum InspectorCommand {
            $(
                $(#[$core_meta])*
                $core_var $({
                    $(
                        $(#[$core_field_meta])*
                        $core_field : $core_ty,
                    )*
                })?,
            )*
            $(
                $(#[$dt_meta])*
                $dt_var $({
                    $(
                        $(#[$dt_field_meta])*
                        $dt_field : $dt_ty,
                    )*
                })?,
            )*
        }

        impl InspectorCommand {
            /// Converts to a lumina core command, if this is a core inspector command.
            ///
            /// Returns `None` for devtools-only control commands (frame capture,
            /// debug overlay, tracing, input injection, screenshots, continuity)
            /// that should be handled by the devtools layer.
            pub fn into_lumina_command(self) -> Option<LuminaCommand> {
                match self {
                    $(
                        Self::$core_var $({ $($core_field),* })? => {
                            Some(LuminaCommand::$core_var $({ $($core_field),* })?)
                        }
                    )*
                    $(
                        Self::$dt_var $({ $($dt_field: _),* })? => None,
                    )*
                }
            }
        }

        impl TryFrom<LuminaCommand> for InspectorCommand {
            type Error = UnsupportedCommandError;

            fn try_from(c: LuminaCommand) -> Result<Self, Self::Error> {
                match c {
                    $(
                        LuminaCommand::$core_var $({ $($core_field),* })? => {
                            Ok(Self::$core_var $({ $($core_field),* })?)
                        }
                    )*
                    other => Err(UnsupportedCommandError { command: other }),
                }
            }
        }
    };
}

define_inspector_commands! {
    core: {
        /// Request a full widget tree snapshot.
        RequestSnapshot,
        /// Highlight a node in the running app's inspector overlay.
        Highlight {
            /// Target widget ID.
            id: u64,
        },
        /// Select a node (persistent highlight + log info).
        Select {
            /// Target widget ID.
            id: u64,
        },
        /// Clear the current highlight/selection.
        ClearSelection,
        /// Request the editable style snapshot for a single inspected node.
        RequestNodeStyle {
            /// Target widget ID.
            id: u64,
        },
        /// Apply a typed live-editing property override on a node.
        SetProperty {
            /// Target widget ID.
            id: u64,
            /// Typed property value to apply.
            property: LiveProperty,
        },
        /// Clear one live-editing property override on a node, restoring its base value.
        ClearProperty {
            /// Target widget ID.
            id: u64,
            /// Property field whose override should be cleared.
            field: LivePropertyField,
        },
        /// Clear every active live-editing property override across the app.
        ClearAllProperties,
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
    },
    devtools: {
        /// Start streaming frame capture data.
        EnableFrameCapture,
        /// Stop streaming frame capture data.
        DisableFrameCapture,
        /// Set the GPU debug overlay mode.
        SetDebugOverlay {
            /// Target GPU debug overlay mode.
            mode: WireDebugOverlayMode,
        },
        /// Start forwarding tracing spans and events.
        EnableTracing {
            /// Minimum tracing level name (e.g. `"debug"`, `"info"`).
            level: String,
            /// Optional target prefix filter (e.g. `"lumina"`).
            target: Option<String>,
        },
        /// Stop forwarding tracing data.
        DisableTracing,
        /// Replay input into the app. The app answers with
        /// [`ProtocolMessage::InputAck`] carrying the same `seq` once the input
        /// has been dispatched and a frame rendered.
        InjectInput {
            /// Caller-chosen sequence number echoed in [`ProtocolMessage::InputAck`].
            seq: u64,
            /// Input event to replay.
            input: SyntheticInput,
        },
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
        /// Clear and arm the in-process binary trace flight recorder. The app
        /// answers with [`ProtocolMessage::TraceCaptureStarted`] or
        /// [`ProtocolMessage::TraceDumpFailed`] if no recorder is attached.
        StartTraceCapture,
        /// Disarm the in-process trace flight recorder and return the binary
        /// `.lumina-trace` capture as [`ProtocolMessage::TraceDump`].
        StopTraceCapture,
        /// Snapshot the current trace flight-recorder ring buffer without
        /// clearing or disarming it, answering with [`ProtocolMessage::TraceDump`].
        DumpTraceRing,
        /// Request the list of currently open application windows and which
        /// window is targeted by devtools. The app answers with
        /// [`ProtocolMessage::WindowList`].
        ListWindows,
        /// Switch the active devtools inspection, input, and screenshot target
        /// to the window identified by `window_id`. The app answers with
        /// [`ProtocolMessage::WindowSelected`] or
        /// [`ProtocolMessage::WindowSelectFailed`].
        SelectWindow {
            /// Stable app-assigned window ID (from [`ProtocolMessage::WindowList`]).
            window_id: String,
        },
    },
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
    Snapshot {
        /// Root node of the captured widget tree.
        root: WidgetSnapshot,
    },
    /// Per-frame render performance data.
    FrameCapture(WireFrameCapture),
    /// A tracing span was opened.
    SpanOpen {
        /// Unique wire span identifier.
        id: u64,
        /// Parent wire span identifier, if nested.
        parent_id: Option<u64>,
        /// Span name.
        name: String,
        /// Tracing target module path.
        target: String,
        /// Tracing severity level string.
        level: String,
        /// Recorded key/value fields on the span.
        fields: HashMap<String, serde_json::Value>,
        /// Microseconds since tracing session start.
        timestamp_us: u64,
    },
    /// A tracing span was closed.
    SpanClose {
        /// Wire span identifier matching the earlier [`ProtocolMessage::SpanOpen`].
        id: u64,
        /// Span lifetime in microseconds.
        duration_us: u64,
    },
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
        /// Active enclosing wire span ID, if any.
        span_id: Option<u64>,
        /// Tracing target module path.
        target: String,
        /// Tracing severity level string.
        level: String,
        /// Event message text.
        message: String,
        /// Additional structured key/value fields on the event.
        fields: HashMap<String, serde_json::Value>,
        /// Microseconds since tracing session start.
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
    ScreenshotFailed {
        /// Human-readable reason the capture failed.
        reason: String,
    },
    /// A continuity recording has sampled its baseline frame.
    ContinuityRecordingStarted,
    /// What a continuity recording found.
    ContinuityReport {
        /// Continuity analysis report over the recorded frames.
        report: lumina::tools::ContinuityReport,
    },
    /// A continuity recording could not be reported.
    ContinuityFailed {
        /// Human-readable reason continuity recording failed.
        reason: String,
    },
    /// The in-process trace flight recorder has been cleared and armed.
    TraceCaptureStarted,
    /// A frozen binary `.lumina-trace` flight-recorder capture.
    TraceDump {
        /// Base64-encoded `.lumina-trace` v1 binary payload.
        trace_base64: String,
        /// Number of frames included in the capture.
        frames: u64,
        /// Number of records evicted from the ring before the snapshot.
        dropped_records: u64,
    },
    /// The app could not produce a trace capture dump.
    TraceDumpFailed {
        /// Human-readable reason the trace capture failed.
        reason: String,
    },
    /// The inspected app's selected element changed (e.g. user picked an
    /// element in the running app with the F12 inspector).
    SelectionChanged {
        /// Newly selected widget ID, or `None` when selection was cleared.
        id: Option<u64>,
    },
    /// Authored editable style and active live-override state for a single
    /// inspected node, sent in response to [`InspectorCommand::RequestNodeStyle`]
    /// or after applying/clearing live overrides.
    NodeStyle {
        /// Style snapshot for the requested node.
        style: LiveStyleSnapshot,
    },
    /// Response to [`InspectorCommand::RequestNodeStyle`] when `id` is no
    /// longer present in the live tree (e.g. stale after a rebuild).
    NodeStyleNotFound {
        /// Widget ID that could not be found.
        id: u64,
    },
    /// Open application windows and the active devtools target, sent in
    /// response to [`InspectorCommand::ListWindows`].
    WindowList {
        /// Currently open windows reported by the app.
        windows: Vec<WindowSummary>,
        /// Stable ID of the window currently targeted by devtools, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_window_id: Option<String>,
    },
    /// Confirmation that the active devtools target switched to `window_id`,
    /// sent in response to [`InspectorCommand::SelectWindow`].
    WindowSelected {
        /// Stable ID of the newly targeted window.
        window_id: String,
    },
    /// Response to [`InspectorCommand::SelectWindow`] when `window_id` could
    /// not be selected (for example, an unknown or closed window ID).
    WindowSelectFailed {
        /// Requested window ID that could not be selected.
        window_id: String,
        /// Human-readable reason the selection failed.
        reason: String,
    },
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
                entries: u64::try_from(tc.entries).unwrap_or(u64::MAX),
            }),
        }
    }
}

impl From<lumina::FrameCapture> for WireFrameCapture {
    fn from(fc: lumina::FrameCapture) -> Self {
        #[cfg(feature = "gpu-profiler")]
        let gpu_timing = fc.gpu_timing.map(|t| WireGpuFrameTiming {
            passes: t
                .passes
                .into_iter()
                .map(|p| WireGpuPassTiming {
                    label: p.label,
                    gpu_us: p.gpu_us,
                })
                .collect(),
            gpu_total_us: t.gpu_total_us,
        });
        #[cfg(not(feature = "gpu-profiler"))]
        let gpu_timing = None;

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
        #[cfg(feature = "gpu-profiler")]
        let gpu_us = cp.gpu_us;
        #[cfg(not(feature = "gpu-profiler"))]
        let gpu_us = None;

        Self {
            name: cp.name,
            draw_calls: cp.draw_calls,
            instances: cp.instances,
            render_target_size: cp.render_target_size,
            gpu_us,
        }
    }
}

#[cfg(any(
    feature = "websocket",
    feature = "wasm-websocket",
    feature = "auto-transport"
))]
pub(crate) fn is_internal_highlight_overlay(key: &str) -> bool {
    matches!(key, "__devtools_highlight" | "__inspector_highlight")
}

#[cfg(any(
    feature = "websocket",
    feature = "wasm-websocket",
    feature = "auto-transport"
))]
pub(crate) fn mark_focused(node: &mut WidgetSnapshot, focused_id: u64) -> bool {
    if node.id == focused_id {
        node.focused = Some(true);
        return true;
    }
    for child in &mut node.children {
        if mark_focused(child, focused_id) {
            return true;
        }
    }
    false
}

/// Builds a full widget tree snapshot including visible overlay layers (menus,
/// dropdowns, tooltips, modals), omitting internal inspector highlight overlays
/// and tagging the currently focused node if one is present.
#[cfg(any(
    feature = "websocket",
    feature = "wasm-websocket",
    feature = "auto-transport"
))]
pub(crate) fn snapshot_with_overlays(
    view_tree: &lumina::ViewTree,
    focused_id: Option<u64>,
) -> WidgetSnapshot {
    let mut snapshot = view_tree.snapshot();
    for layer in view_tree.overlays() {
        if is_internal_highlight_overlay(&layer.key) {
            continue;
        }
        snapshot.children.push(layer.tree.snapshot());
    }
    if let Some(id) = focused_id {
        mark_focused(&mut snapshot, id);
    }
    snapshot
}

/// Synthesizes a 1-window `"primary"` [`WindowSummary`] fallback from an
/// optional renderer for single-window apps that never call `set_windows`.
#[cfg(any(
    feature = "websocket",
    feature = "wasm-websocket",
    feature = "auto-transport"
))]
pub(crate) fn synthesize_primary_window(renderer: Option<&lumina::Renderer>) -> WindowSummary {
    let (width, height, scale_factor) = match renderer {
        Some(r) => {
            if let Some((_, _, w, h, scale)) = r.window_content_origin() {
                (w, h, scale)
            } else {
                let (w, h) = r.physical_size();
                (w, h, f64::from(r.scale_factor()))
            }
        }
        None => (0, 0, 1.0),
    };
    WindowSummary::new("primary", "", width, height, scale_factor, true, true)
}

/// Returns `true` for commands that the host app runner consumes via
/// `drain_inspector_commands` (highlighting, selection, live style editing,
/// and explicit snapshot requests).
#[cfg(any(
    feature = "wasm-websocket",
    all(feature = "auto-transport", target_arch = "wasm32")
))]
pub(crate) fn is_inspector_command(cmd: &InspectorCommand) -> bool {
    matches!(
        cmd,
        InspectorCommand::Highlight { .. }
            | InspectorCommand::Select { .. }
            | InspectorCommand::ClearSelection
            | InspectorCommand::RequestNodeStyle { .. }
            | InspectorCommand::SetProperty { .. }
            | InspectorCommand::ClearProperty { .. }
            | InspectorCommand::ClearAllProperties
            | InspectorCommand::RequestSnapshot
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> WidgetSnapshot {
        let mut child = WidgetSnapshot::default();
        child.id = 2;
        child.type_name = "Label".to_string();
        child.display_label = "Submit".to_string();
        child.bounds = [14.0, 24.0, 92.0, 32.0];
        child.label = Some("Submit".to_string());
        child.text = Some("Submit".to_string());

        let mut root = WidgetSnapshot::default();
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
    fn widget_snapshot_reexport_preserves_focused_through_json() {
        let mut snap: lumina::tools::WidgetSnapshot = sample_snapshot();
        snap.focused = Some(true);

        let msg = ProtocolMessage::Snapshot { root: snap };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"focused\":true"), "{json}");
        // Child has focused: None, which should be omitted on the wire.
        assert!(!json.contains("\"focused\":null"), "{json}");

        let back: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match back {
            ProtocolMessage::Snapshot { root } => {
                assert_eq!(root.focused, Some(true));
                assert_eq!(root.children[0].focused, None);
            }
            other => panic!("expected Snapshot, got {other:?}"),
        }

        // Legacy payload without `"focused"` deserializes with `focused: None`.
        let legacy = json.replace(",\"focused\":true", "");
        let parsed: ProtocolMessage = serde_json::from_str(&legacy).unwrap();
        match parsed {
            ProtocolMessage::Snapshot { root } => assert_eq!(root.focused, None),
            other => panic!("expected Snapshot, got {other:?}"),
        }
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
            InspectorCommand::RequestWindowInfo,
            InspectorCommand::Resize {
                width: 600.0,
                height: 400.0,
            },
        ];

        for cmd in commands {
            let lumina: LuminaCommand = cmd
                .clone()
                .into_lumina_command()
                .expect("core command must map to LuminaCommand");
            let back = InspectorCommand::try_from(lumina)
                .expect("core command must round-trip from LuminaCommand");
            let json_original = serde_json::to_string(&cmd).unwrap();
            let json_back = serde_json::to_string(&back).unwrap();
            assert_eq!(json_original, json_back);
        }
    }

    #[test]
    fn request_window_info_and_resize_map_to_lumina_command() {
        assert!(matches!(
            InspectorCommand::RequestWindowInfo.into_lumina_command(),
            Some(LuminaCommand::RequestWindowInfo)
        ));
        assert!(matches!(
            InspectorCommand::Resize {
                width: 800.0,
                height: 600.0,
            }
            .into_lumina_command(),
            Some(LuminaCommand::Resize { width, height })
                if (width - 800.0).abs() < f32::EPSILON && (height - 600.0).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn devtools_only_commands_return_none() {
        let commands = vec![
            InspectorCommand::EnableFrameCapture,
            InspectorCommand::DisableFrameCapture,
            InspectorCommand::SetDebugOverlay {
                mode: WireDebugOverlayMode::Wireframe,
            },
            InspectorCommand::EnableTracing {
                level: "debug".into(),
                target: None,
            },
            InspectorCommand::DisableTracing,
            InspectorCommand::InjectInput {
                seq: 1,
                input: SyntheticInput::Click {
                    x: 1.0,
                    y: 2.0,
                    button: 0,
                },
            },
            InspectorCommand::CaptureScreenshot,
            InspectorCommand::StartContinuityRecording,
            InspectorCommand::StopContinuityRecording,
            InspectorCommand::StartTraceCapture,
            InspectorCommand::StopTraceCapture,
            InspectorCommand::DumpTraceRing,
            InspectorCommand::ListWindows,
            InspectorCommand::SelectWindow {
                window_id: "window-2".into(),
            },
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
        let wire = InspectorCommand::try_from(lumina_cmd).expect("Resize converts");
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
        let snapshot = sample_snapshot();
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
        let snapshot = sample_snapshot();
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
        let input = serde_json::json!({
            "type": "ContinuityReport",
            "report": {
                "beside_motion": [{
                    "name": "workshop-canvas",
                    "key": "workshop-canvas",
                    "frame": 1,
                    "changes": ["Resized"],
                    "before": [0.0, 0.0, 848.0, 720.0],
                    "after": [0.0, 0.0, 1200.0, 720.0]
                }],
                "instant": [],
                "frames": 6,
                "truncated": false
            }
        });
        let msg: ProtocolMessage = serde_json::from_value(input).unwrap();
        let report = match &msg {
            ProtocolMessage::ContinuityReport { report } => report.clone(),
            other => panic!("expected ContinuityReport, got {other:?}"),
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
            mode: WireDebugOverlayMode::Wireframe,
        };
        let msg = ProtocolMessage::Command(cmd);
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(
            json,
            r#"{"type":"Command","method":"SetDebugOverlay","mode":"wireframe"}"#
        );
        let back: ProtocolMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(
            back,
            ProtocolMessage::Command(InspectorCommand::SetDebugOverlay {
                mode: WireDebugOverlayMode::Wireframe
            })
        ));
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
    fn debug_overlay_mode_parse_display_and_json_round_trip() {
        let cases = [
            ("none", WireDebugOverlayMode::None),
            ("z_index", WireDebugOverlayMode::ZIndex),
            ("render_layer", WireDebugOverlayMode::RenderLayer),
            ("material_id", WireDebugOverlayMode::MaterialId),
            ("wireframe", WireDebugOverlayMode::Wireframe),
        ];
        for (wire, expected) in cases {
            assert_eq!(wire.parse::<WireDebugOverlayMode>().unwrap(), expected);
            assert_eq!(expected.as_str(), wire);
            assert_eq!(expected.to_string(), wire);
            let json = serde_json::to_string(&expected).unwrap();
            assert_eq!(json, format!("\"{wire}\""));
            let parsed: WireDebugOverlayMode = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, expected);
        }
        assert!("invalid".parse::<WireDebugOverlayMode>().is_err());
        assert!(serde_json::from_str::<WireDebugOverlayMode>("\"invalid\"").is_err());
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

    #[test]
    fn frame_capture_conversion_respects_gpu_profiler_feature() {
        let mut tracker = lumina::FrameCaptureTracker::new(12);
        tracker.record_phase("shape_pass", 3, 42, (1280, 800));
        tracker.add_quads(42);

        #[cfg(feature = "gpu-profiler")]
        {
            let mut pass = lumina::GpuPassTiming::default();
            pass.label = "shape_pass".into();
            pass.gpu_us = 320.5;
            let mut timing = lumina::GpuFrameTiming::default();
            timing.passes = vec![pass];
            timing.gpu_total_us = 320.5;
            tracker.set_gpu_timing(timing);
        }

        let wire = WireFrameCapture::from(tracker.finish());
        assert_eq!(wire.frame_number, 12);
        assert_eq!(wire.quad_count, 42);
        assert_eq!(wire.phases.len(), 1);
        assert_eq!(wire.phases[0].name, "shape_pass");

        #[cfg(feature = "gpu-profiler")]
        {
            let gpu = wire.gpu_timing.as_ref().expect("gpu_timing populated");
            assert!((gpu.gpu_total_us - 320.5).abs() < f64::EPSILON);
            assert_eq!(gpu.passes.len(), 1);
            assert_eq!(gpu.passes[0].label, "shape_pass");
            assert!((gpu.passes[0].gpu_us - 320.5).abs() < f64::EPSILON);
        }
        #[cfg(not(feature = "gpu-profiler"))]
        {
            assert!(wire.gpu_timing.is_none());
            assert!(wire.phases[0].gpu_us.is_none());
        }
    }

    #[test]
    fn multi_window_commands_and_responses_round_trip_json() {
        let list_cmd = ProtocolMessage::Command(InspectorCommand::ListWindows);
        let list_json = serde_json::to_string(&list_cmd).unwrap();
        assert_eq!(list_json, r#"{"type":"Command","method":"ListWindows"}"#);
        assert!(matches!(
            serde_json::from_str::<ProtocolMessage>(&list_json).unwrap(),
            ProtocolMessage::Command(InspectorCommand::ListWindows)
        ));

        let select_cmd = ProtocolMessage::Command(InspectorCommand::SelectWindow {
            window_id: "window-2".into(),
        });
        let select_json = serde_json::to_string(&select_cmd).unwrap();
        assert_eq!(
            select_json,
            r#"{"type":"Command","method":"SelectWindow","window_id":"window-2"}"#
        );
        match serde_json::from_str::<ProtocolMessage>(&select_json).unwrap() {
            ProtocolMessage::Command(InspectorCommand::SelectWindow { window_id }) => {
                assert_eq!(window_id, "window-2");
            }
            other => panic!("expected SelectWindow, got {other:?}"),
        }

        let primary = WindowSummary::new("primary", "Main", 1600, 1200, 2.0, true, true);
        let secondary = WindowSummary::new("window-2", "Inspector", 800, 1000, 2.0, false, false);
        let window_list = ProtocolMessage::WindowList {
            windows: vec![primary.clone(), secondary.clone()],
            selected_window_id: Some("primary".into()),
        };
        let list_resp_json = serde_json::to_string(&window_list).unwrap();
        assert!(list_resp_json.contains(r#""type":"WindowList""#));
        assert!(list_resp_json.contains(r#""selected_window_id":"primary""#));
        match serde_json::from_str::<ProtocolMessage>(&list_resp_json).unwrap() {
            ProtocolMessage::WindowList {
                windows,
                selected_window_id,
            } => {
                assert_eq!(windows, vec![primary, secondary]);
                assert_eq!(selected_window_id.as_deref(), Some("primary"));
            }
            other => panic!("expected WindowList, got {other:?}"),
        }

        // Absent selected_window_id is omitted on the wire and deserializes as None.
        let empty_list = ProtocolMessage::WindowList {
            windows: Vec::new(),
            selected_window_id: None,
        };
        let empty_json = serde_json::to_string(&empty_list).unwrap();
        assert_eq!(empty_json, r#"{"type":"WindowList","windows":[]}"#);
        match serde_json::from_str::<ProtocolMessage>(&empty_json).unwrap() {
            ProtocolMessage::WindowList {
                windows,
                selected_window_id,
            } => {
                assert!(windows.is_empty());
                assert_eq!(selected_window_id, None);
            }
            other => panic!("expected WindowList, got {other:?}"),
        }

        let selected = ProtocolMessage::WindowSelected {
            window_id: "window-2".into(),
        };
        let selected_json = serde_json::to_string(&selected).unwrap();
        assert_eq!(
            selected_json,
            r#"{"type":"WindowSelected","window_id":"window-2"}"#
        );
        match serde_json::from_str::<ProtocolMessage>(&selected_json).unwrap() {
            ProtocolMessage::WindowSelected { window_id } => assert_eq!(window_id, "window-2"),
            other => panic!("expected WindowSelected, got {other:?}"),
        }

        let failed = ProtocolMessage::WindowSelectFailed {
            window_id: "missing".into(),
            reason: "window not found".into(),
        };
        let failed_json = serde_json::to_string(&failed).unwrap();
        assert_eq!(
            failed_json,
            r#"{"type":"WindowSelectFailed","window_id":"missing","reason":"window not found"}"#
        );
        match serde_json::from_str::<ProtocolMessage>(&failed_json).unwrap() {
            ProtocolMessage::WindowSelectFailed { window_id, reason } => {
                assert_eq!(window_id, "missing");
                assert_eq!(reason, "window not found");
            }
            other => panic!("expected WindowSelectFailed, got {other:?}"),
        }
    }
}
