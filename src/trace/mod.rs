//! Binary flight-recorder tracing, `.lumina-trace` codec, frame indexer, and
//! Perfetto / Chrome Trace JSON export.
//!
//! Available under the lightweight `trace-capture` feature with zero
//! WebSocket, `winit`, or `tokio` dependencies — suitable for both plain
//! `lumina-engine` apps and `lumina-ui` apps on native and `wasm32` targets.
//!
//! # Plain `lumina` Quick Start
//!
//! ```ignore
//! use lumina_devtools::trace::{TraceRingConfig, install_flight_recorder};
//!
//! // Install once at startup (default 16 MiB ring buffer, armed immediately):
//! let recorder = install_flight_recorder(TraceRingConfig::default())
//!     .expect("failed to install trace flight recorder");
//!
//! // Later, on a hotkey or anomaly trigger:
//! let _ = recorder.dump_to_file("capture.lumina-trace");
//! ```

pub mod codec;
pub mod export;
pub mod index;
pub mod ring;

pub use codec::{TRACE_FORMAT_VERSION, TRACE_MAGIC, decode_trace, encode_trace, fuzz_decode_trace};
pub use export::{export_chrome_trace_json, write_chrome_trace_json};
pub use index::{
    AnomalyKind, BaselineStats, CustomCounterSample, DominantPhase, FrameAnomaly, FrameSummary,
    GpuPassSummary, IndexedEvent, IndexedSpan, LayoutDiffStats, QuadUploadRecord, SpanDiffEntry,
    SpanHotspot, StateSwimlaneEvent, SwimlaneTrack, TextUploadRecord, TraceAnalyzerConfig,
    TraceBudget, TraceDiff, TraceSession,
};
pub use ring::{
    FrameSpikeInfo, FrameSpikeTrigger, TraceRecorderHandle, TraceRingConfig, TraceRingLayer,
    install_flight_recorder,
};

/// Canonical root frame span name emitted by `lumina::trace_frame_span`,
/// `lumina::app_loop::AppLoop`, and `lumina-ui`'s app runner.
pub const FRAME_SPAN_NAME: &str = "lumina.frame";

/// Fallback frame boundary span name when an app drives `Renderer::frame()`
/// directly without entering `lumina.frame`.
pub const FALLBACK_FRAME_SPAN_NAME: &str = "Frame::present";

/// Errors returned when encoding, decoding, or writing a `.lumina-trace`
/// capture.
#[derive(Debug)]
#[non_exhaustive]
pub enum TraceError {
    /// File header did not begin with [`TRACE_MAGIC`] (`b"LMTR"`).
    InvalidMagic,
    /// Capture file version is newer than [`TRACE_FORMAT_VERSION`].
    UnsupportedVersion(u16),
    /// Byte stream ended before the declared record or section completed.
    UnexpectedEof,
    /// Unknown discriminant tag in the binary stream.
    InvalidTag(u8),
    /// A UTF-8 string entry was malformed.
    InvalidUtf8,
    /// A string table index pointed outside the decoded string table.
    InvalidStringIndex(u32),
    /// A callsite index pointed outside the decoded callsite table.
    InvalidCallsiteIndex(u32),
    /// A length prefix exceeded the safety cap for a single trace section.
    LimitExceeded(&'static str),
    /// Underlying filesystem or writer I/O error.
    Io(std::io::Error),
}

impl std::fmt::Display for TraceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid .lumina-trace magic header"),
            Self::UnsupportedVersion(v) => {
                write!(f, "unsupported .lumina-trace format version {v}")
            }
            Self::UnexpectedEof => write!(f, "unexpected end of .lumina-trace stream"),
            Self::InvalidTag(tag) => write!(f, "invalid .lumina-trace tag byte 0x{tag:02x}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in .lumina-trace string table"),
            Self::InvalidStringIndex(idx) => {
                write!(f, "out-of-bounds string table index {idx}")
            }
            Self::InvalidCallsiteIndex(idx) => {
                write!(f, "out-of-bounds callsite table index {idx}")
            }
            Self::LimitExceeded(what) => write!(f, ".lumina-trace safety limit exceeded: {what}"),
            Self::Io(err) => write!(f, "trace I/O error: {err}"),
        }
    }
}

impl std::error::Error for TraceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for TraceError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Whether an interned callsite is a tracing span or a point event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallsiteKind {
    /// A span (`SpanOpen` / `SpanClose`).
    Span,
    /// A point event (`Event`).
    Event,
}

/// Compact severity level matching `tracing::Level`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TraceLevel {
    /// `tracing::Level::ERROR`.
    Error,
    /// `tracing::Level::WARN`.
    Warn,
    /// `tracing::Level::INFO`.
    Info,
    /// `tracing::Level::DEBUG`.
    Debug,
    /// `tracing::Level::TRACE`.
    Trace,
}

impl TraceLevel {
    /// Converts a `tracing::Level` into a compact [`TraceLevel`].
    #[must_use]
    pub const fn from_tracing(level: &tracing::Level) -> Self {
        match *level {
            tracing::Level::ERROR => Self::Error,
            tracing::Level::WARN => Self::Warn,
            tracing::Level::INFO => Self::Info,
            tracing::Level::DEBUG => Self::Debug,
            tracing::Level::TRACE => Self::Trace,
        }
    }

    /// Returns an uppercase static label (`"ERROR"`, `"WARN"`, ...).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }
}

/// Interned callsite metadata stored once per unique tracing callsite.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallsiteInfo {
    /// Unique callsite identifier (`0..callsites.len()`).
    pub id: u32,
    /// Interned span or event name.
    pub name: u32,
    /// Interned target module path (e.g. `"lumina::compositor::diagnostics"`).
    pub target: u32,
    /// Tracing severity level.
    pub level: TraceLevel,
    /// Span vs point event.
    pub kind: CallsiteKind,
    /// Optional interned source file path.
    pub file: Option<u32>,
    /// Optional source line number.
    pub line: Option<u32>,
}

impl CallsiteInfo {
    /// Creates callsite metadata with optional source location unset.
    #[must_use]
    pub const fn new(
        id: u32,
        name: u32,
        target: u32,
        level: TraceLevel,
        kind: CallsiteKind,
    ) -> Self {
        Self {
            id,
            name,
            target,
            level,
            kind,
            file: None,
            line: None,
        }
    }

    /// Returns a modified copy of this callsite metadata by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}

/// Typed field value stored inside a binary trace record.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum FieldValue {
    /// Signed 64-bit integer.
    I64(i64),
    /// Unsigned 64-bit integer.
    U64(u64),
    /// 64-bit floating-point number.
    F64(f64),
    /// Boolean flag.
    Bool(bool),
    /// Index into [`TraceCapture::strings`].
    Str(u32),
    /// Axis-aligned rectangle `[x, y, width, height]`.
    Rect([f32; 4]),
    /// `lumina::ViewId` raw numeric identifier.
    ViewId(u64),
}

/// Key/value field attached to a span or event.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FieldEntry {
    /// Interned field name index into [`TraceCapture::strings`].
    pub name: u32,
    /// Typed value.
    pub value: FieldValue,
}

impl FieldEntry {
    /// Creates a key/value field entry.
    #[must_use]
    pub const fn new(name: u32, value: FieldValue) -> Self {
        Self { name, value }
    }
}

/// One structured record inside a [`FrameChunk`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum TraceRecord {
    /// A tracing span was opened.
    SpanOpen {
        /// Monotonic span ID within this capture.
        wire_id: u64,
        /// Enclosing parent span ID, if any.
        parent_id: Option<u64>,
        /// Callsite index into [`TraceCapture::callsites`].
        callsite_id: u32,
        /// Microseconds since capture session start.
        ts_us: u64,
        /// Structured span fields.
        fields: Vec<FieldEntry>,
    },
    /// A tracing span was closed.
    SpanClose {
        /// Matching [`TraceRecord::SpanOpen::wire_id`].
        wire_id: u64,
        /// Wall-clock duration of the span in microseconds.
        duration_us: u64,
    },
    /// A tracing point event.
    Event {
        /// Active enclosing span ID, if any.
        span_id: Option<u64>,
        /// Callsite index into [`TraceCapture::callsites`].
        callsite_id: u32,
        /// Microseconds since capture session start.
        ts_us: u64,
        /// Optional interned message string (`message` field).
        message: Option<u32>,
        /// Structured event fields.
        fields: Vec<FieldEntry>,
    },
}

/// Compact layout box captured for offline spatial heatmap overlays.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct WireframeNode {
    /// Numeric `lumina::ViewId`.
    pub view_id: u64,
    /// Parent `ViewId`, if not the root.
    pub parent_id: Option<u64>,
    /// Optional interned `.key(...)` string index.
    pub key: Option<u32>,
    /// Interned accessibility role name index.
    pub role: u32,
    /// Bounding box `[x, y, width, height]` in logical pixels.
    pub bounds: [f32; 4],
}

impl WireframeNode {
    /// Creates a wireframe node with `parent_id` and `key` unset.
    #[must_use]
    pub const fn new(view_id: u64, role: u32, bounds: [f32; 4]) -> Self {
        Self {
            view_id,
            parent_id: None,
            key: None,
            role,
            bounds,
        }
    }

    /// Returns a modified copy of this wireframe node by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}

/// Self-contained per-frame chunk of trace records.
///
/// The exact same framing unit is used inside `.lumina-trace` files and by
/// any future live binary tailer.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FrameChunk {
    /// Frame number (from `lumina.frame` / `Frame::present` or synthetic index).
    pub frame_number: u64,
    /// Microseconds since session start when the frame opened.
    pub start_us: u64,
    /// Microseconds since session start when the frame closed.
    pub end_us: u64,
    /// Viewport dimensions `(width, height)` for this frame, when known.
    pub viewport: (u32, u32),
    /// Number of records dropped from the ring immediately before this frame.
    pub dropped_before: u32,
    /// Ordered trace records captured during this frame.
    pub records: Vec<TraceRecord>,
    /// Optional wireframe keyframe captured for this frame's layout.
    pub wireframe: Option<Vec<WireframeNode>>,
}

impl FrameChunk {
    /// Creates a frame chunk with `dropped_before = 0` and no wireframe snapshot.
    #[must_use]
    pub const fn new(
        frame_number: u64,
        start_us: u64,
        end_us: u64,
        viewport: (u32, u32),
        records: Vec<TraceRecord>,
    ) -> Self {
        Self {
            frame_number,
            start_us,
            end_us,
            viewport,
            dropped_before: 0,
            records,
            wireframe: None,
        }
    }

    /// Returns a modified copy of this frame chunk by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}

/// Top-level metadata describing a captured session.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TraceCaptureMetadata {
    /// Application or binary label.
    pub app_name: String,
    /// Platform tag (e.g. `"macos"`, `"linux"`, `"windows"`, `"wasm32"`).
    pub platform: String,
    /// Target refresh rate used for budget comparisons (e.g. `60.0`, `120.0`).
    pub target_fps: f32,
    /// Last observed viewport dimensions `(width, height)`.
    pub viewport: (u32, u32),
    /// Total records evicted from the ring buffer prior to snapshot.
    pub dropped_records: u64,
    /// Total frames evicted from the ring buffer prior to snapshot.
    pub dropped_frames: u64,
}

impl Default for TraceCaptureMetadata {
    fn default() -> Self {
        Self {
            app_name: String::from("lumina-app"),
            platform: String::from(default_platform_tag()),
            target_fps: 60.0,
            viewport: (0, 0),
            dropped_records: 0,
            dropped_frames: 0,
        }
    }
}

impl TraceCaptureMetadata {
    /// Builds capture metadata by mutating [`Self::default`] in `f`.
    #[must_use]
    pub fn build(f: impl FnOnce(&mut Self)) -> Self {
        let mut value = Self::default();
        f(&mut value);
        value
    }

    /// Returns a modified copy of this metadata by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}

/// A complete, self-contained `.lumina-trace` capture.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TraceCapture {
    /// Capture session metadata and drop counters.
    pub metadata: TraceCaptureMetadata,
    /// Interned string table referenced by `u32` indices.
    pub strings: Vec<String>,
    /// Interned callsite table referenced by `callsite_id`.
    pub callsites: Vec<CallsiteInfo>,
    /// Ordered per-frame chunks.
    pub frames: Vec<FrameChunk>,
}

impl TraceCapture {
    /// Creates a trace capture from its top-level sections.
    #[must_use]
    pub const fn new(
        metadata: TraceCaptureMetadata,
        strings: Vec<String>,
        callsites: Vec<CallsiteInfo>,
        frames: Vec<FrameChunk>,
    ) -> Self {
        Self {
            metadata,
            strings,
            callsites,
            frames,
        }
    }

    /// Encodes this capture into the binary `.lumina-trace` v1 format.
    #[must_use]
    pub fn encode_bytes(&self) -> Vec<u8> {
        encode_trace(self)
    }

    /// Decodes a binary `.lumina-trace` v1 byte slice.
    ///
    /// # Errors
    /// Returns [`TraceError`] if the header, version, tags, or indices are invalid.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, TraceError> {
        decode_trace(bytes)
    }

    /// Resolves an interned string index, returning `""` if out of bounds.
    #[must_use]
    pub fn str_at(&self, index: u32) -> &str {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.strings.get(i))
            .map(String::as_str)
            .unwrap_or("")
    }

    /// Resolves a callsite index, returning `None` if out of bounds.
    #[must_use]
    pub fn callsite(&self, index: u32) -> Option<&CallsiteInfo> {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.callsites.get(i))
    }

    /// Builds an indexed [`TraceSession`] ready for UI rendering or export.
    #[must_use]
    pub fn into_session(self) -> TraceSession {
        TraceSession::from_capture(self)
    }

    /// Builds an indexed [`TraceSession`] using custom analyzer rules.
    #[must_use]
    pub fn into_session_with_config(self, config: TraceAnalyzerConfig) -> TraceSession {
        TraceSession::from_capture_with_config(self, config)
    }

    /// Encodes and writes this capture to a `.lumina-trace` file.
    ///
    /// # Errors
    /// Returns [`TraceError::Io`] if writing the file fails.
    pub fn write_to_file(&self, path: impl AsRef<std::path::Path>) -> Result<usize, TraceError> {
        let bytes = self.encode_bytes();
        std::fs::write(path, &bytes)?;
        Ok(bytes.len())
    }

    /// Returns a privacy-redacted clone of this capture safe to attach to
    /// public bug reports.
    ///
    /// Preserves callsites (span/event names, targets, source files), field
    /// names, timings, numeric fields, damage rects, wireframe geometry/keys,
    /// and structural Lumina diagnostic labels (`buffer`, `pipeline`, `pass`,
    /// `lumina.swimlane`, `lumina.counter`, `unit`) while scrubbing dynamic
    /// event messages and arbitrary string field values to `"[redacted]"`.
    #[must_use]
    pub fn redact_strings(&self) -> Self {
        const REDACTED: &str = "[redacted]";
        const SAFE_FIELD_NAMES: &[&str] = &[
            "buffer",
            "pipeline",
            "pass",
            "lumina.swimlane",
            "lumina.counter",
            "lumina.anomaly",
            "unit",
        ];
        const SAFE_DIAGNOSTIC_MESSAGES: &[&str] = &[
            "Damage region marked",
            "layout diff with text complete",
            "layout diff complete",
            "quad buffer upload",
            "text buffer upload",
            "GPU pass timing",
            "GPU frame timing",
            "Evicted a glyph atlas shelf",
            "Style cache invalidated",
        ];

        let mut out = self.clone();
        let redacted_idx = out
            .strings
            .iter()
            .position(|s| s == REDACTED)
            .unwrap_or_else(|| {
                let idx = out.strings.len();
                out.strings.push(REDACTED.to_owned());
                idx
            });
        let redacted_u32 = u32::try_from(redacted_idx).unwrap_or(0);

        let is_safe_field = |name_idx: u32| -> bool {
            let name = self.str_at(name_idx);
            SAFE_FIELD_NAMES.contains(&name)
        };
        let is_safe_message = |msg_idx: u32| -> bool {
            let msg = self.str_at(msg_idx);
            SAFE_DIAGNOSTIC_MESSAGES.contains(&msg)
                || msg.starts_with("text cache miss")
                || msg.contains("escalating to DualFilter")
                || msg.contains("falling back to Kawase")
        };

        // Track which string indices are still referenced after redaction so
        // unreferenced dynamic strings are also cleared from `out.strings`.
        let mut kept = vec![false; out.strings.len()];
        if let Some(slot) = kept.get_mut(redacted_idx) {
            *slot = true;
        }
        for cs in &out.callsites {
            for idx in [Some(cs.name), Some(cs.target), cs.file]
                .into_iter()
                .flatten()
            {
                if let Ok(i) = usize::try_from(idx)
                    && let Some(slot) = kept.get_mut(i)
                {
                    *slot = true;
                }
            }
        }
        for frame in &mut out.frames {
            if let Some(wf) = &frame.wireframe {
                for node in wf {
                    for idx in [node.key, Some(node.role)].into_iter().flatten() {
                        if let Ok(i) = usize::try_from(idx)
                            && let Some(slot) = kept.get_mut(i)
                        {
                            *slot = true;
                        }
                    }
                }
            }
            for rec in &mut frame.records {
                match rec {
                    TraceRecord::SpanOpen { fields, .. } => {
                        for entry in fields {
                            if let Ok(i) = usize::try_from(entry.name)
                                && let Some(slot) = kept.get_mut(i)
                            {
                                *slot = true;
                            }
                            if let FieldValue::Str(idx) = entry.value {
                                if is_safe_field(entry.name) {
                                    if let Ok(i) = usize::try_from(idx)
                                        && let Some(slot) = kept.get_mut(i)
                                    {
                                        *slot = true;
                                    }
                                } else {
                                    entry.value = FieldValue::Str(redacted_u32);
                                }
                            }
                        }
                    }
                    TraceRecord::Event {
                        message, fields, ..
                    } => {
                        if let Some(msg_idx) = *message {
                            if is_safe_message(msg_idx) {
                                if let Ok(i) = usize::try_from(msg_idx)
                                    && let Some(slot) = kept.get_mut(i)
                                {
                                    *slot = true;
                                }
                            } else {
                                *message = Some(redacted_u32);
                            }
                        }
                        for entry in fields {
                            if let Ok(i) = usize::try_from(entry.name)
                                && let Some(slot) = kept.get_mut(i)
                            {
                                *slot = true;
                            }
                            if let FieldValue::Str(idx) = entry.value {
                                if is_safe_field(entry.name) {
                                    if let Ok(i) = usize::try_from(idx)
                                        && let Some(slot) = kept.get_mut(i)
                                    {
                                        *slot = true;
                                    }
                                } else {
                                    entry.value = FieldValue::Str(redacted_u32);
                                }
                            }
                        }
                    }
                    TraceRecord::SpanClose { .. } => {}
                }
            }
        }

        for (i, slot) in out.strings.iter_mut().enumerate() {
            if !kept.get(i).copied().unwrap_or(false) {
                slot.clear();
            }
        }
        out
    }
}

const fn default_platform_tag() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        "wasm32"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "macos"))]
    {
        "macos"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "linux"))]
    {
        "linux"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "windows"))]
    {
        "windows"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "android"))]
    {
        "android"
    }
    #[cfg(all(not(target_arch = "wasm32"), target_os = "ios"))]
    {
        "ios"
    }
    #[cfg(not(any(
        target_arch = "wasm32",
        target_os = "macos",
        target_os = "linux",
        target_os = "windows",
        target_os = "android",
        target_os = "ios"
    )))]
    {
        "unknown"
    }
}
