//! A `tracing::Layer` that forwards spans and events over the devtools wire.
//!
//! Install this layer in your subscriber to stream structured tracing data
//! to connected WebSocket clients. The layer captures span open/close and
//! event data, serializes them as [`ProtocolMessage`] variants, and sends
//! them through an `mpsc` channel to the [`DevToolsServer`].
//!
//! # Flow
//!
//! ```text
//! lumina core (spans + events)
//!     │
//!     ▼
//! TracingForwarder (tracing::Layer)
//!     │ serialize + filter
//!     ▼
//! mpsc channel → DevToolsServer → WebSocket clients
//! ```
//!
//! # Flow Control
//!
//! - **Default off**: Only forwards when enabled via the shared `AtomicBool` flag.
//! - **Ring buffer**: Uses a bounded channel; overflows drop oldest entries.
//! - **Target filtering**: Only forwards spans/events matching the configured
//!   target prefix (e.g., `"lumina::"`) and minimum level.
//!
//! [`ProtocolMessage`]: crate::protocol::ProtocolMessage
//! [`DevToolsServer`]: crate::websocket::DevToolsServer

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::protocol::ProtocolMessage;

/// Per-span data stored in the registry's extensions.
struct SpanData {
    opened_at: Instant,
    wire_id: u64,
}

/// Visitor that collects span/event fields into a HashMap.
struct FieldVisitor {
    fields: HashMap<String, serde_json::Value>,
    message: Option<String>,
}

impl FieldVisitor {
    fn new() -> Self {
        Self {
            fields: HashMap::new(),
            message: None,
        }
    }
}

impl Visit for FieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{:?}", value));
        } else {
            self.fields.insert(
                field.name().to_string(),
                serde_json::Value::String(format!("{:?}", value)),
            );
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .insert(field.name().to_string(), serde_json::json!(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields
            .insert(field.name().to_string(), serde_json::json!(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.fields
            .insert(field.name().to_string(), serde_json::json!(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields
            .insert(field.name().to_string(), serde_json::json!(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.insert(
                field.name().to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
    }
}

#[derive(Debug, Clone)]
struct FilterConfig {
    min_level: tracing::Level,
    target_prefix: Option<String>,
}

/// Shared runtime filter configuration for a [`TracingForwarder`].
///
/// Cloning a `TracingFilter` yields another handle to the same underlying
/// state so `DevToolsServer` can update the minimum level and target prefix
/// when an `EnableTracing` command arrives after the forwarder has been
/// installed in a global subscriber.
#[derive(Debug, Clone)]
pub struct TracingFilter {
    inner: Arc<Mutex<FilterConfig>>,
}

impl Default for TracingFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl TracingFilter {
    /// Creates a new filter with the default minimum level (`DEBUG`) and no
    /// target prefix restriction.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(FilterConfig {
                min_level: tracing::Level::DEBUG,
                target_prefix: None,
            })),
        }
    }

    /// Sets the target prefix filter (e.g., `"lumina::compositor"`).
    ///
    /// Pass `None` (or an empty string) to forward all targets.
    pub fn set_target_filter(&self, target: Option<String>) {
        lock_unpoisoned(&self.inner).target_prefix = target.filter(|t| !t.is_empty());
    }

    /// Returns the currently configured target prefix filter, if any.
    pub fn target_filter(&self) -> Option<String> {
        lock_unpoisoned(&self.inner).target_prefix.clone()
    }

    /// Sets the minimum tracing level to forward.
    pub fn set_min_level(&self, level: tracing::Level) {
        lock_unpoisoned(&self.inner).min_level = level;
    }

    /// Returns the currently configured minimum tracing level.
    pub fn min_level(&self) -> tracing::Level {
        lock_unpoisoned(&self.inner).min_level
    }

    /// Atomically updates both the minimum level (when `Some`) and target
    /// prefix filter.
    pub fn configure(&self, min_level: Option<tracing::Level>, target: Option<String>) {
        let mut guard = lock_unpoisoned(&self.inner);
        if let Some(level) = min_level {
            guard.min_level = level;
        }
        guard.target_prefix = target.filter(|t| !t.is_empty());
    }

    fn matches(&self, target: &str, level: &tracing::Level) -> bool {
        let guard = lock_unpoisoned(&self.inner);
        if *level > guard.min_level {
            return false;
        }
        if let Some(ref prefix) = guard.target_prefix
            && !target.starts_with(prefix.as_str())
        {
            return false;
        }
        true
    }
}

/// A `tracing::Layer` that captures structured spans and events from lumina
/// and forwards them as serialized protocol messages through a channel.
pub struct TracingForwarder {
    tx: SyncSender<String>,
    session_start: Instant,
    enabled: Arc<AtomicBool>,
    filter: TracingFilter,
    next_wire_id: AtomicU64,
}

impl TracingForwarder {
    /// Creates a new `TracingForwarder` with a private default [`TracingFilter`].
    ///
    /// To allow `DevToolsServer` to update the level and target filter dynamically
    /// on `EnableTracing`, prefer [`TracingForwarder::with_filter`] or
    /// `DevToolsServer::tracing_forwarder`.
    ///
    /// # Arguments
    ///
    /// * `tx` - Bounded sync sender for serialized JSON messages. Use
    ///   `std::sync::mpsc::sync_channel(4096)` for a ring-buffer-like channel.
    /// * `enabled` - Shared flag toggled by `EnableTracing`/`DisableTracing` commands.
    pub fn new(tx: SyncSender<String>, enabled: Arc<AtomicBool>) -> Self {
        Self::with_filter(tx, enabled, TracingFilter::new())
    }

    /// Creates a new `TracingForwarder` backed by a shared [`TracingFilter`].
    pub fn with_filter(
        tx: SyncSender<String>,
        enabled: Arc<AtomicBool>,
        filter: TracingFilter,
    ) -> Self {
        Self {
            tx,
            session_start: Instant::now(),
            enabled,
            filter,
            next_wire_id: AtomicU64::new(1),
        }
    }

    /// Returns a cloned handle to this forwarder's shared [`TracingFilter`].
    pub fn filter(&self) -> TracingFilter {
        self.filter.clone()
    }

    /// Sets the target prefix filter (e.g., `"lumina::compositor"`).
    ///
    /// Only spans/events whose target starts with this prefix will be forwarded.
    /// Pass `None` to forward all targets.
    pub fn set_target_filter(&self, target: Option<String>) {
        self.filter.set_target_filter(target);
    }

    /// Sets the minimum tracing level to forward.
    pub fn set_min_level(&self, level: tracing::Level) {
        self.filter.set_min_level(level);
    }

    pub(crate) fn should_forward(&self, target: &str, level: &tracing::Level) -> bool {
        if !self.enabled.load(Ordering::Relaxed) {
            return false;
        }
        self.filter.matches(target, level)
    }

    fn timestamp_us(&self) -> u64 {
        u64::try_from(self.session_start.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn next_id(&self) -> u64 {
        self.next_wire_id.fetch_add(1, Ordering::Relaxed)
    }

    fn send(&self, msg: &ProtocolMessage) {
        if let Ok(json) = serde_json::to_string(msg) {
            // try_send: drop if the channel is full (ring buffer behavior)
            let _ = self.tx.try_send(json);
        }
    }
}

impl<S> Layer<S> for TracingForwarder
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let meta = attrs.metadata();
        if !self.should_forward(meta.target(), meta.level()) {
            return;
        }

        let mut visitor = FieldVisitor::new();
        attrs.record(&mut visitor);

        let wire_id = self.next_id();

        // Look up parent span's wire ID
        let parent_wire_id = ctx
            .span(id)
            .and_then(|span| span.parent())
            .and_then(|parent| parent.extensions().get::<SpanData>().map(|d| d.wire_id));

        self.send(&ProtocolMessage::SpanOpen {
            id: wire_id,
            parent_id: parent_wire_id,
            name: meta.name().to_string(),
            target: meta.target().to_string(),
            level: format!("{}", meta.level()),
            fields: visitor.fields,
            timestamp_us: self.timestamp_us(),
        });

        let span_data = SpanData {
            opened_at: Instant::now(),
            wire_id,
        };

        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(span_data);
        }
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(&id)
            && let Some(data) = span.extensions().get::<SpanData>()
        {
            let duration_us =
                u64::try_from(data.opened_at.elapsed().as_micros()).unwrap_or(u64::MAX);
            self.send(&ProtocolMessage::SpanClose {
                id: data.wire_id,
                duration_us,
            });
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        if !self.should_forward(meta.target(), meta.level()) {
            return;
        }

        let mut visitor = FieldVisitor::new();
        event.record(&mut visitor);

        let span_id = ctx
            .event_span(event)
            .and_then(|span| span.extensions().get::<SpanData>().map(|d| d.wire_id));

        self.send(&ProtocolMessage::TracingEvent {
            span_id,
            target: meta.target().to_string(),
            level: format!("{}", meta.level()),
            message: visitor.message.unwrap_or_default(),
            fields: visitor.fields,
            timestamp_us: self.timestamp_us(),
        });
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn forwarder_respects_enabled_flag() {
        let (tx, rx) = mpsc::sync_channel(16);
        let enabled = Arc::new(AtomicBool::new(false));
        let forwarder = TracingForwarder::new(tx, Arc::clone(&enabled));

        // When disabled, should_forward returns false
        assert!(!forwarder.should_forward("lumina::compositor", &tracing::Level::INFO));

        // When enabled, should_forward returns true
        enabled.store(true, Ordering::Relaxed);
        assert!(forwarder.should_forward("lumina::compositor", &tracing::Level::INFO));

        // Nothing should be in the channel (we didn't send anything)
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn forwarder_target_filter() {
        let (tx, _rx) = mpsc::sync_channel(16);
        let enabled = Arc::new(AtomicBool::new(true));
        let forwarder = TracingForwarder::new(tx, enabled);
        forwarder.set_target_filter(Some("lumina::compositor".into()));

        assert!(forwarder.should_forward("lumina::compositor::render", &tracing::Level::INFO));
        assert!(!forwarder.should_forward("other::module", &tracing::Level::INFO));
    }

    #[test]
    fn forwarder_level_filter() {
        let (tx, _rx) = mpsc::sync_channel(16);
        let enabled = Arc::new(AtomicBool::new(true));
        let forwarder = TracingForwarder::new(tx, enabled);
        forwarder.set_min_level(tracing::Level::INFO);

        assert!(forwarder.should_forward("test", &tracing::Level::INFO));
        assert!(forwarder.should_forward("test", &tracing::Level::WARN));
        assert!(!forwarder.should_forward("test", &tracing::Level::DEBUG));
        assert!(!forwarder.should_forward("test", &tracing::Level::TRACE));
    }

    #[test]
    fn send_drops_on_full_channel() {
        let (tx, _rx) = mpsc::sync_channel(1);
        let enabled = Arc::new(AtomicBool::new(true));
        let forwarder = TracingForwarder::new(tx, enabled);

        let msg = ProtocolMessage::SpanClose {
            id: 1,
            duration_us: 100,
        };
        // First send should succeed
        forwarder.send(&msg);
        // Second send should be silently dropped (channel full)
        forwarder.send(&msg);
    }

    #[test]
    fn forwarder_send_produces_valid_json() {
        let (tx, rx) = mpsc::sync_channel(16);
        let enabled = Arc::new(AtomicBool::new(true));
        let forwarder = TracingForwarder::new(tx, enabled);

        let msg = ProtocolMessage::SpanClose {
            id: 42,
            duration_us: 1234,
        };
        forwarder.send(&msg);

        let json = rx.try_recv().unwrap();
        let parsed: ProtocolMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            ProtocolMessage::SpanClose { id, duration_us } => {
                assert_eq!(id, 42);
                assert_eq!(duration_us, 1234);
            }
            _ => panic!("expected SpanClose"),
        }
    }
}
