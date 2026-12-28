//! Flight-recorder `tracing_subscriber::Layer` backed by a bounded in-memory
//! ring of per-frame binary chunks.
//!
//! Designed for minimal hot-thread overhead:
//! - Single `AtomicBool` early-out when disarmed or frozen.
//! - Interns callsites by `tracing::callsite::Identifier` and deduplicates
//!   field names / repeated strings into a compact table.
//! - Never runs `serde_json` on the render thread.
//! - Evicts oldest sealed [`FrameChunk`]s in O(1) when the byte budget is
//!   reached and tracks `dropped_frames` / `dropped_records` explicitly.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::callsite::Identifier;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;
use web_time::Instant;

use super::{
    CallsiteInfo, CallsiteKind, FALLBACK_FRAME_SPAN_NAME, FRAME_SPAN_NAME, FieldEntry, FieldValue,
    FrameChunk, TraceCapture, TraceCaptureMetadata, TraceError, TraceLevel, TraceRecord,
    WireframeNode, encode_trace,
};

/// Default ring buffer budget (16 MiB ≈ 10–25 s of 120 Hz `TRACE` firehose).
pub const DEFAULT_RING_BYTES: usize = 16 * 1024 * 1024;

/// Maximum number of interned unique strings retained before reusing a sentinel
/// bucket so unbounded dynamic strings cannot defeat the ring's byte budget.
const MAX_INTERNED_STRINGS: usize = 65_536;

/// Default third-party dependency target prefixes excluded below `WARN`
/// severity so high-volume GPU driver, shader compiler, font, and windowing
/// `TRACE`/`DEBUG` logs do not flood the flight-recorder ring buffer while
/// `lumina*` and downstream user application spans capture at full fidelity.
pub const DEFAULT_EXCLUDED_TARGET_PREFIXES: &[&str] = &[
    "wgpu",
    "naga",
    "winit",
    "cosmic_text",
    "fontdb",
    "taffy",
    "sctk",
    "calloop",
    "smithay",
    "mio",
    "tokio",
    "tungstenite",
    "accesskit",
    "resvg",
    "usvg",
    "swash",
    "harfrust",
    "skrifa",
    "objc",
    "metal",
    "ash",
    "arboard",
    "muda",
    "notify",
];

/// Information passed to a [`TraceRingConfig::on_frame_spike`] trigger when a
/// frame exceeds the configured wall-time threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrameSpikeInfo {
    /// Frame number of the slow frame.
    pub frame_number: u64,
    /// Measured wall duration of the frame in microseconds.
    pub duration_us: u64,
    /// Trigger threshold in microseconds.
    pub threshold_us: u64,
}

type SpikeCallback = Arc<dyn Fn(FrameSpikeInfo, TraceCapture) + Send + Sync + 'static>;

/// Automatic hitch trigger attached to [`TraceRingConfig::spike_trigger`].
///
/// Construct via [`TraceRingConfig::on_frame_spike`].
#[derive(Clone)]
pub struct FrameSpikeTrigger {
    threshold_us: u64,
    cooldown: std::time::Duration,
    callback: SpikeCallback,
}

impl std::fmt::Debug for FrameSpikeTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameSpikeTrigger")
            .field("threshold_us", &self.threshold_us)
            .field("cooldown", &self.cooldown)
            .finish_non_exhaustive()
    }
}

/// Configuration for [`TraceRingLayer`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TraceRingConfig {
    /// Maximum approximate memory held by sealed frames in the ring buffer.
    pub max_bytes: usize,
    /// Minimum tracing severity captured into the ring (default: `TRACE`).
    pub min_level: tracing::Level,
    /// Optional target prefix filter (e.g. `Some("lumina")`); `None` captures
    /// all non-excluded targets (including downstream app spans).
    pub target_prefix: Option<String>,
    /// Target prefixes suppressed below `WARN` severity (default:
    /// [`DEFAULT_EXCLUDED_TARGET_PREFIXES`]). Warnings and errors from all
    /// targets are always captured regardless of this list.
    pub excluded_target_prefixes: Vec<String>,
    /// Whether the recorder starts armed immediately (default: `true`).
    pub start_armed: bool,
    /// Application label recorded in capture metadata.
    pub app_name: String,
    /// Target refresh rate recorded in capture metadata.
    pub target_fps: f32,
    /// Optional automatic hitch trigger configured via
    /// [`Self::on_frame_spike`].
    pub spike_trigger: Option<FrameSpikeTrigger>,
}

impl Default for TraceRingConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_RING_BYTES,
            min_level: tracing::Level::TRACE,
            target_prefix: None,
            excluded_target_prefixes: DEFAULT_EXCLUDED_TARGET_PREFIXES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            start_armed: true,
            app_name: String::from("lumina-app"),
            target_fps: 60.0,
            spike_trigger: None,
        }
    }
}

impl TraceRingConfig {
    /// Builds a ring configuration by mutating [`Self::default`] in `f`.
    #[must_use]
    pub fn build(f: impl FnOnce(&mut Self)) -> Self {
        let mut value = Self::default();
        f(&mut value);
        value
    }

    /// Returns a modified copy of this ring configuration by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }

    /// Creates a config with the given ring buffer size in mebibytes (clamped
    /// to at least 1 MiB).
    #[must_use]
    pub fn with_ring_mb(mut self, mb: usize) -> Self {
        self.max_bytes = mb.max(1).saturating_mul(1024 * 1024);
        self
    }

    /// Sets the application label stored in the capture header.
    #[must_use]
    pub fn with_app_name(mut self, name: impl Into<String>) -> Self {
        self.app_name = name.into();
        self
    }

    /// Sets the target FPS used by viewers for frame-budget lines.
    #[must_use]
    pub fn with_target_fps(mut self, fps: f32) -> Self {
        self.target_fps = fps.max(1.0);
        self
    }

    /// Restricts capture to targets beginning with `prefix`.
    #[must_use]
    pub fn with_target_prefix(mut self, prefix: impl Into<String>) -> Self {
        let p = prefix.into();
        self.target_prefix = if p.is_empty() { None } else { Some(p) };
        self
    }

    /// Sets whether the recorder starts armed immediately.
    #[must_use]
    pub fn with_start_armed(mut self, armed: bool) -> Self {
        self.start_armed = armed;
        self
    }

    /// Sets the minimum `tracing::Level` captured into the ring buffer.
    #[must_use]
    pub fn with_min_level(mut self, level: tracing::Level) -> Self {
        self.min_level = level;
        self
    }

    /// Clears the default third-party target exclusions so even noisy
    /// dependency `TRACE`/`DEBUG` logs (`wgpu`, `naga`, `winit`, etc.) are
    /// recorded.
    #[must_use]
    pub fn include_all_dependencies(mut self) -> Self {
        self.excluded_target_prefixes.clear();
        self
    }

    /// Appends an additional target prefix to suppress below `WARN` severity.
    #[must_use]
    pub fn exclude_target_prefix(mut self, prefix: impl Into<String>) -> Self {
        let p = prefix.into();
        if !p.is_empty() {
            self.excluded_target_prefixes.push(p);
        }
        self
    }

    /// Registers an automatic hitch trigger that snapshots the ring buffer
    /// whenever a frame exceeds `threshold_ms`, rate-limited by `cooldown`.
    ///
    /// The callback is invoked after releasing the ring mutex, so it is safe to
    /// write the [`TraceCapture`] to disk or post a notification to the UI.
    #[must_use]
    pub fn on_frame_spike<F>(
        mut self,
        threshold_ms: f32,
        cooldown: std::time::Duration,
        callback: F,
    ) -> Self
    where
        F: Fn(FrameSpikeInfo, TraceCapture) + Send + Sync + 'static,
    {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let threshold_us = (f64::from(threshold_ms.max(0.1)) * 1000.0) as u64;
        self.spike_trigger = Some(FrameSpikeTrigger {
            threshold_us,
            cooldown,
            callback: Arc::new(callback),
        });
        self
    }
}

/// Per-span extension stored inside the `tracing_subscriber` registry.
struct RingSpanExt {
    wire_id: u64,
    opened_at: Instant,
    is_frame_root: bool,
}

/// Sealed frame entry with its approximate memory footprint for O(1) eviction.
struct SealedFrame {
    chunk: FrameChunk,
    approx_bytes: usize,
}

struct RingState {
    config: TraceRingConfig,
    strings: Vec<String>,
    string_index: HashMap<String, u32>,
    callsites: Vec<CallsiteInfo>,
    callsite_index: HashMap<Identifier, u32>,
    sealed_frames: VecDeque<SealedFrame>,
    sealed_bytes: usize,
    active_frame: Option<FrameChunk>,
    active_frame_span_id: Option<u64>,
    pending_records: Vec<TraceRecord>,
    pending_wireframe: Option<Vec<WireframeNode>>,
    next_synthetic_frame: u64,
    last_viewport: (u32, u32),
    dropped_frames: u64,
    dropped_records: u64,
    dropped_since_last_frame: u32,
    marker_callsite_id: Option<u32>,
    last_spike_fired: Option<Instant>,
}

impl RingState {
    fn new(config: TraceRingConfig) -> Self {
        Self {
            config,
            strings: Vec::with_capacity(256),
            string_index: HashMap::with_capacity(256),
            callsites: Vec::with_capacity(128),
            callsite_index: HashMap::with_capacity(128),
            sealed_frames: VecDeque::with_capacity(256),
            sealed_bytes: 0,
            active_frame: None,
            active_frame_span_id: None,
            pending_records: Vec::with_capacity(64),
            pending_wireframe: None,
            next_synthetic_frame: 0,
            last_viewport: (0, 0),
            dropped_frames: 0,
            dropped_records: 0,
            dropped_since_last_frame: 0,
            marker_callsite_id: None,
            last_spike_fired: None,
        }
    }

    fn intern_str(&mut self, value: &str) -> u32 {
        if let Some(&idx) = self.string_index.get(value) {
            return idx;
        }
        if self.strings.len() >= MAX_INTERNED_STRINGS {
            // Re-use or insert a single overflow marker once.
            if let Some(&idx) = self.string_index.get("<string-table-full>") {
                return idx;
            }
            let idx = u32::try_from(self.strings.len()).unwrap_or(u32::MAX);
            let marker = String::from("<string-table-full>");
            self.strings.push(marker.clone());
            self.string_index.insert(marker, idx);
            return idx;
        }
        let idx = u32::try_from(self.strings.len()).unwrap_or(u32::MAX);
        let owned = value.to_owned();
        self.strings.push(owned.clone());
        self.string_index.insert(owned, idx);
        idx
    }

    fn intern_callsite(&mut self, meta: &'static Metadata<'static>) -> u32 {
        let ident = meta.callsite();
        if let Some(&id) = self.callsite_index.get(&ident) {
            return id;
        }
        let name = self.intern_str(meta.name());
        let target = self.intern_str(meta.target());
        let file = meta.file().map(|f| self.intern_str(f));
        let kind = if meta.is_span() {
            CallsiteKind::Span
        } else {
            CallsiteKind::Event
        };
        let id = u32::try_from(self.callsites.len()).unwrap_or(u32::MAX);
        self.callsites.push(CallsiteInfo {
            id,
            name,
            target,
            level: TraceLevel::from_tracing(meta.level()),
            kind,
            file,
            line: meta.line(),
        });
        self.callsite_index.insert(ident, id);
        id
    }

    fn push_record(&mut self, record: TraceRecord) {
        if let Some(frame) = self.active_frame.as_mut() {
            frame.records.push(record);
        } else {
            // Cap interstitial records when no frame span is open so memory stays bounded.
            const MAX_PENDING: usize = 8192;
            if self.pending_records.len() >= MAX_PENDING {
                self.pending_records.clear();
                self.dropped_records = self
                    .dropped_records
                    .saturating_add(u64::try_from(MAX_PENDING).unwrap_or(u64::MAX));
                self.dropped_since_last_frame = self
                    .dropped_since_last_frame
                    .saturating_add(u32::try_from(MAX_PENDING).unwrap_or(u32::MAX));
            }
            self.pending_records.push(record);
        }
    }

    fn open_frame(
        &mut self,
        wire_id: u64,
        frame_number: Option<u64>,
        viewport: Option<(u32, u32)>,
        ts_us: u64,
    ) {
        // Seal any previous unclosed active frame first.
        if let Some(mut prev) = self.active_frame.take() {
            prev.end_us = ts_us.max(prev.start_us);
            self.seal_frame(prev);
        }

        let num = frame_number.unwrap_or_else(|| {
            let n = self.next_synthetic_frame;
            self.next_synthetic_frame = self.next_synthetic_frame.saturating_add(1);
            n
        });
        if num >= self.next_synthetic_frame {
            self.next_synthetic_frame = num.saturating_add(1);
        }

        let vp = viewport.unwrap_or(self.last_viewport);
        if vp != (0, 0) {
            self.last_viewport = vp;
        }

        let mut records = std::mem::take(&mut self.pending_records);
        records.reserve(128);

        self.active_frame = Some(FrameChunk {
            frame_number: num,
            start_us: ts_us,
            end_us: ts_us,
            viewport: vp,
            dropped_before: std::mem::take(&mut self.dropped_since_last_frame),
            records,
            wireframe: self.pending_wireframe.take(),
        });
        self.active_frame_span_id = Some(wire_id);
    }

    fn close_frame(&mut self, wire_id: u64, end_us: u64) -> Option<(u64, u64)> {
        if self.active_frame_span_id == Some(wire_id)
            && let Some(mut chunk) = self.active_frame.take()
        {
            self.active_frame_span_id = None;
            chunk.end_us = end_us.max(chunk.start_us);
            let frame_number = chunk.frame_number;
            let frame_dur = chunk.end_us.saturating_sub(chunk.start_us);
            if chunk.wireframe.is_none() {
                chunk.wireframe = self.pending_wireframe.take();
            }
            self.seal_frame(chunk);
            return Some((frame_number, frame_dur));
        }
        None
    }

    fn ensure_marker_callsite(&mut self) -> u32 {
        if let Some(id) = self.marker_callsite_id {
            return id;
        }
        let name = self.intern_str("marker");
        let target = self.intern_str("lumina::trace::marker");
        let id = u32::try_from(self.callsites.len()).unwrap_or(u32::MAX);
        self.callsites.push(CallsiteInfo {
            id,
            name,
            target,
            level: TraceLevel::Info,
            kind: CallsiteKind::Event,
            file: None,
            line: None,
        });
        self.marker_callsite_id = Some(id);
        id
    }

    fn seal_frame(&mut self, chunk: FrameChunk) {
        let approx_bytes = estimate_frame_bytes(&chunk);
        let limit = self.config.max_bytes.max(4096);
        while self.sealed_bytes.saturating_add(approx_bytes) > limit {
            let Some(evicted) = self.sealed_frames.pop_front() else {
                break;
            };
            self.sealed_bytes = self.sealed_bytes.saturating_sub(evicted.approx_bytes);
            self.dropped_frames = self.dropped_frames.saturating_add(1);
            let rec_count = u64::try_from(evicted.chunk.records.len()).unwrap_or(u64::MAX);
            self.dropped_records = self.dropped_records.saturating_add(rec_count);
            self.dropped_since_last_frame = self
                .dropped_since_last_frame
                .saturating_add(u32::try_from(evicted.chunk.records.len()).unwrap_or(u32::MAX));
        }
        self.sealed_bytes = self.sealed_bytes.saturating_add(approx_bytes);
        self.sealed_frames.push_back(SealedFrame {
            chunk,
            approx_bytes,
        });
    }

    fn clear(&mut self) {
        self.sealed_frames.clear();
        self.sealed_bytes = 0;
        self.active_frame = None;
        self.active_frame_span_id = None;
        self.pending_records.clear();
        self.pending_wireframe = None;
        self.dropped_frames = 0;
        self.dropped_records = 0;
        self.dropped_since_last_frame = 0;
    }

    fn snapshot(&self) -> TraceCapture {
        let mut frames = Vec::with_capacity(self.sealed_frames.len().saturating_add(1));
        for sealed in &self.sealed_frames {
            frames.push(sealed.chunk.clone());
        }
        if let Some(ref active) = self.active_frame {
            frames.push(active.clone());
        } else if !self.pending_records.is_empty() {
            let start_us = self
                .pending_records
                .first()
                .and_then(record_timestamp_us)
                .unwrap_or(0);
            let end_us = self
                .pending_records
                .last()
                .and_then(record_timestamp_us)
                .unwrap_or(start_us);
            frames.push(FrameChunk {
                frame_number: self.next_synthetic_frame,
                start_us,
                end_us,
                viewport: self.last_viewport,
                dropped_before: self.dropped_since_last_frame,
                records: self.pending_records.clone(),
                wireframe: self.pending_wireframe.clone(),
            });
        }

        TraceCapture {
            metadata: TraceCaptureMetadata {
                app_name: self.config.app_name.clone(),
                platform: TraceCaptureMetadata::default().platform,
                target_fps: self.config.target_fps,
                viewport: self.last_viewport,
                dropped_records: self.dropped_records,
                dropped_frames: self.dropped_frames,
            },
            strings: self.strings.clone(),
            callsites: self.callsites.clone(),
            frames,
        }
    }
}

fn record_timestamp_us(rec: &TraceRecord) -> Option<u64> {
    match rec {
        TraceRecord::SpanOpen { ts_us, .. } | TraceRecord::Event { ts_us, .. } => Some(*ts_us),
        TraceRecord::SpanClose { .. } => None,
    }
}

fn estimate_frame_bytes(chunk: &FrameChunk) -> usize {
    let mut total = std::mem::size_of::<FrameChunk>();
    for rec in &chunk.records {
        total = total.saturating_add(std::mem::size_of::<TraceRecord>());
        match rec {
            TraceRecord::SpanOpen { fields, .. } | TraceRecord::Event { fields, .. } => {
                total = total.saturating_add(
                    fields
                        .len()
                        .saturating_mul(std::mem::size_of::<FieldEntry>()),
                );
            }
            TraceRecord::SpanClose { .. } => {}
        }
    }
    if let Some(ref wf) = chunk.wireframe {
        total = total.saturating_add(
            wf.len()
                .saturating_mul(std::mem::size_of::<WireframeNode>()),
        );
    }
    total
}

struct FinishedFields {
    fields: Vec<FieldEntry>,
    message: Option<u32>,
    frame_number: Option<u64>,
    viewport: Option<(u32, u32)>,
}

/// Visitor that extracts typed numeric/bool/string fields directly into the
/// interned ring state without JSON formatting.
struct RingFieldVisitor<'a> {
    state: &'a mut RingState,
    fields: Vec<FieldEntry>,
    message: Option<u32>,
    frame_number: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
    rect_x: Option<f32>,
    rect_y: Option<f32>,
    rect_w: Option<f32>,
    rect_h: Option<f32>,
}

impl<'a> RingFieldVisitor<'a> {
    fn new(state: &'a mut RingState) -> Self {
        Self {
            state,
            fields: Vec::with_capacity(6),
            message: None,
            frame_number: None,
            width: None,
            height: None,
            rect_x: None,
            rect_y: None,
            rect_w: None,
            rect_h: None,
        }
    }

    fn finish_fields(mut self) -> FinishedFields {
        if let (Some(x), Some(y), Some(w), Some(h)) =
            (self.rect_x, self.rect_y, self.rect_w, self.rect_h)
        {
            let name = self.state.intern_str("rect");
            self.fields.push(FieldEntry {
                name,
                value: FieldValue::Rect([x, y, w, h]),
            });
        }
        let viewport = match (self.width, self.height) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        };
        FinishedFields {
            fields: self.fields,
            message: self.message,
            frame_number: self.frame_number,
            viewport,
        }
    }

    fn record_num_u64(&mut self, name: &str, value: u64) {
        match name {
            "frame" => self.frame_number = Some(value),
            "width" => self.width = u32::try_from(value).ok(),
            "height" => self.height = u32::try_from(value).ok(),
            "x" => self.rect_x = Some(value as f32),
            "y" => self.rect_y = Some(value as f32),
            "w" => self.rect_w = Some(value as f32),
            "h" => self.rect_h = Some(value as f32),
            _ => {}
        }
        let key = self.state.intern_str(name);
        let fv = if name == "view_id" {
            FieldValue::ViewId(value)
        } else {
            FieldValue::U64(value)
        };
        self.fields.push(FieldEntry {
            name: key,
            value: fv,
        });
    }
}

impl Visit for RingFieldVisitor<'_> {
    fn record_i64(&mut self, field: &Field, value: i64) {
        let name = field.name();
        if let Ok(u) = u64::try_from(value) {
            match name {
                "frame" => self.frame_number = Some(u),
                "width" => self.width = u32::try_from(u).ok(),
                "height" => self.height = u32::try_from(u).ok(),
                _ => {}
            }
        }
        let key = self.state.intern_str(name);
        self.fields.push(FieldEntry {
            name: key,
            value: FieldValue::I64(value),
        });
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_num_u64(field.name(), value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        let name = field.name();
        #[allow(clippy::cast_possible_truncation)]
        match name {
            "x" => self.rect_x = Some(value as f32),
            "y" => self.rect_y = Some(value as f32),
            "w" => self.rect_w = Some(value as f32),
            "h" => self.rect_h = Some(value as f32),
            "width" if value >= 0.0 => {
                #[allow(clippy::cast_sign_loss)]
                {
                    self.width = Some(value as u32);
                }
            }
            "height" if value >= 0.0 => {
                #[allow(clippy::cast_sign_loss)]
                {
                    self.height = Some(value as u32);
                }
            }
            _ => {}
        }
        let key = self.state.intern_str(name);
        self.fields.push(FieldEntry {
            name: key,
            value: FieldValue::F64(value),
        });
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        let key = self.state.intern_str(field.name());
        self.fields.push(FieldEntry {
            name: key,
            value: FieldValue::Bool(value),
        });
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let interned = self.state.intern_str(value);
        if field.name() == "message" {
            self.message = Some(interned);
        } else {
            let key = self.state.intern_str(field.name());
            self.fields.push(FieldEntry {
                name: key,
                value: FieldValue::Str(interned),
            });
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let formatted = format!("{value:?}");
        let interned = self.state.intern_str(&formatted);
        if field.name() == "message" {
            self.message = Some(interned);
        } else {
            let key = self.state.intern_str(field.name());
            self.fields.push(FieldEntry {
                name: key,
                value: FieldValue::Str(interned),
            });
        }
    }
}

/// Shared control handle for a [`TraceRingLayer`].
///
/// Cheap to clone; pass to app hotkeys, `DevToolsServer`, or `TraceScopePanel`
/// to arm/freeze/clear/dump the ring buffer at any time.
#[derive(Clone)]
pub struct TraceRecorderHandle {
    armed: Arc<AtomicBool>,
    state: Arc<Mutex<RingState>>,
    session_start: Instant,
}

impl std::fmt::Debug for TraceRecorderHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraceRecorderHandle")
            .field("armed", &self.is_armed())
            .finish()
    }
}

impl TraceRecorderHandle {
    /// Returns whether the flight recorder is currently capturing events.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Relaxed)
    }

    /// Arms (`true`) or freezes (`false`) recording.
    ///
    /// Call `set_armed(false)` before mounting an in-app trace viewer so the
    /// viewer's own rendering never pollutes the captured frames.
    pub fn set_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::Relaxed);
    }

    /// Clears all buffered frames and resets drop counters.
    pub fn clear(&self) {
        lock_unpoisoned(&self.state).clear();
    }

    /// Updates the target FPS stored in capture metadata.
    pub fn set_target_fps(&self, fps: f32) {
        lock_unpoisoned(&self.state).config.target_fps = fps.max(1.0);
    }

    /// Updates the application name stored in capture metadata.
    pub fn set_app_name(&self, name: impl Into<String>) {
        lock_unpoisoned(&self.state).config.app_name = name.into();
    }

    /// Snapshots the current ring buffer into a [`TraceCapture`].
    ///
    /// Does not modify the armed flag; call [`set_armed`](Self::set_armed)`(false)`
    /// beforehand if you want to freeze capture while inspecting.
    #[must_use]
    pub fn freeze_capture(&self) -> TraceCapture {
        lock_unpoisoned(&self.state).snapshot()
    }

    /// Snapshots and encodes the current ring buffer as `.lumina-trace` bytes.
    #[must_use]
    pub fn dump_to_bytes(&self) -> Vec<u8> {
        let capture = self.freeze_capture();
        encode_trace(&capture)
    }

    /// Snapshots and writes the current ring buffer to a `.lumina-trace` file.
    ///
    /// Returns the number of bytes written.
    ///
    /// # Errors
    /// Returns [`TraceError::Io`] if writing the file fails.
    pub fn dump_to_file(&self, path: impl AsRef<std::path::Path>) -> Result<usize, TraceError> {
        let bytes = self.dump_to_bytes();
        std::fs::write(path, &bytes)?;
        Ok(bytes.len())
    }

    /// Snapshots, redacts dynamic string payloads via
    /// [`TraceCapture::redact_strings`], and encodes as `.lumina-trace` bytes.
    #[must_use]
    pub fn dump_redacted_to_bytes(&self) -> Vec<u8> {
        let capture = self.freeze_capture().redact_strings();
        encode_trace(&capture)
    }

    /// Snapshots, redacts dynamic string payloads, and writes to a `.lumina-trace` file.
    ///
    /// # Errors
    /// Returns [`TraceError::Io`] if writing the file fails.
    pub fn dump_redacted_to_file(
        &self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<usize, TraceError> {
        let bytes = self.dump_redacted_to_bytes();
        std::fs::write(path, &bytes)?;
        Ok(bytes.len())
    }

    /// Records a named user bookmark directly into the active (or next) frame.
    ///
    /// Markers appear as dedicated pins on the Frame Filmstrip and on the
    /// `Markers` swimlane track in `TraceScopePanel`, regardless of the active
    /// `tracing` filter. No-op when the recorder is disarmed.
    pub fn mark(&self, label: impl AsRef<str>) {
        if !self.is_armed() {
            return;
        }
        let ts_us = self.elapsed_us();
        let mut guard = lock_unpoisoned(&self.state);
        let callsite_id = guard.ensure_marker_callsite();
        let message = Some(guard.intern_str(label.as_ref()));
        let key = guard.intern_str("lumina.marker");
        let span_id = guard.active_frame_span_id;
        guard.push_record(TraceRecord::Event {
            span_id,
            callsite_id,
            ts_us,
            message,
            fields: vec![FieldEntry {
                name: key,
                value: FieldValue::Bool(true),
            }],
        });
    }

    /// Chains a panic hook that flushes the flight-recorder ring buffer to
    /// `<dir>/lumina-panic-<unix_secs>.lumina-trace` before invoking any
    /// previously installed panic hook.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn install_panic_dump(&self, dir: impl Into<std::path::PathBuf>) {
        let recorder = self.clone();
        let dir = dir.into();
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("lumina-panic-{ts}.lumina-trace"));
            recorder.set_armed(false);
            if let Ok(bytes) = recorder.dump_to_file(&path) {
                eprintln!(
                    "Lumina flight-recorder panic trace saved to {} ({bytes} bytes)",
                    path.display()
                );
            }
            prev(info);
        }));
    }

    /// Attaches a compact wireframe snapshot of `tree` to the active (or next)
    /// frame chunk so offline `.lumina-trace` dumps can render spatial heatmaps.
    ///
    /// No-op when the flight recorder is disarmed.
    pub fn record_wireframe(&self, tree: &lumina::ViewTree) {
        if !self.is_armed() {
            return;
        }
        let mut guard = lock_unpoisoned(&self.state);
        let mut nodes = Vec::new();
        collect_wireframe_nodes(tree, tree.root(), None, &mut guard, &mut nodes);
        if let Some(frame) = guard.active_frame.as_mut() {
            frame.wireframe = Some(nodes);
        } else {
            guard.pending_wireframe = Some(nodes);
        }
    }

    /// Returns `(sealed_frames, sealed_bytes, dropped_frames, dropped_records)`.
    #[must_use]
    pub fn stats(&self) -> (usize, usize, u64, u64) {
        let guard = lock_unpoisoned(&self.state);
        (
            guard.sealed_frames.len(),
            guard.sealed_bytes,
            guard.dropped_frames,
            guard.dropped_records,
        )
    }

    /// Elapsed microseconds since the recorder was created.
    #[must_use]
    pub fn elapsed_us(&self) -> u64 {
        u64::try_from(self.session_start.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

fn collect_wireframe_nodes(
    tree: &lumina::ViewTree,
    view: &lumina::View,
    parent_id: Option<u64>,
    state: &mut RingState,
    out: &mut Vec<WireframeNode>,
) {
    // Cap nodes per wireframe keyframe so extreme trees stay within ring budget.
    const MAX_WIREFRAME_NODES: usize = 1024;
    if out.len() >= MAX_WIREFRAME_NODES {
        return;
    }
    let id = view.id();
    let bounds = tree
        .get_bounds(id)
        .map(|r| [r.x, r.y, r.width, r.height])
        .unwrap_or([0.0; 4]);
    let key = view.get_key().map(|k| state.intern_str(k));
    let role_name = format!("{:?}", view.a11y().role);
    let role = state.intern_str(&role_name);
    out.push(WireframeNode {
        view_id: id.0,
        parent_id,
        key,
        role,
        bounds,
    });
    for child in view.child_views() {
        collect_wireframe_nodes(tree, child, Some(id.0), state, out);
    }
}

/// `tracing_subscriber::Layer` that records spans and events into a bounded
/// in-memory flight-recorder ring buffer.
pub struct TraceRingLayer {
    armed: Arc<AtomicBool>,
    state: Arc<Mutex<RingState>>,
    session_start: Instant,
    next_wire_id: AtomicU64,
    min_level: tracing::Level,
    target_prefix: Option<String>,
    excluded_target_prefixes: Vec<String>,
}

impl TraceRingLayer {
    /// Creates a new [`TraceRingLayer`] and its paired [`TraceRecorderHandle`].
    #[must_use]
    pub fn new(config: TraceRingConfig) -> (Self, TraceRecorderHandle) {
        let armed = Arc::new(AtomicBool::new(config.start_armed));
        let min_level = config.min_level;
        let target_prefix = config.target_prefix.clone();
        let excluded_target_prefixes = config.excluded_target_prefixes.clone();
        let state = Arc::new(Mutex::new(RingState::new(config)));
        let session_start = Instant::now();
        let handle = TraceRecorderHandle {
            armed: Arc::clone(&armed),
            state: Arc::clone(&state),
            session_start,
        };
        let layer = Self {
            armed,
            state,
            session_start,
            next_wire_id: AtomicU64::new(1),
            min_level,
            target_prefix,
            excluded_target_prefixes,
        };
        (layer, handle)
    }

    #[inline]
    fn target_allowed(&self, meta: &Metadata<'_>) -> bool {
        if *meta.level() > self.min_level {
            return false;
        }
        let target = meta.target();
        if let Some(ref prefix) = self.target_prefix
            && !target.starts_with(prefix.as_str())
        {
            return false;
        }
        // Always retain WARN and ERROR from any crate; filter noisy third-party
        // dependencies only for INFO / DEBUG / TRACE.
        !(*meta.level() > tracing::Level::WARN
            && self.excluded_target_prefixes.iter().any(|p| {
                target == p.as_str()
                    || target
                        .strip_prefix(p.as_str())
                        .is_some_and(|rest| rest.starts_with("::") || rest.starts_with('_'))
            }))
    }

    #[inline]
    fn should_record(&self, meta: &Metadata<'_>) -> bool {
        self.armed.load(Ordering::Relaxed) && self.target_allowed(meta)
    }

    #[inline]
    fn timestamp_us(&self) -> u64 {
        u64::try_from(self.session_start.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    #[inline]
    fn next_id(&self) -> u64 {
        self.next_wire_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl<S> Layer<S> for TraceRingLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn enabled(&self, metadata: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        self.target_allowed(metadata)
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let meta = attrs.metadata();
        if !self.should_record(meta) {
            return;
        }

        let wire_id = self.next_id();
        let ts_us = self.timestamp_us();
        let opened_at = Instant::now();

        let parent_wire_id = ctx
            .span(id)
            .and_then(|span| span.parent())
            .and_then(|parent| parent.extensions().get::<RingSpanExt>().map(|d| d.wire_id));

        let mut is_frame_root = false;
        {
            let mut guard = lock_unpoisoned(&self.state);
            let callsite_id = guard.intern_callsite(meta);
            let mut visitor = RingFieldVisitor::new(&mut guard);
            attrs.record(&mut visitor);
            let FinishedFields {
                fields,
                frame_number,
                viewport,
                ..
            } = visitor.finish_fields();

            let span_name = meta.name();
            if span_name == FRAME_SPAN_NAME
                || (span_name == FALLBACK_FRAME_SPAN_NAME && guard.active_frame_span_id.is_none())
            {
                is_frame_root = true;
                guard.open_frame(wire_id, frame_number, viewport, ts_us);
            }

            guard.push_record(TraceRecord::SpanOpen {
                wire_id,
                parent_id: parent_wire_id,
                callsite_id,
                ts_us,
                fields,
            });
        }

        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(RingSpanExt {
                wire_id,
                opened_at,
                is_frame_root,
            });
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let Some(ext) = span.extensions().get::<RingSpanExt>().map(|e| {
            (
                e.wire_id,
                u64::try_from(e.opened_at.elapsed().as_micros()).unwrap_or(u64::MAX),
                e.is_frame_root,
            )
        }) else {
            return;
        };
        let (wire_id, duration_us, is_frame_root) = ext;
        if !self.armed.load(Ordering::Relaxed) && !is_frame_root {
            return;
        }
        let end_us = self.timestamp_us();
        let pending_spike: Option<(SpikeCallback, FrameSpikeInfo, TraceCapture)> = {
            let mut guard = lock_unpoisoned(&self.state);
            guard.push_record(TraceRecord::SpanClose {
                wire_id,
                duration_us,
            });
            if is_frame_root {
                let closed = guard.close_frame(wire_id, end_us);
                if let (Some((frame_number, frame_dur)), Some(trigger)) =
                    (closed, guard.config.spike_trigger.clone())
                {
                    let observed_us = frame_dur.max(duration_us);
                    let cooled_down = guard
                        .last_spike_fired
                        .is_none_or(|prev| prev.elapsed() >= trigger.cooldown);
                    if observed_us > trigger.threshold_us && cooled_down {
                        guard.last_spike_fired = Some(Instant::now());
                        let snapshot = guard.snapshot();
                        Some((
                            trigger.callback,
                            FrameSpikeInfo {
                                frame_number,
                                duration_us: observed_us,
                                threshold_us: trigger.threshold_us,
                            },
                            snapshot,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        // Invoke spike callback strictly outside the ring mutex.
        if let Some((cb, info, snapshot)) = pending_spike {
            cb(info, snapshot);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        if !self.should_record(meta) {
            return;
        }

        let ts_us = self.timestamp_us();
        let span_id = ctx
            .event_span(event)
            .and_then(|span| span.extensions().get::<RingSpanExt>().map(|d| d.wire_id));

        let mut guard = lock_unpoisoned(&self.state);
        let callsite_id = guard.intern_callsite(meta);
        let mut visitor = RingFieldVisitor::new(&mut guard);
        event.record(&mut visitor);
        let FinishedFields {
            fields, message, ..
        } = visitor.finish_fields();

        guard.push_record(TraceRecord::Event {
            span_id,
            callsite_id,
            ts_us,
            message,
            fields,
        });
    }
}

/// One-call convenience installer for plain `lumina` apps (no `lumina-ui` or
/// WebSocket server required).
///
/// Installs a global `tracing_subscriber::registry()` with [`TraceRingLayer`].
/// Callers who also want stdout logging can compose [`TraceRingLayer::new`]
/// directly onto their own subscriber registry.
///
/// # Errors
/// Returns an error string if a global `tracing` subscriber is already set.
pub fn install_flight_recorder(config: TraceRingConfig) -> Result<TraceRecorderHandle, String> {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let (layer, handle) = TraceRingLayer::new(config);
    tracing_subscriber::registry()
        .with(layer)
        .try_init()
        .map_err(|err| err.to_string())?;
    Ok(handle)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
