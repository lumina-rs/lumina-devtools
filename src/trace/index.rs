//! Pre-computed frame index and view model powering all 5 visual lenses of
//! `TraceScopePanel`.
//!
//! Converts a raw [`TraceCapture`] into O(1)-indexed per-frame summaries,
//! hierarchical flamegraph trees, aligned GPU pass tracks, rolling quiet-frame
//! baselines, damage/diff/upload telemetry, and discrete state-machine
//! swimlanes.

use std::collections::HashMap;

use super::{FieldEntry, FieldValue, FrameChunk, TraceCapture, TraceLevel, TraceRecord};

/// Dominant execution phase for coloring a bar on the Frame Filmstrip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DominantPhase {
    /// Input handling (`ViewTree::handle_window_event`, `Engine::update`).
    Input,
    /// Layout diffing (`view_tree_diff*`).
    Diff,
    /// Taffy + text layout (`ViewTree::compute_layout*`).
    Layout,
    /// Compositor CPU preparation & draw recording (`Compositor::render_*`, `Bloom`, `Tonemap`).
    Compositor,
    /// Surface acquire / queue submit / present (`Frame::present`).
    Present,
    /// Unclassified / user application spans.
    App,
}

impl DominantPhase {
    /// Human-readable phase label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Input => "Input",
            Self::Diff => "Diff",
            Self::Layout => "Layout",
            Self::Compositor => "Compositor",
            Self::Present => "Present",
            Self::App => "App",
        }
    }
}

/// Classification for anomaly / interaction pins plotted above the Frame
/// Filmstrip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AnomalyKind {
    /// Discrete user interaction or widget state transition.
    Interaction,
    /// Layout diff created new Taffy nodes (potential missing key or full rebuild).
    LayoutChurn,
    /// Glyph atlas shelf eviction, text cache miss burst, or style cache invalidation.
    CacheChurn,
    /// Rendering fallback or escalation (e.g. Kawase → DualFilter).
    Fallback,
    /// Frame exceeded target budget or `Engine::MAX_FRAME_TIME`.
    FrameSpike,
    /// Warning or error event (including `layout_lint`).
    WarningOrError,
    /// Ring buffer dropped records before this frame.
    DroppedRecords,
    /// Named user bookmark (`TraceRecorderHandle::mark` or `lumina.marker = true`).
    Marker,
    /// Custom application anomaly (`lumina.anomaly = "..."`).
    UserAnomaly,
}

/// One pin attached above a frame bar on the Frame Filmstrip.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrameAnomaly {
    /// Pin category (drives icon/color).
    pub kind: AnomalyKind,
    /// Short human-readable label.
    pub label: String,
    /// Optional `ViewId` for click-to-highlight correlation.
    pub view_id: Option<u64>,
    /// Optional span ID for click-to-focus in the flamegraph.
    pub span_id: Option<u64>,
}

/// Layout tree diff counters parsed from `view_tree_diff*` events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LayoutDiffStats {
    /// Newly created Taffy nodes.
    pub created: u32,
    /// Existing nodes whose style changed.
    pub style_updated: u32,
    /// Existing nodes whose child list changed.
    pub children_updated: u32,
    /// Unchanged reused nodes.
    pub fully_reused: u32,
}

impl LayoutDiffStats {
    /// Total nodes visited during the diff.
    #[must_use]
    pub const fn total(self) -> u32 {
        self.created
            .saturating_add(self.style_updated)
            .saturating_add(self.children_updated)
            .saturating_add(self.fully_reused)
    }

    /// Fraction of nodes fully reused (`0.0..=1.0`), or `1.0` when empty.
    #[must_use]
    pub fn reuse_ratio(self) -> f32 {
        let total = self.total();
        if total == 0 {
            1.0
        } else {
            self.fully_reused as f32 / total as f32
        }
    }
}

/// One GPU pass timing sample aligned to the frame that produced it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct GpuPassSummary {
    /// GPU pass label (e.g. `"shape_pass"`, `"blur_h"`, `"composite"`).
    pub label: String,
    /// Measured GPU duration in microseconds.
    pub gpu_us: f64,
}

/// One quad buffer upload record emitted by `compositor::diagnostics`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QuadUploadRecord {
    /// Buffer name (`"background"`, `"foreground"`, `"rtt"`, etc.).
    pub buffer: String,
    /// Quad instance count.
    pub instances: u32,
    /// Render batch count.
    pub batches: u32,
    /// Whether any quad in the upload requested backdrop blur.
    pub has_blur: bool,
    /// Number of distinct material IDs referenced.
    pub material_count: u32,
}

/// One text buffer upload record emitted by `compositor::diagnostics`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TextUploadRecord {
    /// Text pipeline (`"plain"`, `"styled"`, `"vibrant"`, `"sdf"`).
    pub pipeline: String,
    /// Glyph instance count.
    pub glyphs: u32,
}

/// Point event pinned onto its enclosing span in the flamegraph.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct IndexedEvent {
    /// Microseconds relative to the enclosing frame's start.
    pub offset_us: u64,
    /// Enclosing span wire ID, if any.
    pub span_id: Option<u64>,
    /// Target module path.
    pub target: String,
    /// Severity level.
    pub level: TraceLevel,
    /// Event message or callsite name.
    pub message: String,
    /// Formatted `key = value` pairs for inspector chips.
    pub fields: Vec<(String, String)>,
    /// Extracted `ViewId`, if present.
    pub view_id: Option<u64>,
}

/// One span bar ready for hierarchical flamegraph rendering.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct IndexedSpan {
    /// Monotonic span ID.
    pub wire_id: u64,
    /// Enclosing parent span ID, if any.
    pub parent_id: Option<u64>,
    /// Nesting depth (`0` = root).
    pub depth: u16,
    /// Span name (e.g. `"ViewTree::compute_layout_with_text"`).
    pub name: String,
    /// Target module path.
    pub target: String,
    /// Severity level.
    pub level: TraceLevel,
    /// Start offset in microseconds relative to the frame start.
    pub start_offset_us: u64,
    /// Span duration in microseconds.
    pub duration_us: u64,
    /// Exclusive self duration (total duration minus direct children, saturated at 0).
    pub self_us: u64,
    /// Classified execution phase.
    pub phase: DominantPhase,
    /// Formatted `key = value` pairs.
    pub fields: Vec<(String, String)>,
    /// Events emitted while this span was active.
    pub pinned_events: Vec<IndexedEvent>,
}

/// Subsystem swimlane category for discrete UI state-machine events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SwimlaneTrack {
    /// `DragInteraction` lifecycle.
    Drag,
    /// Overlays & tooltips (`overlay::resolver`).
    Overlay,
    /// Menus & submenus (`widgets::menu`).
    Menu,
    /// Back / focus / IME routing (`back`, `ime`, `text_input`).
    RoutingAndIme,
    /// Shared-element & presence transitions.
    Transitions,
    /// Application-defined custom swimlane (`lumina.swimlane = "..."` or `"Markers"`).
    Custom,
}

impl SwimlaneTrack {
    /// All built-in tracks in display order.
    pub const ALL: [Self; 5] = [
        Self::Drag,
        Self::Overlay,
        Self::Menu,
        Self::RoutingAndIme,
        Self::Transitions,
    ];

    /// Human-readable swimlane label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Drag => "Drag",
            Self::Overlay => "Overlays",
            Self::Menu => "Menus",
            Self::RoutingAndIme => "Back / IME",
            Self::Transitions => "Transitions",
            Self::Custom => "Custom",
        }
    }
}

/// One discrete state transition plotted on the State-Machine Swimlanes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StateSwimlaneEvent {
    /// Index into [`TraceSession::frames`].
    pub frame_index: usize,
    /// Absolute timestamp in microseconds since capture start.
    pub timestamp_us: u64,
    /// Subsystem swimlane track.
    pub track: SwimlaneTrack,
    /// Custom track name when `track == SwimlaneTrack::Custom` (e.g. `"Markers"`, `"Network"`).
    pub custom_track: Option<String>,
    /// Short pill label (e.g. `"tooltip shown"`, `"Drag: dropped"`).
    pub label: String,
    /// Additional detail summary.
    pub detail: String,
    /// Correlated `ViewId`, if present.
    pub view_id: Option<u64>,
    /// Correlated enclosing span ID, if present.
    pub span_id: Option<u64>,
}

impl StateSwimlaneEvent {
    /// Display name of the swimlane track this event belongs to.
    #[must_use]
    pub fn track_name(&self) -> &str {
        self.custom_track
            .as_deref()
            .unwrap_or_else(|| self.track.label())
    }
}

/// Application-defined counter sample extracted from `lumina.counter = "<name>"`
/// events (with numeric `value`, plus optional `max` and `unit` fields).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct CustomCounterSample {
    /// Counter display name.
    pub name: String,
    /// Recorded numeric value.
    pub value: f64,
    /// Optional upper bound used to scale progress bars in viewers.
    pub max: Option<f64>,
    /// Optional display unit suffix (e.g. `"ms"`, `"KB"`, `"items"`).
    pub unit: Option<String>,
}

/// Optional customization rules for [`TraceSession::from_capture_with_config`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct TraceAnalyzerConfig {
    /// Custom `(target_prefix_or_span_substring, DominantPhase)` rules checked
    /// before Lumina's built-in phase classifier.
    pub custom_phase_rules: Vec<(String, DominantPhase)>,
    /// Optional target FPS override for budget calculation.
    pub target_fps_override: Option<f32>,
}

impl TraceAnalyzerConfig {
    /// Builds an analyzer configuration by mutating [`Self::default`] in `f`.
    #[must_use]
    pub fn build(f: impl FnOnce(&mut Self)) -> Self {
        let mut value = Self::default();
        f(&mut value);
        value
    }

    /// Returns a modified copy of this analyzer configuration by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }

    /// Classifies spans whose target or name contains `matcher` under `phase`.
    #[must_use]
    pub fn with_phase_rule(mut self, matcher: impl Into<String>, phase: DominantPhase) -> Self {
        self.custom_phase_rules.push((matcher.into(), phase));
        self
    }

    /// Overrides the target FPS used for frame-budget comparisons.
    #[must_use]
    pub fn with_target_fps(mut self, fps: f32) -> Self {
        self.target_fps_override = Some(fps.max(1.0));
        self
    }
}

/// Aggregated span hotspot across all frames in a [`TraceSession`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SpanHotspot {
    /// Span name.
    pub name: String,
    /// Target module path.
    pub target: String,
    /// Classified execution phase.
    pub phase: DominantPhase,
    /// Total number of invocations across the session.
    pub calls: usize,
    /// Sum of inclusive durations across all calls (microseconds).
    pub total_us: u64,
    /// Sum of exclusive self durations across all calls (microseconds).
    pub self_us: u64,
    /// Median inclusive duration (microseconds).
    pub median_us: u64,
    /// 95th-percentile inclusive duration (microseconds).
    pub p95_us: u64,
    /// Maximum single-call inclusive duration (microseconds).
    pub max_us: u64,
}

/// Per-span comparison entry produced by [`TraceSession::diff_against`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SpanDiffEntry {
    /// Span name.
    pub name: String,
    /// Baseline median duration in microseconds (`0` if absent in baseline).
    pub baseline_median_us: u64,
    /// Candidate median duration in microseconds (`0` if absent in candidate).
    pub candidate_median_us: u64,
    /// Signed delta (`candidate - baseline`) in microseconds.
    pub delta_us: i64,
}

/// A/B comparison summary between a candidate [`TraceSession`] and a baseline
/// [`TraceSession`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TraceDiff {
    /// Baseline median frame duration in microseconds.
    pub baseline_median_frame_us: u64,
    /// Candidate median frame duration in microseconds.
    pub candidate_median_frame_us: u64,
    /// Signed median frame delta (`candidate - baseline`) in microseconds.
    pub median_frame_delta_us: i64,
    /// Baseline p95 frame duration in microseconds.
    pub baseline_p95_frame_us: u64,
    /// Candidate p95 frame duration in microseconds.
    pub candidate_p95_frame_us: u64,
    /// Signed p95 frame delta (`candidate - baseline`) in microseconds.
    pub p95_frame_delta_us: i64,
    /// Mean layout reuse ratio in baseline (`0.0..=1.0`).
    pub baseline_reuse_ratio: f32,
    /// Mean layout reuse ratio in candidate (`0.0..=1.0`).
    pub candidate_reuse_ratio: f32,
    /// Mean quad batches per frame in baseline.
    pub baseline_avg_batches: f32,
    /// Mean quad batches per frame in candidate.
    pub candidate_avg_batches: f32,
    /// Per-span median deltas sorted by largest absolute change first.
    pub span_deltas: Vec<SpanDiffEntry>,
}

/// Performance thresholds for headless CI assertions via
/// [`TraceSession::check_budget`].
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct TraceBudget {
    /// Optional upper bound on p95 frame duration in microseconds.
    pub max_p95_frame_us: Option<u64>,
    /// Optional upper bound on median frame duration in microseconds.
    pub max_median_frame_us: Option<u64>,
    /// Optional maximum number of frames with `AnomalyKind::LayoutChurn`.
    pub max_layout_churn_frames: Option<usize>,
    /// Optional maximum total glyph atlas shelf evictions across the capture.
    pub max_shelf_evictions: Option<u32>,
    /// Optional maximum count of `WARN` / `ERROR` anomalies across the capture.
    pub max_warnings_or_errors: Option<usize>,
}

impl TraceBudget {
    /// Builds a trace budget by mutating [`Self::default`] in `f`.
    #[must_use]
    pub fn build(f: impl FnOnce(&mut Self)) -> Self {
        let mut value = Self::default();
        f(&mut value);
        value
    }

    /// Returns a modified copy of this trace budget by applying `f`.
    #[must_use]
    pub fn with(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }

    /// Sets the maximum allowed p95 frame duration in milliseconds.
    #[must_use]
    pub fn max_p95_ms(mut self, ms: f32) -> Self {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            self.max_p95_frame_us = Some((f64::from(ms.max(0.0)) * 1000.0) as u64);
        }
        self
    }

    /// Sets the maximum allowed median frame duration in milliseconds.
    #[must_use]
    pub fn max_median_ms(mut self, ms: f32) -> Self {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            self.max_median_frame_us = Some((f64::from(ms.max(0.0)) * 1000.0) as u64);
        }
        self
    }

    /// Sets the maximum allowed number of frames with layout diff churn.
    #[must_use]
    pub fn max_layout_churn_frames(mut self, frames: usize) -> Self {
        self.max_layout_churn_frames = Some(frames);
        self
    }

    /// Sets the maximum allowed glyph atlas shelf evictions across the capture.
    #[must_use]
    pub fn max_shelf_evictions(mut self, evictions: u32) -> Self {
        self.max_shelf_evictions = Some(evictions);
        self
    }

    /// Sets the maximum allowed warning/error anomalies across the capture.
    #[must_use]
    pub fn max_warnings_or_errors(mut self, count: usize) -> Self {
        self.max_warnings_or_errors = Some(count);
        self
    }
}

/// Pre-computed summary for one frame in a [`TraceSession`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FrameSummary {
    /// Index into `TraceCapture::frames`.
    pub frame_index: usize,
    /// Frame number reported by the engine.
    pub frame_number: u64,
    /// Start timestamp in microseconds since capture start.
    pub start_us: u64,
    /// Total frame wall duration in microseconds.
    pub duration_us: u64,
    /// Viewport dimensions `(width, height)`.
    pub viewport: (u32, u32),
    /// Dominant CPU phase for filmstrip bar color.
    pub dominant_phase: DominantPhase,
    /// Sum of durations by phase (microseconds).
    pub phase_us: [u64; 6],
    /// Hierarchical flamegraph spans for this frame.
    pub spans: Vec<IndexedSpan>,
    /// Unparented events in this frame (outside any open span).
    pub orphan_events: Vec<IndexedEvent>,
    /// Aligned GPU pass timings for this frame.
    pub gpu_passes: Vec<GpuPassSummary>,
    /// Total GPU duration in microseconds, if available.
    pub gpu_total_us: Option<f64>,
    /// Damage rects marked during this frame (`[x, y, w, h]`).
    pub damage_rects: Vec<[f32; 4]>,
    /// Layout diff counters, if a layout diff ran in this frame.
    pub diff_stats: Option<LayoutDiffStats>,
    /// Quad buffer uploads in this frame.
    pub quad_uploads: Vec<QuadUploadRecord>,
    /// Text buffer uploads in this frame.
    pub text_uploads: Vec<TextUploadRecord>,
    /// Count of text cache misses in this frame.
    pub text_cache_misses: u32,
    /// Count of glyph atlas shelf evictions in this frame.
    pub shelf_evictions: u32,
    /// Application-defined counters (`lumina.counter = "..."`) recorded in this frame.
    pub custom_counters: Vec<CustomCounterSample>,
    /// Anomaly and interaction pins for the filmstrip.
    pub anomalies: Vec<FrameAnomaly>,
    /// Records dropped immediately before this frame.
    pub dropped_before: u32,
    /// Whether this frame contains a wireframe snapshot.
    pub has_wireframe: bool,
}

/// Rolling median quiet-frame baseline used by the Flamegraph ghost-diff lens.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct BaselineStats {
    /// Median frame duration in microseconds.
    pub median_frame_us: u64,
    /// 95th-percentile frame duration in microseconds.
    pub p95_frame_us: u64,
    /// Median duration in microseconds keyed by span name.
    pub median_span_us: HashMap<String, u64>,
}

/// Indexed, query-ready trace session for `TraceScopePanel` and exporters.
#[derive(Debug, Clone)]
pub struct TraceSession {
    capture: TraceCapture,
    frames: Vec<FrameSummary>,
    swimlanes: Vec<StateSwimlaneEvent>,
    baseline: BaselineStats,
    target_fps_override: Option<f32>,
}

impl TraceSession {
    /// Builds an indexed [`TraceSession`] from a decoded or frozen [`TraceCapture`].
    #[must_use]
    pub fn from_capture(capture: TraceCapture) -> Self {
        Self::from_capture_with_config(capture, TraceAnalyzerConfig::default())
    }

    /// Builds an indexed [`TraceSession`] with custom phase rules and/or target
    /// FPS budget overrides.
    #[must_use]
    pub fn from_capture_with_config(capture: TraceCapture, config: TraceAnalyzerConfig) -> Self {
        let effective_fps = config
            .target_fps_override
            .unwrap_or(capture.metadata.target_fps);
        let budget_us = if effective_fps > 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                (1_000_000.0 / f64::from(effective_fps)) as u64
            }
        } else {
            16_667
        };

        let mut frames = Vec::with_capacity(capture.frames.len());
        let mut swimlanes = Vec::new();
        let mut delayed_gpu_passes: Vec<(u64, GpuPassSummary)> = Vec::new();
        let mut delayed_gpu_totals: Vec<(u64, f64)> = Vec::new();

        for (frame_index, chunk) in capture.frames.iter().enumerate() {
            let summary = index_frame(
                &capture,
                chunk,
                frame_index,
                budget_us,
                &config.custom_phase_rules,
                &mut swimlanes,
                &mut delayed_gpu_passes,
                &mut delayed_gpu_totals,
            );
            frames.push(summary);
        }

        // Align 1-frame-delayed GPU timings onto their producing frame_number.
        if !delayed_gpu_passes.is_empty() || !delayed_gpu_totals.is_empty() {
            let mut by_frame_num: HashMap<u64, usize> = HashMap::with_capacity(frames.len());
            for (idx, f) in frames.iter().enumerate() {
                by_frame_num.insert(f.frame_number, idx);
            }
            for (gpu_frame, pass) in delayed_gpu_passes {
                if let Some(&idx) = by_frame_num.get(&gpu_frame)
                    && let Some(frame) = frames.get_mut(idx)
                {
                    frame.gpu_passes.push(pass);
                }
            }
            for (gpu_frame, total) in delayed_gpu_totals {
                if let Some(&idx) = by_frame_num.get(&gpu_frame)
                    && let Some(frame) = frames.get_mut(idx)
                {
                    frame.gpu_total_us = Some(total);
                }
            }
        }

        let baseline = compute_baseline(&frames);

        Self {
            capture,
            frames,
            swimlanes,
            baseline,
            target_fps_override: config.target_fps_override,
        }
    }

    /// Underlying raw [`TraceCapture`].
    #[must_use]
    pub fn capture(&self) -> &TraceCapture {
        &self.capture
    }

    /// Indexed per-frame summaries in chronological order.
    #[must_use]
    pub fn frames(&self) -> &[FrameSummary] {
        &self.frames
    }

    /// Looks up a frame summary by index.
    #[must_use]
    pub fn frame(&self, index: usize) -> Option<&FrameSummary> {
        self.frames.get(index)
    }

    /// Returns the nearest available wireframe snapshot at or before `frame_index`.
    #[must_use]
    pub fn wireframe_for_frame(&self, frame_index: usize) -> Option<&[super::WireframeNode]> {
        let clamped = frame_index.min(self.capture.frames.len().saturating_sub(1));
        for i in (0..=clamped).rev() {
            if let Some(wf) = self
                .capture
                .frames
                .get(i)
                .and_then(|f| f.wireframe.as_deref())
            {
                return Some(wf);
            }
        }
        None
    }

    /// Discrete state-machine swimlane events across the capture.
    #[must_use]
    pub fn swimlanes(&self) -> &[StateSwimlaneEvent] {
        &self.swimlanes
    }

    /// Rolling quiet-frame median baseline stats.
    #[must_use]
    pub fn baseline(&self) -> &BaselineStats {
        &self.baseline
    }

    /// Target frame budget in microseconds derived from `metadata.target_fps`
    /// (or [`TraceAnalyzerConfig::target_fps_override`]).
    #[must_use]
    pub fn budget_us(&self) -> u64 {
        let fps = self
            .target_fps_override
            .unwrap_or(self.capture.metadata.target_fps);
        if fps > 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                (1_000_000.0 / f64::from(fps)) as u64
            }
        } else {
            16_667
        }
    }

    /// Distinct custom swimlane track names present in this capture (in first-seen order).
    #[must_use]
    pub fn custom_swimlane_tracks(&self) -> Vec<String> {
        let mut tracks = Vec::new();
        for ev in &self.swimlanes {
            if let Some(ref name) = ev.custom_track
                && !tracks.contains(name)
            {
                tracks.push(name.clone());
            }
        }
        tracks
    }

    /// Returns the slowest frame in the capture, if non-empty.
    #[must_use]
    pub fn worst_frame(&self) -> Option<&FrameSummary> {
        self.frames.iter().max_by_key(|f| f.duration_us)
    }

    /// Counts total anomalies of `kind` across all frames.
    #[must_use]
    pub fn anomaly_count(&self, kind: AnomalyKind) -> usize {
        self.frames
            .iter()
            .flat_map(|f| f.anomalies.iter())
            .filter(|a| a.kind == kind)
            .count()
    }

    /// Aggregates span timings across every frame in the session, sorted by
    /// exclusive self time descending.
    #[must_use]
    pub fn hotspots(&self) -> Vec<SpanHotspot> {
        struct Acc {
            target: String,
            phase: DominantPhase,
            total_us: u64,
            self_us: u64,
            max_us: u64,
            samples: Vec<u64>,
        }
        let mut map: HashMap<String, Acc> = HashMap::new();
        for frame in &self.frames {
            for span in &frame.spans {
                if span.name == super::FRAME_SPAN_NAME {
                    continue;
                }
                let entry = map.entry(span.name.clone()).or_insert_with(|| Acc {
                    target: span.target.clone(),
                    phase: span.phase,
                    total_us: 0,
                    self_us: 0,
                    max_us: 0,
                    samples: Vec::new(),
                });
                entry.total_us = entry.total_us.saturating_add(span.duration_us);
                entry.self_us = entry.self_us.saturating_add(span.self_us);
                entry.max_us = entry.max_us.max(span.duration_us);
                entry.samples.push(span.duration_us);
            }
        }
        let mut out: Vec<SpanHotspot> = map
            .into_iter()
            .map(|(name, mut acc)| {
                acc.samples.sort_unstable();
                let calls = acc.samples.len();
                let median_us = percentile(&acc.samples, 50);
                let p95_us = percentile(&acc.samples, 95);
                SpanHotspot {
                    name,
                    target: acc.target,
                    phase: acc.phase,
                    calls,
                    total_us: acc.total_us,
                    self_us: acc.self_us,
                    median_us,
                    p95_us,
                    max_us: acc.max_us,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.self_us
                .cmp(&a.self_us)
                .then_with(|| b.total_us.cmp(&a.total_us))
                .then_with(|| a.name.cmp(&b.name))
        });
        out
    }

    /// Computes an A/B comparison between `self` (candidate) and `baseline`.
    #[must_use]
    pub fn diff_against(&self, baseline: &TraceSession) -> TraceDiff {
        let base_med = baseline.baseline.median_frame_us;
        let cand_med = self.baseline.median_frame_us;
        let base_p95 = baseline.baseline.p95_frame_us;
        let cand_p95 = self.baseline.p95_frame_us;

        let mean_reuse = |frames: &[FrameSummary]| -> f32 {
            let mut sum = 0.0_f32;
            let mut count = 0_u32;
            for f in frames {
                if let Some(d) = f.diff_stats {
                    sum += d.reuse_ratio();
                    count += 1;
                }
            }
            if count == 0 { 1.0 } else { sum / count as f32 }
        };
        let mean_batches = |frames: &[FrameSummary]| -> f32 {
            if frames.is_empty() {
                return 0.0;
            }
            let total: u64 = frames
                .iter()
                .flat_map(|f| f.quad_uploads.iter())
                .map(|q| u64::from(q.batches))
                .sum();
            total as f32 / frames.len() as f32
        };

        let mut all_names: Vec<String> = baseline
            .baseline
            .median_span_us
            .keys()
            .chain(self.baseline.median_span_us.keys())
            .cloned()
            .collect();
        all_names.sort();
        all_names.dedup();

        let mut span_deltas: Vec<SpanDiffEntry> = all_names
            .into_iter()
            .map(|name| {
                let b = baseline
                    .baseline
                    .median_span_us
                    .get(&name)
                    .copied()
                    .unwrap_or(0);
                let c = self
                    .baseline
                    .median_span_us
                    .get(&name)
                    .copied()
                    .unwrap_or(0);
                let delta_us = i64::try_from(c)
                    .unwrap_or(i64::MAX)
                    .saturating_sub(i64::try_from(b).unwrap_or(i64::MAX));
                SpanDiffEntry {
                    name,
                    baseline_median_us: b,
                    candidate_median_us: c,
                    delta_us,
                }
            })
            .collect();
        span_deltas.sort_by(|a, b| {
            b.delta_us
                .unsigned_abs()
                .cmp(&a.delta_us.unsigned_abs())
                .then_with(|| a.name.cmp(&b.name))
        });

        TraceDiff {
            baseline_median_frame_us: base_med,
            candidate_median_frame_us: cand_med,
            median_frame_delta_us: i64::try_from(cand_med)
                .unwrap_or(i64::MAX)
                .saturating_sub(i64::try_from(base_med).unwrap_or(i64::MAX)),
            baseline_p95_frame_us: base_p95,
            candidate_p95_frame_us: cand_p95,
            p95_frame_delta_us: i64::try_from(cand_p95)
                .unwrap_or(i64::MAX)
                .saturating_sub(i64::try_from(base_p95).unwrap_or(i64::MAX)),
            baseline_reuse_ratio: mean_reuse(&baseline.frames),
            candidate_reuse_ratio: mean_reuse(&self.frames),
            baseline_avg_batches: mean_batches(&baseline.frames),
            candidate_avg_batches: mean_batches(&self.frames),
            span_deltas,
        }
    }

    /// Evaluates headless CI performance assertions against `budget`.
    ///
    /// Returns `Ok(())` when all configured thresholds pass, or `Err(violations)`
    /// listing every failing budget check.
    ///
    /// # Errors
    /// Returns a list of human-readable violation messages when one or more
    /// thresholds in `budget` are exceeded.
    pub fn check_budget(&self, budget: &TraceBudget) -> Result<(), Vec<String>> {
        let mut violations = Vec::new();
        if let Some(max_p95) = budget.max_p95_frame_us
            && self.baseline.p95_frame_us > max_p95
        {
            violations.push(format!(
                "p95 frame time {:.2} ms exceeded budget {:.2} ms",
                self.baseline.p95_frame_us as f64 / 1000.0,
                max_p95 as f64 / 1000.0
            ));
        }
        if let Some(max_med) = budget.max_median_frame_us
            && self.baseline.median_frame_us > max_med
        {
            violations.push(format!(
                "median frame time {:.2} ms exceeded budget {:.2} ms",
                self.baseline.median_frame_us as f64 / 1000.0,
                max_med as f64 / 1000.0
            ));
        }
        if let Some(max_churn) = budget.max_layout_churn_frames {
            let churn_frames = self
                .frames
                .iter()
                .filter(|f| {
                    f.anomalies
                        .iter()
                        .any(|a| a.kind == AnomalyKind::LayoutChurn)
                })
                .count();
            if churn_frames > max_churn {
                violations.push(format!(
                    "{churn_frames} frames had layout churn (budget: <= {max_churn})"
                ));
            }
        }
        if let Some(max_evictions) = budget.max_shelf_evictions {
            let total_evictions: u32 = self
                .frames
                .iter()
                .fold(0, |acc, f| acc.saturating_add(f.shelf_evictions));
            if total_evictions > max_evictions {
                violations.push(format!(
                    "{total_evictions} glyph atlas shelf evictions (budget: <= {max_evictions})"
                ));
            }
        }
        if let Some(max_warns) = budget.max_warnings_or_errors {
            let count = self.anomaly_count(AnomalyKind::WarningOrError);
            if count > max_warns {
                violations.push(format!(
                    "{count} warning/error trace events (budget: <= {max_warns})"
                ));
            }
        }
        if violations.is_empty() {
            Ok(())
        } else {
            Err(violations)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn index_frame(
    capture: &TraceCapture,
    chunk: &FrameChunk,
    frame_index: usize,
    budget_us: u64,
    custom_phase_rules: &[(String, DominantPhase)],
    swimlanes: &mut Vec<StateSwimlaneEvent>,
    delayed_gpu_passes: &mut Vec<(u64, GpuPassSummary)>,
    delayed_gpu_totals: &mut Vec<(u64, f64)>,
) -> FrameSummary {
    let mut span_by_id: HashMap<u64, usize> = HashMap::new();
    let mut spans: Vec<IndexedSpan> = Vec::new();
    let mut orphan_events: Vec<IndexedEvent> = Vec::new();
    let mut damage_rects: Vec<[f32; 4]> = Vec::new();
    let mut diff_stats: Option<LayoutDiffStats> = None;
    let mut quad_uploads: Vec<QuadUploadRecord> = Vec::new();
    let mut text_uploads: Vec<TextUploadRecord> = Vec::new();
    let mut text_cache_misses: u32 = 0;
    let mut shelf_evictions: u32 = 0;
    let mut custom_counters: Vec<CustomCounterSample> = Vec::new();
    let mut anomalies: Vec<FrameAnomaly> = Vec::new();

    if chunk.dropped_before > 0 {
        anomalies.push(FrameAnomaly {
            kind: AnomalyKind::DroppedRecords,
            label: format!("{} records dropped", chunk.dropped_before),
            view_id: None,
            span_id: None,
        });
    }

    for rec in &chunk.records {
        match rec {
            TraceRecord::SpanOpen {
                wire_id,
                parent_id,
                callsite_id,
                ts_us,
                fields,
            } => {
                let (name, target, level) = resolve_callsite(capture, *callsite_id);
                let depth = parent_id
                    .and_then(|pid| span_by_id.get(&pid))
                    .and_then(|&idx| spans.get(idx))
                    .map(|p| p.depth.saturating_add(1))
                    .unwrap_or(0);
                let phase = classify_phase_with_rules(name, target, custom_phase_rules);
                let formatted = format_fields(capture, fields);
                let idx = spans.len();
                span_by_id.insert(*wire_id, idx);
                spans.push(IndexedSpan {
                    wire_id: *wire_id,
                    parent_id: *parent_id,
                    depth,
                    name: name.to_owned(),
                    target: target.to_owned(),
                    level,
                    start_offset_us: ts_us.saturating_sub(chunk.start_us),
                    duration_us: 0,
                    self_us: 0,
                    phase,
                    fields: formatted,
                    pinned_events: Vec::new(),
                });
            }
            TraceRecord::SpanClose {
                wire_id,
                duration_us,
            } => {
                if let Some(&idx) = span_by_id.get(wire_id)
                    && let Some(span) = spans.get_mut(idx)
                {
                    span.duration_us = *duration_us;
                }
            }
            TraceRecord::Event {
                span_id,
                callsite_id,
                ts_us,
                message,
                fields,
            } => {
                let (cs_name, target, level) = resolve_callsite(capture, *callsite_id);
                let msg = message
                    .map(|m| capture.str_at(m))
                    .filter(|s| !s.is_empty())
                    .unwrap_or(cs_name);
                let view_id = find_view_id(fields);
                let formatted = format_fields(capture, fields);

                // Extract specialized domain telemetry
                if msg == "Damage region marked" {
                    if let Some(rect) = find_rect(capture, fields) {
                        damage_rects.push(rect);
                    }
                } else if msg == "layout diff with text complete" || msg == "layout diff complete" {
                    let parsed = LayoutDiffStats {
                        created: find_u32(capture, fields, "created").unwrap_or(0),
                        style_updated: find_u32(capture, fields, "style_updated").unwrap_or(0),
                        children_updated: find_u32(capture, fields, "children_updated")
                            .unwrap_or(0),
                        fully_reused: find_u32(capture, fields, "fully_reused").unwrap_or(0),
                    };
                    if parsed.created > 0 {
                        anomalies.push(FrameAnomaly {
                            kind: AnomalyKind::LayoutChurn,
                            label: format!("+{} layout nodes", parsed.created),
                            view_id,
                            span_id: *span_id,
                        });
                    }
                    diff_stats = Some(parsed);
                } else if msg == "quad buffer upload" {
                    quad_uploads.push(QuadUploadRecord {
                        buffer: find_str(capture, fields, "buffer")
                            .unwrap_or("quads")
                            .to_owned(),
                        instances: find_u32(capture, fields, "instances").unwrap_or(0),
                        batches: find_u32(capture, fields, "batches").unwrap_or(0),
                        has_blur: find_bool(capture, fields, "has_blur").unwrap_or(false),
                        material_count: find_u32(capture, fields, "material_count").unwrap_or(0),
                    });
                } else if msg == "text buffer upload" {
                    text_uploads.push(TextUploadRecord {
                        pipeline: find_str(capture, fields, "pipeline")
                            .unwrap_or("plain")
                            .to_owned(),
                        glyphs: find_u32(capture, fields, "glyphs").unwrap_or(0),
                    });
                } else if msg == "GPU pass timing" {
                    if let (Some(pass), Some(gpu_us)) = (
                        find_str(capture, fields, "pass"),
                        find_f64(capture, fields, "gpu_us"),
                    ) {
                        let gpu_frame = find_u64(capture, fields, "gpu_frame")
                            .unwrap_or_else(|| chunk.frame_number.saturating_sub(1));
                        delayed_gpu_passes.push((
                            gpu_frame,
                            GpuPassSummary {
                                label: pass.to_owned(),
                                gpu_us,
                            },
                        ));
                    }
                } else if msg == "GPU frame timing" {
                    if let Some(total) = find_f64(capture, fields, "gpu_total_us") {
                        let gpu_frame = find_u64(capture, fields, "gpu_frame")
                            .unwrap_or_else(|| chunk.frame_number.saturating_sub(1));
                        delayed_gpu_totals.push((gpu_frame, total));
                    }
                } else if msg.starts_with("text cache miss") {
                    text_cache_misses = text_cache_misses.saturating_add(1);
                } else if msg == "Evicted a glyph atlas shelf" {
                    shelf_evictions = shelf_evictions.saturating_add(1);
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::CacheChurn,
                        label: String::from("Glyph shelf evicted"),
                        view_id,
                        span_id: *span_id,
                    });
                } else if msg == "Style cache invalidated" {
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::CacheChurn,
                        label: String::from("Style cache invalidated"),
                        view_id,
                        span_id: *span_id,
                    });
                } else if msg.contains("escalating to DualFilter")
                    || msg.contains("falling back to Kawase")
                {
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::Fallback,
                        label: msg.to_owned(),
                        view_id,
                        span_id: *span_id,
                    });
                }

                // Zero-config user instrumentation via `lumina.*` tracing fields
                if let Some(counter_name) = find_str(capture, fields, "lumina.counter")
                    && let Some(value) = find_f64(capture, fields, "value")
                {
                    custom_counters.push(CustomCounterSample {
                        name: counter_name.to_owned(),
                        value,
                        max: find_f64(capture, fields, "max"),
                        unit: find_str(capture, fields, "unit").map(str::to_owned),
                    });
                }
                if let Some(anom_label) = find_str(capture, fields, "lumina.anomaly") {
                    let label = if anom_label.is_empty() {
                        msg.to_owned()
                    } else {
                        anom_label.to_owned()
                    };
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::UserAnomaly,
                        label,
                        view_id,
                        span_id: *span_id,
                    });
                }

                // State-machine swimlane & marker extraction
                if find_bool(capture, fields, "lumina.marker") == Some(true) {
                    let detail = formatted
                        .iter()
                        .filter(|(k, _)| k != "lumina.marker")
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    swimlanes.push(StateSwimlaneEvent {
                        frame_index,
                        timestamp_us: *ts_us,
                        track: SwimlaneTrack::Custom,
                        custom_track: Some(String::from("Markers")),
                        label: msg.to_owned(),
                        detail,
                        view_id,
                        span_id: *span_id,
                    });
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::Marker,
                        label: msg.to_owned(),
                        view_id,
                        span_id: *span_id,
                    });
                } else if let Some(custom_track) = find_str(capture, fields, "lumina.swimlane")
                    && !custom_track.is_empty()
                {
                    let detail = formatted
                        .iter()
                        .filter(|(k, _)| k != "lumina.swimlane")
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    swimlanes.push(StateSwimlaneEvent {
                        frame_index,
                        timestamp_us: *ts_us,
                        track: SwimlaneTrack::Custom,
                        custom_track: Some(custom_track.to_owned()),
                        label: msg.to_owned(),
                        detail,
                        view_id,
                        span_id: *span_id,
                    });
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::Interaction,
                        label: format!("{custom_track}: {msg}"),
                        view_id,
                        span_id: *span_id,
                    });
                } else if let Some(track) = classify_swimlane(target, msg) {
                    let detail = formatted
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    swimlanes.push(StateSwimlaneEvent {
                        frame_index,
                        timestamp_us: *ts_us,
                        track,
                        custom_track: None,
                        label: msg.to_owned(),
                        detail,
                        view_id,
                        span_id: *span_id,
                    });
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::Interaction,
                        label: msg.to_owned(),
                        view_id,
                        span_id: *span_id,
                    });
                }

                if matches!(level, TraceLevel::Warn | TraceLevel::Error) {
                    anomalies.push(FrameAnomaly {
                        kind: AnomalyKind::WarningOrError,
                        label: msg.to_owned(),
                        view_id,
                        span_id: *span_id,
                    });
                }

                let indexed = IndexedEvent {
                    offset_us: ts_us.saturating_sub(chunk.start_us),
                    span_id: *span_id,
                    target: target.to_owned(),
                    level,
                    message: msg.to_owned(),
                    fields: formatted,
                    view_id,
                };
                if let Some(sid) = span_id
                    && let Some(&idx) = span_by_id.get(sid)
                    && let Some(span) = spans.get_mut(idx)
                {
                    span.pinned_events.push(indexed);
                } else {
                    orphan_events.push(indexed);
                }
            }
        }
    }

    // Compute exclusive self duration for each span (total minus direct children).
    let mut child_dur_by_parent: HashMap<u64, u64> = HashMap::new();
    for span in &spans {
        if let Some(pid) = span.parent_id {
            let entry = child_dur_by_parent.entry(pid).or_insert(0);
            *entry = entry.saturating_add(span.duration_us);
        }
    }
    for span in &mut spans {
        let child_sum = child_dur_by_parent.get(&span.wire_id).copied().unwrap_or(0);
        span.self_us = span.duration_us.saturating_sub(child_sum);
    }

    let mut duration_us = chunk.end_us.saturating_sub(chunk.start_us);
    if duration_us == 0 {
        duration_us = spans.iter().map(|s| s.duration_us).max().unwrap_or(0);
    }

    if text_cache_misses >= 8 {
        anomalies.push(FrameAnomaly {
            kind: AnomalyKind::CacheChurn,
            label: format!("{text_cache_misses} text cache misses"),
            view_id: None,
            span_id: None,
        });
    }

    if duration_us > budget_us {
        anomalies.push(FrameAnomaly {
            kind: AnomalyKind::FrameSpike,
            label: format!("{:.1} ms (over budget)", duration_us as f64 / 1000.0),
            view_id: None,
            span_id: None,
        });
    }

    // Aggregate per-phase CPU time (excluding the root frame wrapper span).
    let mut phase_us = [0_u64; 6];
    for span in &spans {
        if span.name == super::FRAME_SPAN_NAME {
            continue;
        }
        let slot = phase_index(span.phase);
        if let Some(acc) = phase_us.get_mut(slot) {
            *acc = acc.saturating_add(span.duration_us);
        }
    }
    let dominant_phase = dominant_phase_from_totals(&phase_us);

    FrameSummary {
        frame_index,
        frame_number: chunk.frame_number,
        start_us: chunk.start_us,
        duration_us,
        viewport: chunk.viewport,
        dominant_phase,
        phase_us,
        spans,
        orphan_events,
        gpu_passes: Vec::new(),
        gpu_total_us: None,
        damage_rects,
        diff_stats,
        quad_uploads,
        text_uploads,
        text_cache_misses,
        shelf_evictions,
        custom_counters,
        anomalies,
        dropped_before: chunk.dropped_before,
        has_wireframe: chunk.wireframe.is_some(),
    }
}

fn compute_baseline(frames: &[FrameSummary]) -> BaselineStats {
    if frames.is_empty() {
        return BaselineStats::default();
    }
    let mut durs: Vec<u64> = frames.iter().map(|f| f.duration_us).collect();
    durs.sort_unstable();
    let median_frame_us = percentile(&durs, 50);
    let p95_frame_us = percentile(&durs, 95);

    let mut per_span: HashMap<String, Vec<u64>> = HashMap::new();
    for frame in frames {
        for span in &frame.spans {
            per_span
                .entry(span.name.clone())
                .or_default()
                .push(span.duration_us);
        }
    }
    let mut median_span_us = HashMap::with_capacity(per_span.len());
    for (name, mut samples) in per_span {
        samples.sort_unstable();
        median_span_us.insert(name, percentile(&samples, 50));
    }

    BaselineStats {
        median_frame_us,
        p95_frame_us,
        median_span_us,
    }
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = sorted
        .len()
        .saturating_sub(1)
        .saturating_mul(pct)
        .saturating_div(100);
    sorted.get(idx).copied().unwrap_or(0)
}

fn resolve_callsite(capture: &TraceCapture, id: u32) -> (&str, &str, TraceLevel) {
    match capture.callsite(id) {
        Some(cs) => (capture.str_at(cs.name), capture.str_at(cs.target), cs.level),
        None => ("<unknown>", "", TraceLevel::Trace),
    }
}

fn classify_phase_with_rules(
    name: &str,
    target: &str,
    custom_rules: &[(String, DominantPhase)],
) -> DominantPhase {
    for (matcher, phase) in custom_rules {
        if !matcher.is_empty()
            && (target.starts_with(matcher.as_str()) || name.contains(matcher.as_str()))
        {
            return *phase;
        }
    }
    classify_phase(name, target)
}

fn classify_phase(name: &str, target: &str) -> DominantPhase {
    if name.contains("diff") {
        DominantPhase::Diff
    } else if name.contains("compute_layout") || target.contains("::layout") {
        if name.contains("handle_window_event") {
            DominantPhase::Input
        } else {
            DominantPhase::Layout
        }
    } else if name == "Engine::update" || name.contains("handle_window_event") {
        DominantPhase::Input
    } else if name == "Frame::present" {
        DominantPhase::Present
    } else if target.contains("::compositor")
        || target.contains("::pipelines")
        || name.starts_with("Compositor::")
        || name.starts_with("Bloom")
        || name.starts_with("Tonemap")
    {
        DominantPhase::Compositor
    } else {
        DominantPhase::App
    }
}

const fn phase_index(phase: DominantPhase) -> usize {
    match phase {
        DominantPhase::Input => 0,
        DominantPhase::Diff => 1,
        DominantPhase::Layout => 2,
        DominantPhase::Compositor => 3,
        DominantPhase::Present => 4,
        DominantPhase::App => 5,
    }
}

fn dominant_phase_from_totals(totals: &[u64; 6]) -> DominantPhase {
    const ORDER: [DominantPhase; 6] = [
        DominantPhase::Input,
        DominantPhase::Diff,
        DominantPhase::Layout,
        DominantPhase::Compositor,
        DominantPhase::Present,
        DominantPhase::App,
    ];
    let mut best_phase = DominantPhase::Compositor;
    let mut best_us = 0_u64;
    for (&us, &phase) in totals.iter().zip(ORDER.iter()) {
        if us > best_us {
            best_us = us;
            best_phase = phase;
        }
    }
    best_phase
}

fn classify_swimlane(target: &str, msg: &str) -> Option<SwimlaneTrack> {
    if msg.starts_with("DragInteraction") || target.ends_with("::drag") {
        Some(SwimlaneTrack::Drag)
    } else if target.contains("::overlay")
        || msg.contains("tooltip shown")
        || msg.contains("overlay dismissed")
        || msg.contains("presentation dismissed")
    {
        Some(SwimlaneTrack::Overlay)
    } else if target.ends_with("::menu") || msg.starts_with("menu:") {
        Some(SwimlaneTrack::Menu)
    } else if target.ends_with("::back")
        || target.contains("::ime")
        || msg.starts_with("back request")
        || msg.starts_with("text_input:")
    {
        Some(SwimlaneTrack::RoutingAndIme)
    } else if target.ends_with("::shared_element")
        || target.ends_with("::presence")
        || msg.starts_with("shared element:")
        || msg.starts_with("presence:")
    {
        Some(SwimlaneTrack::Transitions)
    } else {
        None
    }
}

fn format_fields(capture: &TraceCapture, fields: &[FieldEntry]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|entry| {
            let k = capture.str_at(entry.name).to_owned();
            let v = match entry.value {
                FieldValue::I64(n) => n.to_string(),
                FieldValue::U64(n) => n.to_string(),
                FieldValue::F64(f) => format!("{f:.2}"),
                FieldValue::Bool(b) => b.to_string(),
                FieldValue::Str(idx) => capture.str_at(idx).to_owned(),
                FieldValue::Rect([x, y, w, h]) => format!("({x:.0}, {y:.0}, {w:.0}×{h:.0})"),
                FieldValue::ViewId(id) => format!("#{id}"),
            };
            (k, v)
        })
        .collect()
}

fn find_view_id(fields: &[FieldEntry]) -> Option<u64> {
    fields.iter().find_map(|f| match f.value {
        FieldValue::ViewId(id) => Some(id),
        _ => None,
    })
}

fn find_rect(capture: &TraceCapture, fields: &[FieldEntry]) -> Option<[f32; 4]> {
    for f in fields {
        if let FieldValue::Rect(r) = f.value {
            return Some(r);
        }
    }
    let x = find_f64(capture, fields, "x")?;
    let y = find_f64(capture, fields, "y")?;
    let w = find_f64(capture, fields, "w")?;
    let h = find_f64(capture, fields, "h")?;
    #[allow(clippy::cast_possible_truncation)]
    Some([x as f32, y as f32, w as f32, h as f32])
}

fn find_u64(capture: &TraceCapture, fields: &[FieldEntry], key: &str) -> Option<u64> {
    fields.iter().find_map(|f| {
        if capture.str_at(f.name) != key {
            return None;
        }
        match f.value {
            FieldValue::U64(v) | FieldValue::ViewId(v) => Some(v),
            FieldValue::I64(v) => u64::try_from(v).ok(),
            _ => None,
        }
    })
}

fn find_u32(capture: &TraceCapture, fields: &[FieldEntry], key: &str) -> Option<u32> {
    find_u64(capture, fields, key).and_then(|v| u32::try_from(v).ok())
}

fn find_f64(capture: &TraceCapture, fields: &[FieldEntry], key: &str) -> Option<f64> {
    fields.iter().find_map(|f| {
        if capture.str_at(f.name) != key {
            return None;
        }
        match f.value {
            FieldValue::F64(v) => Some(v),
            FieldValue::U64(v) => Some(v as f64),
            FieldValue::I64(v) => Some(v as f64),
            _ => None,
        }
    })
}

fn find_bool(capture: &TraceCapture, fields: &[FieldEntry], key: &str) -> Option<bool> {
    fields.iter().find_map(|f| {
        if capture.str_at(f.name) == key
            && let FieldValue::Bool(b) = f.value
        {
            Some(b)
        } else {
            None
        }
    })
}

fn find_str<'a>(capture: &'a TraceCapture, fields: &[FieldEntry], key: &str) -> Option<&'a str> {
    fields.iter().find_map(|f| {
        if capture.str_at(f.name) == key
            && let FieldValue::Str(idx) = f.value
        {
            Some(capture.str_at(idx))
        } else {
            None
        }
    })
}
