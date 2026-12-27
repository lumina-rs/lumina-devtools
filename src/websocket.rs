//! WebSocket transport adapter for the inspector protocol.
//!
//! Runs a local WebSocket server that external tools (Lumina Builder,
//! `lumina-mcp`, CLI debuggers) connect to for live inspection.
//!
//! # Architecture
//!
//! The server runs on a background thread and communicates with the main
//! render loop via channels. This avoids blocking the UI thread.
//!
//! ```text
//! Main thread                    Background thread
//! ┌──────────┐   channel        ┌──────────────┐   WebSocket    ┌──────┐
//! │ App loop │ ──snapshot──►    │  WS Server   │ ◄──────────►   │ Tool │
//! │          │ ◄──command───    │              │                │      │
//! └──────────┘                  └──────────────┘                └──────┘
//! ```
//!
//! # Example
//!
//! ```ignore
//! use lumina_devtools::DevToolsServer;
//!
//! // One-call setup: starts server + installs tracing subscriber
//! let mut devtools = DevToolsServer::new(9229);
//! devtools.start_with_tracing().expect("failed to start devtools server");
//!
//! // At the top of each frame, before layout — replay tool-driven input:
//! for input in devtools.drain_input(Some(&mut renderer)) {
//!     match input {
//!         InjectedInput::Window(event) => { /* your winit window_event handler */ }
//!         InjectedInput::Text(event) => { renderer.dispatch_text_input(&mut view_tree, event); }
//!     }
//! }
//!
//! // After rendering (one call per frame):
//! devtools.tick(&view_tree, Some(&mut renderer));
//! ```

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tracing::{debug, error, info, info_span, warn};
use tungstenite::Error as WsError;
use tungstenite::{Message, WebSocket};

use crate::input_replay::{self, InjectedInput};
use crate::protocol::{
    InspectorCommand, ProtocolMessage, SyntheticInput, WindowSummary, WireFrameCapture,
};
use crate::tracing_forwarder::{TracingFilter, TracingForwarder};
use base64::Engine;
use lumina::layout::ViewTree;
use lumina::tools::ContinuityRecorder;

/// Shared slot for the callback that wakes the app's event loop when an
/// inbound command arrives (see [`DevToolsServer::set_wake_hook`]).
type WakeHook = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

/// Errors returned by [`DevToolsServer::start`] and
/// [`DevToolsServer::start_with_tracing`].
#[derive(Debug)]
#[non_exhaustive]
pub enum DevToolsError {
    /// Failed to bind to the specified port.
    BindFailed(std::io::Error),
    /// Failed to spawn a background worker thread.
    ThreadSpawnFailed(std::io::Error),
    /// Failed to install the global tracing subscriber (for example, one is
    /// already installed).
    TracingInitFailed(String),
    /// The server is already running.
    AlreadyRunning,
}

impl std::fmt::Display for DevToolsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BindFailed(e) => write!(f, "failed to bind devtools server: {}", e),
            Self::ThreadSpawnFailed(e) => {
                write!(f, "failed to spawn devtools background thread: {}", e)
            }
            Self::TracingInitFailed(msg) => {
                write!(f, "failed to initialize tracing subscriber: {}", msg)
            }
            Self::AlreadyRunning => write!(f, "devtools server is already running"),
        }
    }
}

impl std::error::Error for DevToolsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BindFailed(e) | Self::ThreadSpawnFailed(e) => Some(e),
            Self::TracingInitFailed(_) | Self::AlreadyRunning => None,
        }
    }
}

/// A WebSocket server that exposes Lumina's inspector API to external tools.
///
/// The server runs on a background thread and communicates with the main
/// render loop via channels. Call [`broadcast_snapshot`](Self::broadcast_snapshot)
/// to push tree state to connected tools, and
/// [`process_commands`](Self::process_commands) to drain inbound commands.
pub struct DevToolsServer {
    port: u16,
    /// Sender for outbound messages (main → WS thread → clients).
    outbound_tx: Option<Sender<String>>,
    /// Receiver for inbound commands (WS thread → main).
    inbound_rx: Option<Receiver<InspectorCommand>>,
    /// Handle to the background server thread.
    server_handle: Option<thread::JoinHandle<()>>,
    /// Shared flag to signal the background thread to stop.
    running: Arc<Mutex<bool>>,
    /// How many tools are connected, kept by the WS thread. A snapshot is
    /// built only while this is nonzero: building one is most of a tick.
    connected_clients: Arc<AtomicUsize>,
    /// Whether frame capture streaming is enabled.
    frame_capture_enabled: Arc<AtomicBool>,
    /// Whether tracing forwarding is enabled.
    tracing_enabled: Arc<AtomicBool>,
    /// Shared level/target filter for any [`TracingForwarder`] attached to this server.
    tracing_filter: TracingFilter,
    /// Called from the WS thread when a command arrives, so an idle app
    /// can wake its event loop and drain the command queue.
    wake_hook: WakeHook,
    /// Input received from tools, waiting for the app to replay it via
    /// [`drain_input`](Self::drain_input).
    pending_input: Mutex<VecDeque<(u64, SyntheticInput)>>,
    /// Inbound commands pulled from `inbound_rx` but not yet processed by
    /// `handle_commands` or `process_commands`.
    pending_inbound: Mutex<VecDeque<InspectorCommand>>,
    /// Sequence numbers handed to the app since the last [`tick`](Self::tick);
    /// acknowledged there, once the frame that dispatched them has rendered.
    replayed_seqs: Mutex<Vec<u64>>,
    /// Inspector commands (`Highlight`, `Select`, `ClearSelection`,
    /// `SetProperty`, `RequestSnapshot`) preserved when [`drain_input`] or
    /// [`tick`] drains the inbound command channel.
    pending_inspector_commands: Mutex<VecDeque<InspectorCommand>>,
    /// App-reported open windows and active devtools target. `None` until the
    /// app calls [`set_windows`](Self::set_windows) (single-window fallback).
    windows: Mutex<Option<WindowRegistry>>,
    /// Queued [`InspectorCommand::SelectWindow`] target IDs awaiting the app's
    /// [`take_pending_window_select`](Self::take_pending_window_select) poll.
    pending_window_selects: Mutex<VecDeque<String>>,
    /// The continuity recording a tool has started, sampled every
    /// [`tick`](Self::tick) until it asks for the report.
    continuity: Mutex<Option<ContinuityRecording>>,
    /// Optional binary flight-recorder handle for `StartTraceCapture`,
    /// `StopTraceCapture`, and `DumpTraceRing`.
    trace_recorder: Mutex<Option<crate::trace::TraceRecorderHandle>>,
}

/// Cached window inventory published by a multi-window app.
struct WindowRegistry {
    windows: Vec<WindowSummary>,
    selected_window_id: Option<String>,
}

/// A continuity recording in progress.
struct ContinuityRecording {
    recorder: ContinuityRecorder,
    /// When the previous sampled frame was presented.
    last_frame: Option<Instant>,
    /// Report after the next sampled frame.
    stop_requested: bool,
}

impl DevToolsServer {
    /// Creates a new devtools server configured for the given port.
    ///
    /// Does not start listening until [`start`](Self::start) is called.
    pub fn new(port: u16) -> Self {
        Self {
            port,
            outbound_tx: None,
            inbound_rx: None,
            server_handle: None,
            running: Arc::new(Mutex::new(false)),
            connected_clients: Arc::new(AtomicUsize::new(0)),
            frame_capture_enabled: Arc::new(AtomicBool::new(false)),
            tracing_enabled: Arc::new(AtomicBool::new(false)),
            tracing_filter: TracingFilter::new(),
            wake_hook: Arc::new(Mutex::new(None)),
            pending_input: Mutex::new(VecDeque::new()),
            pending_inbound: Mutex::new(VecDeque::new()),
            replayed_seqs: Mutex::new(Vec::new()),
            pending_inspector_commands: Mutex::new(VecDeque::new()),
            windows: Mutex::new(None),
            pending_window_selects: Mutex::new(VecDeque::new()),
            continuity: Mutex::new(None),
            trace_recorder: Mutex::new(None),
        }
    }

    /// Publishes the app's open windows and which window is currently targeted
    /// by devtools inspection, input, and screenshots.
    ///
    /// Multi-window apps call this whenever windows open, close, focus, resize,
    /// or retitle, and whenever the active devtools target changes. Once called,
    /// [`InspectorCommand::ListWindows`] is answered automatically from this
    /// list, and [`InspectorCommand::SelectWindow`] requests are queued for
    /// [`take_pending_window_select`](Self::take_pending_window_select).
    ///
    /// Single-window apps do not need to call this: the server automatically
    /// synthesizes a single `"primary"` window from the active renderer.
    pub fn set_windows(&self, windows: Vec<WindowSummary>, selected_window_id: Option<String>) {
        *lock_unpoisoned(&self.windows) = Some(WindowRegistry {
            windows,
            selected_window_id,
        });
    }

    /// Returns the next pending [`InspectorCommand::SelectWindow`] target ID
    /// requested by a connected tool, if any.
    ///
    /// Multi-window apps should poll this in their event loop (before routing
    /// devtools input or rendering a frame), switch their active devtools
    /// target window if valid, and reply via
    /// [`send_window_selected`](Self::send_window_selected) or
    /// [`send_window_select_failed`](Self::send_window_select_failed).
    pub fn take_pending_window_select(&self) -> Option<String> {
        let has_registry = lock_unpoisoned(&self.windows).is_some();
        if has_registry {
            self.drain_inbound_channel();
            let mut list_requests = 0usize;
            let mut extracted_selects = Vec::new();
            {
                let mut inbound = lock_unpoisoned(&self.pending_inbound);
                let mut retained = VecDeque::with_capacity(inbound.len());
                while let Some(cmd) = inbound.pop_front() {
                    match cmd {
                        InspectorCommand::SelectWindow { window_id } => {
                            extracted_selects.push(window_id);
                        }
                        InspectorCommand::ListWindows => {
                            list_requests += 1;
                        }
                        other => retained.push_back(other),
                    }
                }
                *inbound = retained;
            }
            if !extracted_selects.is_empty() {
                lock_unpoisoned(&self.pending_window_selects).extend(extracted_selects);
            }
            for _ in 0..list_requests {
                self.send_window_list(None);
            }
        }
        lock_unpoisoned(&self.pending_window_selects).pop_front()
    }

    /// Acknowledges an [`InspectorCommand::SelectWindow`] request by
    /// broadcasting [`ProtocolMessage::WindowSelected`] and updating the
    /// cached selected window ID.
    pub fn send_window_selected(&self, window_id: impl Into<String>) {
        let window_id = window_id.into();
        if let Some(reg) = lock_unpoisoned(&self.windows).as_mut() {
            reg.selected_window_id = Some(window_id.clone());
        }
        self.send_message(&ProtocolMessage::WindowSelected { window_id });
    }

    /// Rejects an [`InspectorCommand::SelectWindow`] request by broadcasting
    /// [`ProtocolMessage::WindowSelectFailed`] with a human-readable reason.
    pub fn send_window_select_failed(
        &self,
        window_id: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.send_message(&ProtocolMessage::WindowSelectFailed {
            window_id: window_id.into(),
            reason: reason.into(),
        });
    }

    /// Attaches an external [`TraceRecorderHandle`](crate::trace::TraceRecorderHandle)
    /// so remote tools can arm, stop, and dump the app's binary flight recorder.
    pub fn set_trace_recorder(&self, recorder: crate::trace::TraceRecorderHandle) {
        *lock_unpoisoned(&self.trace_recorder) = Some(recorder);
    }

    /// Returns a cloned handle to the attached trace flight recorder, if any.
    #[must_use]
    pub fn trace_recorder(&self) -> Option<crate::trace::TraceRecorderHandle> {
        lock_unpoisoned(&self.trace_recorder).clone()
    }

    /// Sets a hook invoked whenever a command arrives from a connected tool.
    ///
    /// Apps that idle their event loop (`ControlFlow::Wait`) only drain
    /// devtools commands when a frame runs. Registering a hook that calls
    /// `window.request_redraw()` lets inbound commands wake the loop so
    /// they are processed promptly instead of waiting for the next event.
    ///
    /// The hook is called from the WebSocket thread, so it must be `Send`
    /// and cheap; `request_redraw` is both. May be set before or after
    /// [`start`](Self::start).
    pub fn set_wake_hook(&self, hook: impl Fn() + Send + 'static) {
        *lock_unpoisoned(&self.wake_hook) = Some(Box::new(hook));
    }

    /// Starts the WebSocket server on a background thread.
    ///
    /// Binds to `127.0.0.1:{port}` and begins accepting connections.
    /// Returns an error if the port is already in use or the server
    /// is already running.
    pub fn start(&mut self) -> Result<(), DevToolsError> {
        if *lock_unpoisoned(&self.running) {
            return Err(DevToolsError::AlreadyRunning);
        }

        let listener =
            TcpListener::bind(("127.0.0.1", self.port)).map_err(DevToolsError::BindFailed)?;
        listener
            .set_nonblocking(true)
            .map_err(DevToolsError::BindFailed)?;
        // Port 0 asks the OS for a free one; report the one it gave.
        self.port = listener
            .local_addr()
            .map_err(DevToolsError::BindFailed)?
            .port();

        let (outbound_tx, outbound_rx) = mpsc::channel::<String>();
        let (inbound_tx, inbound_rx) = mpsc::channel::<InspectorCommand>();

        self.outbound_tx = Some(outbound_tx);
        self.inbound_rx = Some(inbound_rx);

        *lock_unpoisoned(&self.running) = true;
        let running = Arc::clone(&self.running);
        let connected = Arc::clone(&self.connected_clients);
        let wake_hook = Arc::clone(&self.wake_hook);
        let port = self.port;

        let handle = match thread::Builder::new()
            .name("lumina-devtools-ws".into())
            .spawn(move || {
                let _span = info_span!("devtools_ws_server", port = port).entered();
                info!("DevTools server listening on ws://127.0.0.1:{}", port);
                server_loop(
                    listener,
                    outbound_rx,
                    inbound_tx,
                    running,
                    connected,
                    wake_hook,
                );
                info!("DevTools server stopped");
            }) {
            Ok(handle) => handle,
            Err(e) => {
                *lock_unpoisoned(&self.running) = false;
                self.outbound_tx = None;
                self.inbound_rx = None;
                return Err(DevToolsError::ThreadSpawnFailed(e));
            }
        };

        self.server_handle = Some(handle);
        Ok(())
    }

    /// Starts the server and installs a tracing subscriber with the
    /// [`TracingForwarder`] layer.
    ///
    /// This is the recommended one-call setup. It:
    /// 1. Starts the WebSocket server
    /// 2. Creates a `TracingForwarder` layer connected to the server's channel,
    ///    enabled flag, and runtime [`TracingFilter`]
    /// 3. Installs a global `tracing` subscriber with the forwarder and
    ///    a `fmt` layer filtered by `RUST_LOG` (default: `info`)
    ///
    /// Returns [`DevToolsError::TracingInitFailed`] if a global subscriber is
    /// already installed (and stops the server before returning).
    ///
    /// [`TracingForwarder`]: crate::TracingForwarder
    pub fn start_with_tracing(&mut self) -> Result<(), DevToolsError> {
        self.start_with_trace_config(crate::trace::TraceRingConfig {
            start_armed: false,
            ..crate::trace::TraceRingConfig::default()
        })
    }

    /// Like [`start_with_tracing`](Self::start_with_tracing), using a custom
    /// [`TraceRingConfig`](crate::trace::TraceRingConfig) for the built-in
    /// flight recorder.
    ///
    /// If a recorder was already attached via
    /// [`set_trace_recorder`](Self::set_trace_recorder) (bring-your-own
    /// `tracing_subscriber`), this starts the WebSocket server without
    /// re-initializing the global tracing subscriber.
    pub fn start_with_trace_config(
        &mut self,
        ring_config: crate::trace::TraceRingConfig,
    ) -> Result<(), DevToolsError> {
        if self.trace_recorder().is_some() {
            self.start()?;
            info!("DevTools server started on ws://127.0.0.1:{}", self.port);
            return Ok(());
        }
        self.start()?;

        let trace_tx = match self.try_tracing_sync_sender(4096) {
            Ok(tx) => tx,
            Err(e) => {
                self.stop();
                return Err(DevToolsError::ThreadSpawnFailed(e));
            }
        };
        let forwarder = TracingForwarder::with_filter(
            trace_tx,
            self.tracing_enabled_flag(),
            self.tracing_filter(),
        );
        let (ring_layer, ring_handle) = crate::trace::TraceRingLayer::new(ring_config);

        use tracing_subscriber::Layer;
        use tracing_subscriber::layer::SubscriberExt;
        use tracing_subscriber::util::SubscriberInitExt;
        let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

        if let Err(e) = tracing_subscriber::registry()
            .with(forwarder)
            .with(ring_layer)
            .with(tracing_subscriber::fmt::layer().with_filter(env_filter))
            .try_init()
        {
            self.stop();
            return Err(DevToolsError::TracingInitFailed(e.to_string()));
        }
        self.set_trace_recorder(ring_handle);

        info!("DevTools server started on ws://127.0.0.1:{}", self.port);
        Ok(())
    }

    /// Per-frame update: broadcasts the widget tree and handles all commands.
    ///
    /// Call this once per frame after rendering. It:
    /// 1. Publishes a screenshot if the frame just rendered captured one
    /// 2. Broadcasts a snapshot of `view_tree` (including overlays) to
    ///    clients, if any are connected
    /// 3. Drains inbound commands and handles internal ones (frame capture,
    ///    tracing toggles, debug overlay, screenshot requests)
    /// 4. Samples the frame into a continuity recording, if a tool started
    ///    one, and reports it if the tool has asked
    /// 5. Acknowledges input the app replayed this frame
    ///
    /// The `renderer` is needed for debug overlay changes, window queries,
    /// and screenshots. Pass `None` if you don't have a renderer reference
    /// available.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // In RedrawRequested, after rendering:
    /// devtools.tick(&view_tree, Some(&mut renderer));
    /// ```
    pub fn tick(&self, view_tree: &ViewTree, mut renderer: Option<&mut lumina::Renderer>) {
        self.publish_screenshot(renderer.as_deref_mut());
        let focused_id = renderer
            .as_deref()
            .and_then(|r| view_tree.accessibility_focus(r.interaction_state()))
            .map(|id| id.0);
        self.broadcast_snapshot_with_focus(view_tree, focused_id);
        self.handle_commands(renderer);
        if let Some(recorder) = self.trace_recorder()
            && recorder.is_armed()
        {
            recorder.record_wireframe(view_tree);
        }
        self.record_continuity(view_tree);
        self.ack_replayed_input();
    }

    /// Samples the frame just rendered into the running continuity
    /// recording. Runs after commands are handled, so a start handled this
    /// frame takes this frame as its baseline and a stop includes it.
    fn record_continuity(&self, view_tree: &ViewTree) {
        let mut slot = lock_unpoisoned(&self.continuity);
        let Some(recording) = slot.as_mut() else {
            return;
        };
        let now = Instant::now();
        let dt = recording
            .last_frame
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        recording.last_frame = Some(now);
        let is_baseline = recording.recorder.is_empty();
        recording.recorder.push(dt, view_tree.painted_regions());

        if is_baseline {
            self.send_message(&ProtocolMessage::ContinuityRecordingStarted);
        }
        if recording.stop_requested
            && let Some(recording) = slot.take()
        {
            self.send_message(&ProtocolMessage::ContinuityReport {
                report: recording.recorder.finish(),
            });
        }
    }

    fn publish_trace_dump(&self, recorder: &crate::trace::TraceRecorderHandle) {
        let capture = recorder.freeze_capture();
        let frames = u64::try_from(capture.frames.len()).unwrap_or(u64::MAX);
        let dropped_records = capture.metadata.dropped_records;
        let bytes = capture.encode_bytes();
        let trace_base64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        self.send_message(&ProtocolMessage::TraceDump {
            trace_base64,
            frames,
            dropped_records,
        });
    }

    /// Returns input tools have asked the app to replay, ready to dispatch.
    ///
    /// Call this at the top of each frame, before layout, and dispatch
    /// every event: [`InjectedInput::Window`] through the same
    /// `window_event` handler that receives real winit events,
    /// [`InjectedInput::Text`] through `Renderer::dispatch_text_input`.
    /// Pending commands are handled first so input that just arrived is
    /// replayed in this frame rather than the next; each replayed request
    /// is acknowledged to the tool by the following [`tick`](Self::tick).
    ///
    /// The renderer supplies the scale factor that converts the wire's
    /// logical positions into winit's physical pixels; without one,
    /// positions are taken as physical.
    pub fn drain_input(&self, mut renderer: Option<&mut lumina::Renderer>) -> Vec<InjectedInput> {
        self.handle_commands(renderer.as_deref_mut());
        let scale_factor = renderer
            .as_deref()
            .map(|r| f64::from(r.scale_factor()))
            .unwrap_or(1.0);

        let queued: Vec<_> = lock_unpoisoned(&self.pending_input).drain(..).collect();
        let mut events = Vec::new();
        for (seq, input) in queued {
            match input_replay::expand(&input, scale_factor) {
                Ok(expanded) => {
                    events.extend(expanded);
                    lock_unpoisoned(&self.replayed_seqs).push(seq);
                }
                Err(reason) => self.send_message(&ProtocolMessage::InputAck {
                    seq,
                    error: Some(reason),
                }),
            }
        }
        events
    }

    /// Sends a frame captured by the renderer since the last call, if any.
    fn publish_screenshot(&self, renderer: Option<&mut lumina::Renderer>) {
        let Some(result) = renderer.and_then(|r| r.take_screenshot()) else {
            return;
        };
        let message = match result.and_then(|shot| shot.to_png().map(|png| (shot, png))) {
            Ok((shot, png)) => ProtocolMessage::Screenshot {
                width: shot.width,
                height: shot.height,
                png_base64: base64::engine::general_purpose::STANDARD.encode(png),
            },
            Err(e) => ProtocolMessage::ScreenshotFailed {
                reason: e.to_string(),
            },
        };
        self.send_message(&message);
    }

    fn ack_replayed_input(&self) {
        let seqs: Vec<u64> = lock_unpoisoned(&self.replayed_seqs).drain(..).collect();
        for seq in seqs {
            self.send_message(&ProtocolMessage::InputAck { seq, error: None });
        }
    }

    /// Serializes and queues one message for every connected client.
    fn send_message(&self, message: &ProtocolMessage) {
        let Some(tx) = &self.outbound_tx else { return };
        match serde_json::to_string(message) {
            Ok(json) => {
                let _ = tx.send(json);
            }
            Err(e) => warn!("Failed to serialize devtools message: {}", e),
        }
    }

    fn send_window_list(&self, renderer: Option<&lumina::Renderer>) {
        let (windows, selected_window_id) = match lock_unpoisoned(&self.windows).as_ref() {
            Some(reg) => (reg.windows.clone(), reg.selected_window_id.clone()),
            None => (
                vec![crate::protocol::synthesize_primary_window(renderer)],
                Some("primary".to_string()),
            ),
        };
        self.send_message(&ProtocolMessage::WindowList {
            windows,
            selected_window_id,
        });
    }

    /// Pulls any newly arrived commands from `inbound_rx` into `pending_inbound`.
    fn drain_inbound_channel(&self) {
        let Some(rx) = &self.inbound_rx else { return };

        let mut incoming = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(cmd) => incoming.push(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    warn!("DevTools command channel disconnected");
                    break;
                }
            }
        }
        if !incoming.is_empty() {
            lock_unpoisoned(&self.pending_inbound).extend(incoming);
        }
    }

    /// Drains and handles all pending commands internally.
    ///
    /// Transport/server commands (frame capture, tracing, debug overlay,
    /// resize, input injection, screenshots, continuity, multi-window queries)
    /// are handled automatically. Inspector commands (`Highlight`, `Select`,
    /// `ClearSelection`, `SetProperty`, `RequestSnapshot`) are queued so the
    /// app can consume them via [`drain_inspector_commands`](Self::drain_inspector_commands)
    /// or [`process_commands`](Self::process_commands) without losing them.
    fn handle_commands(&self, mut renderer: Option<&mut lumina::Renderer>) {
        self.drain_inbound_channel();
        let cmds: Vec<InspectorCommand> =
            lock_unpoisoned(&self.pending_inbound).drain(..).collect();
        for cmd in cmds {
            self.handle_command(cmd, &mut renderer);
        }
    }

    fn handle_command(&self, cmd: InspectorCommand, renderer: &mut Option<&mut lumina::Renderer>) {
        match cmd {
            InspectorCommand::EnableFrameCapture => self.enable_frame_capture(),
            InspectorCommand::DisableFrameCapture => self.disable_frame_capture(),
            InspectorCommand::EnableTracing { level, target } => {
                let parsed_level = match level.parse::<tracing::Level>() {
                    Ok(lvl) => Some(lvl),
                    Err(_) => {
                        warn!(
                            "Unrecognized tracing level {:?}; keeping {}",
                            level,
                            self.tracing_filter.min_level()
                        );
                        None
                    }
                };
                self.tracing_filter.configure(parsed_level, target);
                self.enable_tracing();
            }
            InspectorCommand::DisableTracing => self.disable_tracing(),
            InspectorCommand::SetDebugOverlay { mode } => {
                #[cfg(feature = "debug-overlay")]
                if let Some(r) = renderer {
                    r.compositor_mut().set_debug_overlay(mode.into());
                }
                #[cfg(not(feature = "debug-overlay"))]
                {
                    let _ = (mode, renderer);
                    warn!("SetDebugOverlay requires the debug-overlay feature");
                }
            }
            InspectorCommand::RequestWindowInfo => {
                if let Some(r) = renderer
                    && let Some(info) = r.window_content_origin()
                {
                    self.send_message(&ProtocolMessage::WindowInfo {
                        content_x: info.0,
                        content_y: info.1,
                        content_width: info.2,
                        content_height: info.3,
                        scale_factor: info.4,
                    });
                }
            }
            InspectorCommand::Resize { width, height } => {
                if let Some(r) = renderer
                    && !r.request_inner_size(width, height)
                {
                    warn!("Resize request rejected: {width}x{height}");
                }
            }
            InspectorCommand::InjectInput { seq, input } => {
                lock_unpoisoned(&self.pending_input).push_back((seq, input));
            }
            InspectorCommand::CaptureScreenshot => match renderer {
                Some(r) => r.request_screenshot(),
                None => self.send_message(&ProtocolMessage::ScreenshotFailed {
                    reason: "app gave the devtools server no renderer".into(),
                }),
            },
            InspectorCommand::StartContinuityRecording => {
                *lock_unpoisoned(&self.continuity) = Some(ContinuityRecording {
                    recorder: ContinuityRecorder::new(),
                    last_frame: None,
                    stop_requested: false,
                });
            }
            InspectorCommand::StopContinuityRecording => {
                match lock_unpoisoned(&self.continuity).as_mut() {
                    Some(recording) => recording.stop_requested = true,
                    None => self.send_message(&ProtocolMessage::ContinuityFailed {
                        reason: "no continuity recording is running".into(),
                    }),
                }
            }
            InspectorCommand::StartTraceCapture => match self.trace_recorder() {
                Some(recorder) => {
                    recorder.clear();
                    recorder.set_armed(true);
                    self.send_message(&ProtocolMessage::TraceCaptureStarted);
                }
                None => self.send_message(&ProtocolMessage::TraceDumpFailed {
                    reason: "no trace flight recorder is attached".into(),
                }),
            },
            InspectorCommand::StopTraceCapture => match self.trace_recorder() {
                Some(recorder) => {
                    recorder.set_armed(false);
                    self.publish_trace_dump(&recorder);
                }
                None => self.send_message(&ProtocolMessage::TraceDumpFailed {
                    reason: "no trace flight recorder is attached".into(),
                }),
            },
            InspectorCommand::DumpTraceRing => match self.trace_recorder() {
                Some(recorder) => self.publish_trace_dump(&recorder),
                None => self.send_message(&ProtocolMessage::TraceDumpFailed {
                    reason: "no trace flight recorder is attached".into(),
                }),
            },
            InspectorCommand::ListWindows => {
                self.send_window_list(renderer.as_deref());
            }
            InspectorCommand::SelectWindow { window_id } => {
                let has_registry = lock_unpoisoned(&self.windows).is_some();
                if has_registry {
                    lock_unpoisoned(&self.pending_window_selects).push_back(window_id);
                } else if window_id == "primary" {
                    self.send_message(&ProtocolMessage::WindowSelected { window_id });
                } else {
                    self.send_message(&ProtocolMessage::WindowSelectFailed {
                        reason: format!(
                            "unknown window \"{window_id}\" (single-window app only has \"primary\")"
                        ),
                        window_id,
                    });
                }
            }
            InspectorCommand::Highlight { .. }
            | InspectorCommand::Select { .. }
            | InspectorCommand::ClearSelection
            | InspectorCommand::RequestNodeStyle { .. }
            | InspectorCommand::SetProperty { .. }
            | InspectorCommand::ClearProperty { .. }
            | InspectorCommand::ClearAllProperties
            | InspectorCommand::RequestSnapshot => {
                lock_unpoisoned(&self.pending_inspector_commands).push_back(cmd);
            }
        }
    }

    /// Drains queued inspector commands (`Highlight`, `Select`,
    /// `ClearSelection`, `RequestNodeStyle`, `SetProperty`, `ClearProperty`,
    /// `ClearAllProperties`, `RequestSnapshot`) received since the last call.
    ///
    /// Call this after [`drain_input`](Self::drain_input) or [`tick`](Self::tick),
    /// which drain the inbound channel and preserve inspector commands here
    /// rather than dropping them.
    pub fn drain_inspector_commands(&self) -> Vec<InspectorCommand> {
        lock_unpoisoned(&self.pending_inspector_commands)
            .drain(..)
            .collect()
    }

    /// Returns the number of currently connected WebSocket clients.
    pub fn connected_clients(&self) -> usize {
        self.connected_clients.load(Ordering::Relaxed)
    }

    /// Broadcasts an element selection change (from the app's in-process
    /// inspector) to all connected tools.
    ///
    /// Does nothing while no client is connected.
    pub fn broadcast_selection(&self, id: Option<u64>) {
        if self.connected_clients.load(Ordering::Relaxed) == 0 {
            return;
        }
        self.send_message(&ProtocolMessage::SelectionChanged { id });
    }

    /// Broadcasts the editable style snapshot for `id` (or
    /// [`ProtocolMessage::NodeStyleNotFound`] if `id` is not in `view_tree`)
    /// to all connected tools.
    ///
    /// Does nothing while no client is connected.
    pub fn send_node_style(&self, view_tree: &ViewTree, id: u64) {
        if self.connected_clients.load(Ordering::Relaxed) == 0 {
            return;
        }
        match view_tree.live_style_snapshot(lumina::ViewId(id)) {
            Some(style) => self.send_message(&ProtocolMessage::NodeStyle { style }),
            None => self.send_message(&ProtocolMessage::NodeStyleNotFound { id }),
        }
    }

    /// Returns the port this server listens on: the one it was created with,
    /// or, for port 0, the one the OS assigned once [`start`](Self::start)
    /// has bound it.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns `true` if the server is currently running.
    pub fn is_running(&self) -> bool {
        *lock_unpoisoned(&self.running)
    }

    /// Serializes the current widget tree and broadcasts it to all connected clients.
    ///
    /// Takes a snapshot from the `ViewTree`, converts it to the wire protocol
    /// format, and sends it to the background thread for distribution. This
    /// call does not block on network I/O. With no client connected it does
    /// nothing; a tool that connects wakes the app, and the next frame's
    /// snapshot reaches it.
    pub fn broadcast_snapshot(&self, view_tree: &ViewTree) {
        self.broadcast_snapshot_with_focus(view_tree, None);
    }

    fn broadcast_snapshot_with_focus(&self, view_tree: &ViewTree, focused_id: Option<u64>) {
        let Some(tx) = &self.outbound_tx else { return };
        if self.connected_clients.load(Ordering::Relaxed) == 0 {
            return;
        }

        let snapshot = crate::protocol::snapshot_with_overlays(view_tree, focused_id);
        let msg = ProtocolMessage::Snapshot { root: snapshot };

        match serde_json::to_string(&msg) {
            Ok(json) => {
                let _ = tx.send(json);
            }
            Err(e) => {
                warn!("Failed to serialize snapshot: {}", e);
            }
        }
    }

    /// Drains all pending commands from connected tools and passes each
    /// to the callback.
    ///
    /// Also drains any inspector commands previously preserved by
    /// [`drain_input`](Self::drain_input) or [`tick`](Self::tick).
    /// Call this once per frame in your render/event loop.
    pub fn process_commands(&self, mut callback: impl FnMut(InspectorCommand)) {
        for cmd in self.drain_inspector_commands() {
            callback(cmd);
        }

        self.drain_inbound_channel();
        let cmds: Vec<InspectorCommand> =
            lock_unpoisoned(&self.pending_inbound).drain(..).collect();
        for cmd in cmds {
            callback(cmd);
        }
    }

    /// Broadcasts a frame capture to all connected clients.
    ///
    /// Only sends if frame capture streaming has been enabled (via the
    /// `EnableFrameCapture` command).
    pub fn broadcast_frame_capture(&self, capture: &lumina::FrameCapture) {
        self.broadcast_frame_capture_with_profile(capture, None);
    }

    /// Broadcasts a frame capture with its accompanying CPU/damage/cache
    /// [`lumina::FrameProfile`] to all connected clients.
    ///
    /// Only sends if frame capture streaming has been enabled (via the
    /// `EnableFrameCapture` command).
    pub fn broadcast_frame_capture_with_profile(
        &self,
        capture: &lumina::FrameCapture,
        profile: Option<&lumina::FrameProfile>,
    ) {
        if !self.frame_capture_enabled.load(Ordering::Relaxed) {
            return;
        }
        let Some(tx) = &self.outbound_tx else { return };

        let wire = WireFrameCapture::from_capture_and_profile(capture.clone(), profile);
        let msg = ProtocolMessage::FrameCapture(wire);
        match serde_json::to_string(&msg) {
            Ok(json) => {
                let _ = tx.send(json);
            }
            Err(e) => {
                warn!("Failed to serialize frame capture: {}", e);
            }
        }
    }

    /// Enables frame capture streaming to connected clients.
    pub fn enable_frame_capture(&self) {
        self.frame_capture_enabled.store(true, Ordering::Relaxed);
    }

    /// Disables frame capture streaming.
    pub fn disable_frame_capture(&self) {
        self.frame_capture_enabled.store(false, Ordering::Relaxed);
    }

    /// Returns whether frame capture streaming is currently enabled.
    pub fn frame_capture_enabled(&self) -> bool {
        self.frame_capture_enabled.load(Ordering::Relaxed)
    }

    /// Returns a bounded `SyncSender` suitable for [`TracingForwarder::new()`]
    /// or [`TracingForwarder::with_filter()`].
    ///
    /// Creates a bounded `sync_channel(capacity)` and spawns a lightweight
    /// bridge thread that drains it into the main outbound channel. This
    /// preserves ring-buffer back-pressure: when the bounded channel is full,
    /// `TracingForwarder` drops the oldest entry via `try_send`, so the
    /// render loop is never blocked.
    ///
    /// Returns `None` if the server hasn't been started yet.
    ///
    /// [`TracingForwarder::new()`]: crate::TracingForwarder::new
    /// [`TracingForwarder::with_filter()`]: crate::TracingForwarder::with_filter
    pub fn tracing_sync_sender(&self, capacity: usize) -> Option<mpsc::SyncSender<String>> {
        match self.try_tracing_sync_sender(capacity) {
            Ok(tx) => Some(tx),
            Err(e) => {
                warn!("Failed to spawn trace bridge thread: {e}");
                None
            }
        }
    }

    /// Creates a [`TracingForwarder`] wired to this server's bounded trace
    /// channel, enabled flag, and shared [`TracingFilter`].
    ///
    /// Returns `None` if the server has not been started yet or the bridge
    /// thread could not be spawned.
    pub fn tracing_forwarder(&self, capacity: usize) -> Option<TracingForwarder> {
        let tx = self.tracing_sync_sender(capacity)?;
        Some(TracingForwarder::with_filter(
            tx,
            self.tracing_enabled_flag(),
            self.tracing_filter(),
        ))
    }

    fn try_tracing_sync_sender(
        &self,
        capacity: usize,
    ) -> std::io::Result<mpsc::SyncSender<String>> {
        let Some(outbound) = self.outbound_tx.clone() else {
            return Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "devtools server is not running",
            ));
        };
        let (sync_tx, sync_rx) = mpsc::sync_channel::<String>(capacity);

        thread::Builder::new()
            .name("lumina-devtools-trace-bridge".into())
            .spawn(move || {
                while let Ok(msg) = sync_rx.recv() {
                    if outbound.send(msg).is_err() {
                        break;
                    }
                }
            })?;

        Ok(sync_tx)
    }

    /// Enables tracing data forwarding to connected clients.
    pub fn enable_tracing(&self) {
        self.tracing_enabled.store(true, Ordering::Relaxed);
    }

    /// Disables tracing data forwarding.
    pub fn disable_tracing(&self) {
        self.tracing_enabled.store(false, Ordering::Relaxed);
    }

    /// Returns whether tracing forwarding is currently enabled.
    pub fn tracing_enabled(&self) -> bool {
        self.tracing_enabled.load(Ordering::Relaxed)
    }

    /// Returns a shared reference to the tracing-enabled flag, suitable
    /// for passing to a `TracingForwarder` layer.
    pub fn tracing_enabled_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.tracing_enabled)
    }

    /// Returns a shared handle to the server's runtime [`TracingFilter`],
    /// updated whenever an [`InspectorCommand::EnableTracing`] command is
    /// handled.
    pub fn tracing_filter(&self) -> TracingFilter {
        self.tracing_filter.clone()
    }

    /// Stops the server and joins the background thread.
    pub fn stop(&mut self) {
        *lock_unpoisoned(&self.running) = false;
        // Drop the outbound sender to unblock the background thread
        self.outbound_tx.take();
        self.inbound_rx.take();

        if let Some(handle) = self.server_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DevToolsServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Background thread: accepts WebSocket connections, broadcasts outbound
/// messages, and forwards inbound commands to the main thread.
fn server_loop(
    listener: TcpListener,
    outbound_rx: Receiver<String>,
    inbound_tx: Sender<InspectorCommand>,
    running: Arc<Mutex<bool>>,
    connected: Arc<AtomicUsize>,
    wake_hook: WakeHook,
) {
    let mut clients: Vec<WebSocket<TcpStream>> = Vec::new();
    let mut last_snapshot: Option<String> = None;

    loop {
        if !*lock_unpoisoned(&running) {
            break;
        }

        // 1. Accept new connections (non-blocking). The app builds no
        // snapshot while nobody is connected, so a newcomer wakes it: an
        // idle app would otherwise send nothing until its next event.
        let before = clients.len();
        accept_new_clients(&listener, &mut clients, &last_snapshot);
        connected.store(clients.len(), Ordering::Relaxed);
        if clients.len() > before
            && let Some(hook) = lock_unpoisoned(&wake_hook).as_ref()
        {
            hook();
        }

        // 2. Drain outbound channel, broadcast to all clients
        while let Ok(json) = outbound_rx.try_recv() {
            // Track the latest snapshot for new clients; invalidate it when the
            // active target window changes so newcomers do not see a stale tree.
            if json.contains("\"type\":\"Snapshot\"") {
                last_snapshot = Some(json.clone());
            } else if json.contains("\"type\":\"WindowSelected\"") {
                last_snapshot = None;
            }
            broadcast(&mut clients, &json);
        }

        // 3. Send what a full socket buffer held back last time
        flush_clients(&mut clients);

        // 4. Read inbound messages from clients
        read_client_messages(&mut clients, &inbound_tx, &wake_hook);

        // Snapshots stop while nobody is connected, so the last one goes
        // stale: a newcomer waits for a fresh one instead of starting from it.
        // Waking an idle app when the last client drops lets it clear any
        // remote highlight overlay without waiting for the next OS event.
        let had_clients = connected.swap(clients.len(), Ordering::Relaxed) > 0;
        if clients.is_empty() {
            last_snapshot = None;
            if had_clients && let Some(hook) = lock_unpoisoned(&wake_hook).as_ref() {
                hook();
            }
        }

        // Brief sleep to avoid busy-spinning
        thread::sleep(Duration::from_millis(2));
    }

    // Close all client connections gracefully
    for mut ws in clients {
        let _ = ws.close(None);
        // Flush the close frame
        let _ = ws.flush();
    }
}

/// Accepts new TCP connections and upgrades them to WebSocket.
fn accept_new_clients(
    listener: &TcpListener,
    clients: &mut Vec<WebSocket<TcpStream>>,
    last_snapshot: &Option<String>,
) {
    loop {
        match listener.accept() {
            Ok((stream, addr)) => {
                debug!("New connection from {}", addr);

                // Handshake requires blocking I/O
                if stream.set_nonblocking(false).is_err() {
                    warn!("Failed to set stream blocking for handshake");
                    continue;
                }

                match tungstenite::accept(stream) {
                    Ok(mut ws) => {
                        // Send the last snapshot so the new client starts with current state
                        if let Some(snapshot_json) = last_snapshot {
                            let _ = ws.send(Message::Text(snapshot_json.clone().into()));
                        }

                        // Switch to non-blocking for the polling loop
                        if ws.get_ref().set_nonblocking(true).is_err() {
                            warn!("Failed to set stream non-blocking after handshake");
                            continue;
                        }

                        info!("DevTools client connected: {}", addr);
                        clients.push(ws);
                    }
                    Err(e) => {
                        warn!("WebSocket handshake failed: {}", e);
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) => {
                error!("Accept error: {}", e);
                break;
            }
        }
    }
}

/// Sends a JSON message to all connected clients, removing disconnected ones.
fn broadcast<S: Read + Write>(clients: &mut Vec<WebSocket<S>>, json: &str) {
    clients.retain_mut(|ws| keep_after_write(ws.send(Message::Text(json.to_owned().into()))));
}

/// Flushes every client's write buffer, removing disconnected ones.
fn flush_clients<S: Read + Write>(clients: &mut Vec<WebSocket<S>>) {
    clients.retain_mut(|ws| keep_after_write(ws.flush()));
}

/// Whether a client survives the outcome of a write.
///
/// The streams are non-blocking, so a full socket buffer answers
/// `WouldBlock`. The message is not lost: tungstenite keeps it in its write
/// buffer, and [`flush_clients`] sends it once the socket drains. Dropping
/// the client there cut every tool off whenever a large snapshot met a
/// client that had not read the last one yet.
fn keep_after_write(result: Result<(), WsError>) -> bool {
    match result {
        Ok(()) => true,
        Err(WsError::Io(e)) if e.kind() == ErrorKind::WouldBlock => true,
        Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
            info!("Client disconnected during broadcast");
            false
        }
        Err(WsError::Io(e)) if e.kind() == ErrorKind::BrokenPipe => {
            info!("Client disconnected (broken pipe)");
            false
        }
        Err(e) => {
            warn!("Broadcast error: {}", e);
            false
        }
    }
}

/// Reads messages from all clients, forwarding commands to the main thread.
fn read_client_messages(
    clients: &mut Vec<WebSocket<TcpStream>>,
    inbound_tx: &Sender<InspectorCommand>,
    wake_hook: &WakeHook,
) {
    let mut disconnected = Vec::new();
    let mut received_command = false;

    for (i, ws) in clients.iter_mut().enumerate() {
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => match serde_json::from_str::<ProtocolMessage>(&text) {
                    Ok(ProtocolMessage::Command(cmd)) => {
                        debug!("Received command: {:?}", cmd);
                        let _ = inbound_tx.send(cmd);
                        received_command = true;
                    }
                    Ok(_) => {
                        debug!("Ignoring non-command message from client");
                    }
                    Err(e) => {
                        warn!("Failed to parse message: {}", e);
                    }
                },
                Ok(Message::Close(_)) => {
                    info!("Client sent close frame");
                    disconnected.push(i);
                    break;
                }
                Ok(Message::Ping(data)) => {
                    let _ = ws.send(Message::Pong(data));
                }
                Ok(_) => {} // ignore binary, pong, etc.
                Err(WsError::Io(ref e)) if e.kind() == ErrorKind::WouldBlock => break,
                Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
                    disconnected.push(i);
                    break;
                }
                Err(e) => {
                    warn!("Read error: {}", e);
                    disconnected.push(i);
                    break;
                }
            }
        }
    }

    // Remove disconnected clients in reverse order to preserve indices
    for i in disconnected.into_iter().rev() {
        info!("Removing disconnected client");
        clients.swap_remove(i);
    }

    // Wake the app's event loop so an idle app drains the queue promptly.
    if received_command && let Some(hook) = lock_unpoisoned(wake_hook).as_ref() {
        hook();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::WidgetSnapshot;

    fn inject(server: &DevToolsServer, seq: u64, input: SyntheticInput) {
        server.handle_command(InspectorCommand::InjectInput { seq, input }, &mut None);
    }

    #[test]
    fn drain_input_expands_queued_input_in_order_and_records_acks() {
        let server = DevToolsServer::new(0);
        inject(&server, 1, SyntheticInput::PointerMove { x: 1.0, y: 2.0 });
        inject(&server, 2, SyntheticInput::Text { text: "ab".into() });

        let events = server.drain_input(None);
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0], InjectedInput::Window(_)));
        assert!(matches!(events[1], InjectedInput::Text(_)));
        assert!(matches!(events[2], InjectedInput::Text(_)));
        assert_eq!(*server.replayed_seqs.lock().unwrap(), vec![1, 2]);
        assert!(server.pending_input.lock().unwrap().is_empty());

        server.ack_replayed_input();
        assert!(server.replayed_seqs.lock().unwrap().is_empty());
    }

    #[test]
    fn drain_input_rejects_bad_input_without_acking_it_as_replayed() {
        let server = DevToolsServer::new(0);
        inject(
            &server,
            9,
            SyntheticInput::KeyPress {
                key: "no-such-key".into(),
                modifiers: Vec::new(),
            },
        );
        assert!(server.drain_input(None).is_empty());
        assert!(server.replayed_seqs.lock().unwrap().is_empty());
    }

    /// A server that is not listening, with its outbound messages captured.
    fn capturing_server() -> (DevToolsServer, Receiver<String>) {
        let mut server = DevToolsServer::new(0);
        let (tx, rx) = mpsc::channel();
        server.outbound_tx = Some(tx);
        (server, rx)
    }

    fn sent(rx: &Receiver<String>) -> Vec<ProtocolMessage> {
        rx.try_iter()
            .map(|json| serde_json::from_str(&json).expect("well-formed message"))
            .collect()
    }

    fn laid_out_tree() -> ViewTree {
        let root = lumina::View::new()
            .key("root")
            .style(lumina::Style::new().width(200.0).height(100.0));
        let mut tree = ViewTree::new(root).expect("tree");
        tree.compute_layout(200.0, 100.0).expect("layout");
        tree
    }

    #[test]
    fn continuity_recording_acknowledges_its_baseline_and_reports_every_frame() {
        let (server, rx) = capturing_server();
        let tree = laid_out_tree();

        server.handle_command(InspectorCommand::StartContinuityRecording, &mut None);
        server.record_continuity(&tree);
        assert!(matches!(
            sent(&rx).as_slice(),
            [ProtocolMessage::ContinuityRecordingStarted]
        ));

        server.record_continuity(&tree);
        server.handle_command(InspectorCommand::StopContinuityRecording, &mut None);
        assert!(sent(&rx).is_empty(), "the report waits for the next frame");

        server.record_continuity(&tree);
        match sent(&rx).as_slice() {
            [ProtocolMessage::ContinuityReport { report }] => {
                assert_eq!(report.frames, 3);
                assert!(report.is_continuous(), "{report}");
            }
            other => panic!("expected one report, got {other:?}"),
        }
        assert!(server.continuity.lock().unwrap().is_none());

        server.record_continuity(&tree);
        assert!(sent(&rx).is_empty(), "nothing records after the report");
    }

    #[test]
    fn stopping_with_nothing_recording_says_so() {
        let (server, rx) = capturing_server();
        server.handle_command(InspectorCommand::StopContinuityRecording, &mut None);
        assert!(matches!(
            sent(&rx).as_slice(),
            [ProtocolMessage::ContinuityFailed { .. }]
        ));
    }

    /// A socket whose writes can be made to refuse, as a full non-blocking
    /// socket does.
    struct FullableStream {
        full: bool,
        written: Vec<u8>,
    }

    impl Read for FullableStream {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(ErrorKind::WouldBlock.into())
        }
    }

    impl Write for FullableStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.full {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_full_socket_keeps_its_client_and_sends_once_it_drains() {
        let stream = FullableStream {
            full: true,
            written: Vec::new(),
        };
        let ws = WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Server, None);
        let mut clients = vec![ws];

        broadcast(&mut clients, "{\"type\":\"ContinuityRecordingStarted\"}");
        assert_eq!(clients.len(), 1, "a full buffer is not a disconnect");
        assert!(clients[0].get_ref().written.is_empty());

        clients[0].get_mut().full = false;
        flush_clients(&mut clients);
        assert_eq!(clients.len(), 1);
        let sent = String::from_utf8_lossy(&clients[0].get_ref().written).into_owned();
        assert!(sent.contains("ContinuityRecordingStarted"), "{sent:?}");
    }

    #[test]
    fn drain_input_is_empty_when_nothing_was_injected() {
        let server = DevToolsServer::new(0);
        assert!(server.drain_input(None).is_empty());
    }

    /// Polls `done` for up to two seconds.
    fn eventually(done: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    type Client = WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

    fn connect(port: u16) -> Client {
        let (client, _) = tungstenite::connect(format!("ws://127.0.0.1:{port}")).expect("connect");
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = client.get_ref() {
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .expect("read timeout");
        }
        client
    }

    /// The next text message, or `None` if none arrives within the timeout.
    fn next_text(client: &mut Client) -> Option<String> {
        match client.read() {
            Ok(Message::Text(text)) => Some(text.as_str().to_owned()),
            _ => None,
        }
    }

    #[test]
    fn snapshots_flow_only_to_connected_tools_and_never_stale() {
        let root = lumina::View::new().with_style(|s| s.width(40.0).height(20.0));
        let mut tree = ViewTree::new(root).expect("tree");
        tree.compute_layout(100.0, 100.0).expect("layout");

        let mut server = DevToolsServer::new(0);
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        server.set_wake_hook(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        server.start().expect("start");
        let connected = || server.connected_clients.load(Ordering::Relaxed);

        // Nobody is connected: the tick builds nothing.
        assert_eq!(connected(), 0);
        server.broadcast_snapshot(&tree);

        let mut first = connect(server.port());
        assert!(eventually(|| connected() == 1));
        assert!(
            eventually(|| wakes.load(Ordering::Relaxed) == 1),
            "a connecting tool wakes the app so a snapshot follows"
        );
        server.broadcast_snapshot(&tree);
        let snapshot = next_text(&mut first).expect("a snapshot while connected");
        assert!(snapshot.contains("\"type\":\"Snapshot\""));

        drop(first);
        assert!(eventually(|| connected() == 0));
        assert!(
            eventually(|| wakes.load(Ordering::Relaxed) == 2),
            "disconnecting the last tool wakes the app so stale highlights clear"
        );
        server.broadcast_snapshot(&tree);

        let mut second = connect(server.port());
        assert!(eventually(|| wakes.load(Ordering::Relaxed) == 3));
        assert_eq!(
            next_text(&mut second),
            None,
            "the snapshot from before the gap is stale and is not replayed"
        );
        server.broadcast_snapshot(&tree);
        assert!(next_text(&mut second).is_some_and(|t| t.contains("Snapshot")));

        server.stop();
    }

    #[test]
    fn mark_focused_sets_focused_only_on_matching_node() {
        let mut leaf4 = WidgetSnapshot::default();
        leaf4.id = 4;
        let mut node3 = WidgetSnapshot::default();
        node3.id = 3;
        node3.children = vec![leaf4];
        let mut node2 = WidgetSnapshot::default();
        node2.id = 2;
        let mut root = WidgetSnapshot::default();
        root.id = 1;
        root.children = vec![node2, node3];

        assert!(crate::protocol::mark_focused(&mut root, 4));
        assert_eq!(root.focused, None);
        assert_eq!(root.children[0].focused, None);
        assert_eq!(root.children[1].focused, None);
        assert_eq!(root.children[1].children[0].focused, Some(true));
        assert!(!crate::protocol::mark_focused(&mut root, 99));
    }

    #[test]
    fn drain_input_and_tick_preserve_inspector_commands() {
        let (mut server, _rx) = capturing_server();
        let (in_tx, in_rx) = mpsc::channel();
        server.inbound_rx = Some(in_rx);
        let tree = laid_out_tree();

        in_tx.send(InspectorCommand::Highlight { id: 7 }).unwrap();
        in_tx
            .send(InspectorCommand::InjectInput {
                seq: 1,
                input: SyntheticInput::PointerMove { x: 4.0, y: 5.0 },
            })
            .unwrap();
        in_tx.send(InspectorCommand::Select { id: 9 }).unwrap();

        let injected = server.drain_input(None);
        assert_eq!(injected.len(), 1);

        in_tx.send(InspectorCommand::ClearSelection).unwrap();
        in_tx
            .send(InspectorCommand::RequestNodeStyle { id: 9 })
            .unwrap();
        in_tx
            .send(InspectorCommand::SetProperty {
                id: 9,
                property: crate::LiveProperty::Text("hi".into()),
            })
            .unwrap();
        in_tx
            .send(InspectorCommand::ClearProperty {
                id: 9,
                field: crate::LivePropertyField::Text,
            })
            .unwrap();
        in_tx.send(InspectorCommand::ClearAllProperties).unwrap();
        server.tick(&tree, None);

        let drained = server.drain_inspector_commands();
        assert_eq!(drained.len(), 7);
        assert!(matches!(drained[0], InspectorCommand::Highlight { id: 7 }));
        assert!(matches!(drained[1], InspectorCommand::Select { id: 9 }));
        assert!(matches!(drained[2], InspectorCommand::ClearSelection));
        assert!(matches!(
            drained[3],
            InspectorCommand::RequestNodeStyle { id: 9 }
        ));
        assert!(matches!(
            &drained[4],
            InspectorCommand::SetProperty { id: 9, property }
                if *property == crate::LiveProperty::Text("hi".into())
        ));
        assert!(matches!(
            drained[5],
            InspectorCommand::ClearProperty {
                id: 9,
                field: crate::LivePropertyField::Text,
            }
        ));
        assert!(matches!(drained[6], InspectorCommand::ClearAllProperties));
        assert!(server.drain_inspector_commands().is_empty());
    }

    #[test]
    fn broadcast_selection_flows_only_to_connected_tools() {
        let mut server = DevToolsServer::new(0);
        server.start().expect("start");
        assert_eq!(server.connected_clients(), 0);

        // No client connected: broadcast is a no-op and never replayed later.
        server.broadcast_selection(Some(1));

        let mut client = connect(server.port());
        assert!(eventually(|| server.connected_clients() == 1));
        assert_eq!(next_text(&mut client), None);

        server.broadcast_selection(Some(42));
        let msg = next_text(&mut client).expect("selection message");
        assert_eq!(msg, r#"{"type":"SelectionChanged","id":42}"#);

        server.broadcast_selection(None);
        let msg = next_text(&mut client).expect("clear selection message");
        assert_eq!(msg, r#"{"type":"SelectionChanged","id":null}"#);

        drop(client);
        assert!(eventually(|| server.connected_clients() == 0));
        server.stop();
    }

    #[test]
    fn snapshot_excludes_internal_highlight_overlays_but_keeps_app_overlays() {
        let (server, rx) = capturing_server();
        server.connected_clients.store(1, Ordering::Relaxed);

        let mut tree = laid_out_tree();
        let make_overlay = |label: &str| {
            let mut ov = ViewTree::new(
                lumina::View::new()
                    .label(label)
                    .style(lumina::Style::new().width(50.0).height(30.0)),
            )
            .expect("overlay tree");
            ov.compute_layout(200.0, 100.0).expect("overlay layout");
            ov
        };

        tree.set_overlay(lumina::layout::OverlayLayer::new(
            "modal-dialog",
            make_overlay("Confirm Modal"),
        ));
        tree.set_overlay(lumina::layout::OverlayLayer::new(
            "__devtools_highlight",
            make_overlay("Remote Highlight"),
        ));
        tree.set_overlay(lumina::layout::OverlayLayer::new(
            "__inspector_highlight",
            make_overlay("Inspector Highlight"),
        ));

        server.broadcast_snapshot(&tree);
        let messages = sent(&rx);
        assert_eq!(messages.len(), 1);
        let ProtocolMessage::Snapshot { root } = &messages[0] else {
            panic!("expected Snapshot");
        };
        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].label.as_deref(), Some("Confirm Modal"));
    }

    #[test]
    fn send_node_style_emits_style_or_not_found() {
        let (server, rx) = capturing_server();
        server.connected_clients.store(1, Ordering::Relaxed);

        let mut tree = laid_out_tree();
        let root_id = tree.root().id();
        assert!(tree.set_live_property(root_id, crate::LiveProperty::Opacity(0.6),));

        server.send_node_style(&tree, root_id.0);
        server.send_node_style(&tree, 999_999);

        let messages = sent(&rx);
        assert_eq!(messages.len(), 2);
        match &messages[0] {
            ProtocolMessage::NodeStyle { style } => {
                assert_eq!(style.id, root_id.0);
                assert!((style.opacity - 0.6).abs() < 1e-4);
                assert_eq!(
                    style.overridden_fields,
                    vec![crate::LivePropertyField::Opacity]
                );
                assert_eq!(style.total_override_count, 1);
            }
            other => panic!("expected NodeStyle, got {other:?}"),
        }
        assert!(matches!(
            messages[1],
            ProtocolMessage::NodeStyleNotFound { id: 999_999 }
        ));
    }

    #[test]
    fn enable_tracing_command_updates_forwarder_filter() {
        let (server, _rx) = capturing_server();
        let forwarder = server
            .tracing_forwarder(16)
            .expect("started/capturing server provides a forwarder");

        assert!(!forwarder.should_forward("lumina::layout", &tracing::Level::WARN));

        server.handle_command(
            InspectorCommand::EnableTracing {
                level: "warn".into(),
                target: Some("lumina::layout".into()),
            },
            &mut None,
        );

        assert!(server.tracing_enabled());
        assert_eq!(server.tracing_filter().min_level(), tracing::Level::WARN);
        assert_eq!(
            server.tracing_filter().target_filter().as_deref(),
            Some("lumina::layout")
        );
        assert!(forwarder.should_forward("lumina::layout::flex", &tracing::Level::WARN));
        assert!(forwarder.should_forward("lumina::layout", &tracing::Level::ERROR));
        assert!(!forwarder.should_forward("lumina::layout", &tracing::Level::INFO));
        assert!(!forwarder.should_forward("lumina::compositor", &tracing::Level::WARN));

        // Unrecognized level keeps the previous level, while clearing target removes the prefix filter.
        server.handle_command(
            InspectorCommand::EnableTracing {
                level: "not-a-level".into(),
                target: None,
            },
            &mut None,
        );
        assert_eq!(server.tracing_filter().min_level(), tracing::Level::WARN);
        assert_eq!(server.tracing_filter().target_filter(), None);
        assert!(forwarder.should_forward("lumina::compositor", &tracing::Level::WARN));

        server.handle_command(InspectorCommand::DisableTracing, &mut None);
        assert!(!server.tracing_enabled());
        assert!(!forwarder.should_forward("lumina::compositor", &tracing::Level::ERROR));
    }

    #[test]
    fn trace_capture_commands_arm_and_dump_binary_trace() {
        use tracing_subscriber::layer::SubscriberExt;

        let (server, rx) = capturing_server();
        let (layer, handle) = crate::trace::TraceRingLayer::new(crate::trace::TraceRingConfig {
            start_armed: false,
            ..crate::trace::TraceRingConfig::default()
        });
        server.set_trace_recorder(handle.clone());

        server.handle_command(InspectorCommand::StartTraceCapture, &mut None);
        assert!(handle.is_armed());

        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let _frame = tracing::trace_span!(
                crate::trace::FRAME_SPAN_NAME,
                frame = 7_u64,
                width = 800_u32,
                height = 600_u32
            )
            .entered();
            tracing::trace!(
                x = 10_u32,
                y = 20_u32,
                w = 30_u32,
                h = 40_u32,
                "Damage region marked"
            );
        });

        server.handle_command(InspectorCommand::StopTraceCapture, &mut None);
        assert!(!handle.is_armed());

        let messages = sent(&rx);
        assert_eq!(messages.len(), 2);
        assert!(matches!(messages[0], ProtocolMessage::TraceCaptureStarted));
        match &messages[1] {
            ProtocolMessage::TraceDump {
                trace_base64,
                frames,
                dropped_records,
            } => {
                assert_eq!(*frames, 1);
                assert_eq!(*dropped_records, 0);
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(trace_base64)
                    .expect("valid base64");
                let decoded = crate::trace::decode_trace(&bytes).expect("valid .lumina-trace");
                assert_eq!(decoded.frames.len(), 1);
                assert_eq!(decoded.frames[0].frame_number, 7);
            }
            other => panic!("expected TraceDump, got {other:?}"),
        }
    }

    #[test]
    fn list_windows_synthesizes_primary_fallback_for_single_window_apps() {
        let (server, rx) = capturing_server();

        server.handle_command(InspectorCommand::ListWindows, &mut None);

        let messages = sent(&rx);
        assert_eq!(messages.len(), 1);
        match &messages[0] {
            ProtocolMessage::WindowList {
                windows,
                selected_window_id,
            } => {
                assert_eq!(windows.len(), 1);
                assert_eq!(windows[0].id, "primary");
                assert!(windows[0].is_primary);
                assert!(windows[0].is_focused);
                assert_eq!(selected_window_id.as_deref(), Some("primary"));
            }
            other => panic!("expected WindowList, got {other:?}"),
        }
    }

    #[test]
    fn select_window_single_window_fallback_accepts_primary_and_rejects_unknown() {
        let (server, rx) = capturing_server();

        server.handle_command(
            InspectorCommand::SelectWindow {
                window_id: "primary".into(),
            },
            &mut None,
        );
        server.handle_command(
            InspectorCommand::SelectWindow {
                window_id: "window-99".into(),
            },
            &mut None,
        );

        let messages = sent(&rx);
        assert_eq!(messages.len(), 2);
        assert!(matches!(
            &messages[0],
            ProtocolMessage::WindowSelected { window_id } if window_id == "primary"
        ));
        assert!(matches!(
            &messages[1],
            ProtocolMessage::WindowSelectFailed { window_id, reason }
                if window_id == "window-99" && reason.contains("primary")
        ));
        assert_eq!(server.take_pending_window_select(), None);
    }

    #[test]
    fn multi_window_registry_answers_list_windows_and_queues_select_window() {
        let (server, rx) = capturing_server();
        let w1 = WindowSummary::new("primary", "Main", 1600, 1200, 2.0, true, true);
        let w2 = WindowSummary::new("window-2", "Inspector", 800, 1000, 2.0, false, false);
        server.set_windows(vec![w1.clone(), w2.clone()], Some("primary".into()));

        server.handle_command(InspectorCommand::ListWindows, &mut None);
        server.handle_command(
            InspectorCommand::SelectWindow {
                window_id: "window-2".into(),
            },
            &mut None,
        );

        assert_eq!(
            server.take_pending_window_select().as_deref(),
            Some("window-2")
        );
        assert_eq!(server.take_pending_window_select(), None);

        server.send_window_selected("window-2");
        server.send_window_select_failed("ghost", "window closed");
        server.handle_command(InspectorCommand::ListWindows, &mut None);

        let messages = sent(&rx);
        assert_eq!(messages.len(), 4);
        match &messages[0] {
            ProtocolMessage::WindowList {
                windows,
                selected_window_id,
            } => {
                assert_eq!(windows, &vec![w1.clone(), w2.clone()]);
                assert_eq!(selected_window_id.as_deref(), Some("primary"));
            }
            other => panic!("expected initial WindowList, got {other:?}"),
        }
        assert!(matches!(
            &messages[1],
            ProtocolMessage::WindowSelected { window_id } if window_id == "window-2"
        ));
        assert!(matches!(
            &messages[2],
            ProtocolMessage::WindowSelectFailed { window_id, reason }
                if window_id == "ghost" && reason == "window closed"
        ));
        match &messages[3] {
            ProtocolMessage::WindowList {
                windows,
                selected_window_id,
            } => {
                assert_eq!(windows, &vec![w1, w2]);
                assert_eq!(selected_window_id.as_deref(), Some("window-2"));
            }
            other => panic!("expected updated WindowList, got {other:?}"),
        }
    }

    #[test]
    fn take_pending_window_select_pulls_from_inbound_channel_preserving_other_commands() {
        let (mut server, rx) = capturing_server();
        let (in_tx, in_rx) = mpsc::channel();
        server.inbound_rx = Some(in_rx);
        server.set_windows(
            vec![
                WindowSummary::new("primary", "Main", 1200, 800, 2.0, true, true),
                WindowSummary::new("palette", "Palette", 400, 600, 2.0, false, false),
            ],
            Some("primary".into()),
        );

        in_tx.send(InspectorCommand::Highlight { id: 5 }).unwrap();
        in_tx.send(InspectorCommand::ListWindows).unwrap();
        in_tx
            .send(InspectorCommand::SelectWindow {
                window_id: "palette".into(),
            })
            .unwrap();
        in_tx
            .send(InspectorCommand::InjectInput {
                seq: 3,
                input: SyntheticInput::PointerMove { x: 10.0, y: 20.0 },
            })
            .unwrap();

        // Polling before drain_input / tick extracts SelectWindow and answers ListWindows,
        // without dropping Highlight or InjectInput.
        assert_eq!(
            server.take_pending_window_select().as_deref(),
            Some("palette")
        );
        let messages = sent(&rx);
        assert_eq!(messages.len(), 1);
        assert!(matches!(messages[0], ProtocolMessage::WindowList { .. }));

        let injected = server.drain_input(None);
        assert_eq!(injected.len(), 1);
        let inspector = server.drain_inspector_commands();
        assert_eq!(inspector.len(), 1);
        assert!(matches!(
            inspector[0],
            InspectorCommand::Highlight { id: 5 }
        ));
    }
}
