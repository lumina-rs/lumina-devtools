//! Reverse-connect WebSocket client for browser (WASM) Lumina apps.
//!
//! Browsers cannot bind a listening TCP socket, so desktop tools like Lumina
//! Builder listen on a local WebSocket port (default `127.0.0.1:9229`) while
//! browser-hosted Lumina apps dial *out* using [`WasmDevToolsClient`]. Once
//! connected, both sides speak the exact same [`ProtocolMessage`] JSON
//! protocol as native `DevToolsServer`.
//!
//! Reconnect is automatic with capped exponential backoff so reloading the
//! browser tab or starting Builder after the page loads attaches seamlessly.
//!
//! # Usage
//!
//! `lumina-ui` apps built for `wasm32` with `--features devtools` wire this
//! client automatically. Custom `lumina` web apps can drive it directly:
//!
//! ```ignore
//! use lumina_devtools::wasm_websocket::{WasmDevToolsClient, current_browser_devtools_url};
//!
//! // Resolves ?devtools=<port|url|off> → explicit_url → ws://127.0.0.1:<port|9229>
//! if let Some(url) = current_browser_devtools_url(None, None) {
//!     let client = WasmDevToolsClient::new(url);
//!     client.set_wake_hook(|| { /* window.request_redraw() */ });
//!     let _ = client.start();
//!
//!     // Top of each frame (before layout):
//!     for cmd in client.drain_inspector_commands() {
//!         // apply Highlight / Select / RequestNodeStyle / SetProperty / ...
//!     }
//!
//!     // After rendering:
//!     client.tick(&view_tree, Some(&mut renderer));
//! }
//! ```

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use base64::Engine;
use lumina::ViewTree;
use lumina::tools::ContinuityRecorder;
use tracing::{info, warn};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use web_sys::{CloseEvent, ErrorEvent, MessageEvent, WebSocket};
use web_time::Instant;

use crate::input_replay::{self, InjectedInput};
use crate::protocol::{
    InspectorCommand, ProtocolMessage, SyntheticInput, WindowSummary, WireFrameCapture,
    is_inspector_command, snapshot_with_overlays, synthesize_primary_window,
};

/// Default WebSocket port that Lumina Builder's browser listener binds to.
pub const DEFAULT_DEVTOOLS_PORT: u16 = 9229;

const INITIAL_RETRY_MS: i32 = 1_000;
const MAX_RETRY_MS: i32 = 5_000;
/// Drop outbound snapshots while the browser's WebSocket send buffer exceeds
/// 512 KiB so a stalled receiver cannot bloat tab memory.
const MAX_BUFFERED_BYTES: u32 = 512 * 1024;

/// Resolves the target WebSocket URL for a browser-hosted Lumina app.
///
/// Precedence:
/// 1. `?devtools=...` in `search_query` (when present):
///    - `0`, `false`, `off`, or `none` disables devtools (`None`).
///    - empty, `1`, `true`, or `on` uses the default URL (`explicit_url` or
///      `ws://127.0.0.1:<explicit_port or 9229>`).
///    - a bare port (`9230` or `:9230`) connects to `ws://127.0.0.1:<port>`.
///    - `ws://...` or `wss://...` connects to that exact URL.
///    - `host:port` connects to `ws://<host:port>`.
/// 2. `explicit_url` (normalized to `ws://` / `wss://`).
/// 3. `ws://127.0.0.1:<explicit_port or 9229>`.
pub fn resolve_devtools_url(
    explicit_url: Option<&str>,
    explicit_port: Option<u16>,
    search_query: Option<&str>,
) -> Option<String> {
    let default_url = explicit_url.and_then(normalize_ws_url).unwrap_or_else(|| {
        format!(
            "ws://127.0.0.1:{}",
            explicit_port.unwrap_or(DEFAULT_DEVTOOLS_PORT)
        )
    });

    let Some(param) = search_query.and_then(extract_devtools_query_param) else {
        return Some(default_url);
    };

    let trimmed = param.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("1")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
    {
        return Some(default_url);
    }

    if trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return None;
    }

    if let Some(url) = normalize_ws_url(trimmed) {
        Some(url)
    } else {
        warn!(
            value = trimmed,
            fallback = %default_url,
            "Ignoring invalid ?devtools query parameter; falling back to default"
        );
        Some(default_url)
    }
}

/// Resolves the target WebSocket URL using the current browser page's
/// `window.location.search` query string.
pub fn current_browser_devtools_url(
    explicit_url: Option<&str>,
    explicit_port: Option<u16>,
) -> Option<String> {
    let search = web_sys::window().and_then(|w| w.location().search().ok());
    resolve_devtools_url(explicit_url, explicit_port, search.as_deref())
}

fn normalize_ws_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("ws://") {
        return (!rest.is_empty()).then(|| trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("wss://") {
        return (!rest.is_empty()).then(|| trimmed.to_string());
    }
    if trimmed.contains("://") {
        return None;
    }
    if let Some(port_str) = trimmed.strip_prefix(':') {
        let port: u16 = port_str.parse().ok()?;
        return Some(format!("ws://127.0.0.1:{port}"));
    }
    if let Ok(port) = trimmed.parse::<u16>() {
        return Some(format!("ws://127.0.0.1:{port}"));
    }
    Some(format!("ws://{trimmed}"))
}

fn extract_devtools_query_param(search: &str) -> Option<String> {
    let query = search.strip_prefix('?').unwrap_or(search);
    if query.is_empty() {
        return None;
    }
    let mut found = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if key == "devtools" {
            found = Some(percent_decode(value));
        }
    }
    found
}

fn percent_decode(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    let mut bytes = input.bytes();
    while let Some(b) = bytes.next() {
        if b == b'+' {
            out.push(b' ');
        } else if b == b'%' {
            let Some(h1) = bytes.next() else {
                out.push(b'%');
                break;
            };
            let Some(h2) = bytes.next() else {
                out.push(b'%');
                out.push(h1);
                break;
            };
            if let (Some(v1), Some(v2)) = (hex_nibble(h1), hex_nibble(h2)) {
                out.push((v1 << 4) | v2);
            } else {
                out.push(b'%');
                out.push(h1);
                out.push(h2);
            }
        } else {
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

struct SocketClosures {
    _onopen: Closure<dyn FnMut()>,
    _onmessage: Closure<dyn FnMut(MessageEvent)>,
    _onerror: Closure<dyn FnMut(ErrorEvent)>,
    _onclose: Closure<dyn FnMut(CloseEvent)>,
}

struct ContinuityRecording {
    recorder: ContinuityRecorder,
    last_frame: Option<Instant>,
    stop_requested: bool,
}

struct WindowRegistry {
    windows: Vec<WindowSummary>,
    selected_window_id: Option<String>,
}

struct ClientInner {
    url: String,
    socket: Option<WebSocket>,
    closures: Option<SocketClosures>,
    connected: bool,
    stopped: bool,
    retry_delay_ms: i32,
    retry_timer_id: Option<i32>,
    retry_closure: Option<Closure<dyn FnMut()>>,
    pending_inbound: VecDeque<InspectorCommand>,
    pending_inspector_commands: VecDeque<InspectorCommand>,
    pending_input: VecDeque<(u64, SyntheticInput)>,
    replayed_acks: Vec<u64>,
    windows: Option<WindowRegistry>,
    pending_window_selects: VecDeque<String>,
    continuity: Option<ContinuityRecording>,
    frame_capture_enabled: bool,
    wake_hook: Option<Rc<dyn Fn()>>,
    trace_recorder: Option<crate::trace::TraceRecorderHandle>,
}

impl ClientInner {
    fn new(url: String) -> Self {
        Self {
            url,
            socket: None,
            closures: None,
            connected: false,
            stopped: false,
            retry_delay_ms: INITIAL_RETRY_MS,
            retry_timer_id: None,
            retry_closure: None,
            pending_inbound: VecDeque::new(),
            pending_inspector_commands: VecDeque::new(),
            pending_input: VecDeque::new(),
            replayed_acks: Vec::new(),
            windows: None,
            pending_window_selects: VecDeque::new(),
            continuity: None,
            frame_capture_enabled: false,
            wake_hook: None,
            trace_recorder: None,
        }
    }

    fn detach_socket(&mut self) {
        if let Some(ws) = self.socket.take() {
            ws.set_onopen(None);
            ws.set_onmessage(None);
            ws.set_onerror(None);
            ws.set_onclose(None);
            let _ = ws.close();
        }
        self.closures = None;
        self.connected = false;
        self.frame_capture_enabled = false;
        self.pending_input.clear();
        self.replayed_acks.clear();
        self.pending_window_selects.clear();
        self.continuity = None;
    }

    fn cancel_retry_timer(&mut self) {
        if let Some(timer_id) = self.retry_timer_id.take()
            && let Some(window) = web_sys::window()
        {
            window.clear_timeout_with_handle(timer_id);
        }
        self.retry_closure = None;
    }

    fn drain_inspector_commands(&mut self) -> Vec<InspectorCommand> {
        let mut out: Vec<InspectorCommand> = self.pending_inspector_commands.drain(..).collect();
        let mut retained = VecDeque::new();
        while let Some(cmd) = self.pending_inbound.pop_front() {
            if is_inspector_command(&cmd) {
                out.push(cmd);
            } else {
                retained.push_back(cmd);
            }
        }
        self.pending_inbound = retained;
        out
    }

    fn enqueue_inbound_json(&mut self, text: &str) -> bool {
        match serde_json::from_str::<ProtocolMessage>(text) {
            Ok(ProtocolMessage::Command(cmd)) => {
                self.pending_inbound.push_back(cmd);
                true
            }
            Ok(_) => false,
            Err(e) => {
                warn!("Invalid devtools command JSON from host: {e}");
                false
            }
        }
    }
}

/// Reverse-connect WebSocket client for browser (WASM) Lumina apps.
///
/// Mirrors the app-facing surface of `DevToolsServer` so `lumina-ui`'s app
/// runner can drive desktop and browser devtools through the same frame loop.
pub struct WasmDevToolsClient {
    url: String,
    inner: Rc<RefCell<ClientInner>>,
}

impl WasmDevToolsClient {
    /// Creates a client configured to connect to `url` (e.g. `ws://127.0.0.1:9229`).
    ///
    /// Call [`start`](Self::start) to open the socket and enable automatic
    /// reconnect.
    pub fn new(url: impl Into<String>) -> Self {
        let url = url.into();
        Self {
            url: url.clone(),
            inner: Rc::new(RefCell::new(ClientInner::new(url))),
        }
    }

    /// Attaches a [`TraceRecorderHandle`](crate::trace::TraceRecorderHandle)
    /// so desktop tools can arm, stop, and dump the browser app's binary trace
    /// ring buffer.
    pub fn set_trace_recorder(&self, recorder: crate::trace::TraceRecorderHandle) {
        self.inner.borrow_mut().trace_recorder = Some(recorder);
    }

    /// Returns a clone of the attached trace recorder handle, if configured.
    pub fn trace_recorder(&self) -> Option<crate::trace::TraceRecorderHandle> {
        self.inner.borrow().trace_recorder.clone()
    }

    /// Publishes the app's open windows and which window is currently targeted
    /// by devtools inspection, input, and screenshots.
    ///
    /// Mirrors `DevToolsServer::set_windows` so `lumina-ui`'s unified
    /// `DevToolsHandle` compiles identically on desktop and `wasm32`.
    pub fn set_windows(&self, windows: Vec<WindowSummary>, selected_window_id: Option<String>) {
        self.inner.borrow_mut().windows = Some(WindowRegistry {
            windows,
            selected_window_id,
        });
    }

    /// Returns the next pending [`InspectorCommand::SelectWindow`] target ID
    /// requested by the connected tool, if any.
    pub fn take_pending_window_select(&self) -> Option<String> {
        let (list_requests, next_select) = {
            let mut inner = self.inner.borrow_mut();
            let mut list_requests = 0usize;
            if inner.windows.is_some() {
                let mut retained = VecDeque::with_capacity(inner.pending_inbound.len());
                while let Some(cmd) = inner.pending_inbound.pop_front() {
                    match cmd {
                        InspectorCommand::SelectWindow { window_id } => {
                            inner.pending_window_selects.push_back(window_id);
                        }
                        InspectorCommand::ListWindows => {
                            list_requests += 1;
                        }
                        other => retained.push_back(other),
                    }
                }
                inner.pending_inbound = retained;
            }
            (list_requests, inner.pending_window_selects.pop_front())
        };
        for _ in 0..list_requests {
            self.send_window_list(None);
        }
        next_select
    }

    /// Acknowledges an [`InspectorCommand::SelectWindow`] request by sending
    /// [`ProtocolMessage::WindowSelected`] and updating the cached selected
    /// window ID.
    pub fn send_window_selected(&self, window_id: impl Into<String>) {
        let window_id = window_id.into();
        if let Some(reg) = self.inner.borrow_mut().windows.as_mut() {
            reg.selected_window_id = Some(window_id.clone());
        }
        self.send_message(&ProtocolMessage::WindowSelected { window_id });
    }

    /// Rejects an [`InspectorCommand::SelectWindow`] request by sending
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

    /// Returns the WebSocket URL this client connects to.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Starts connecting to the configured WebSocket URL.
    ///
    /// Returns an error if the browser immediately rejects constructing the
    /// `WebSocket` (for example, malformed URL or blocked by CSP). Connection
    /// failures against a listener that is not yet running are retried
    /// automatically with backoff.
    pub fn start(&self) -> Result<(), String> {
        {
            let mut inner = self.inner.borrow_mut();
            inner.stopped = false;
            inner.retry_delay_ms = INITIAL_RETRY_MS;
            inner.cancel_retry_timer();
        }
        open_socket(&self.inner)
    }

    /// Stops the client, cancels any pending reconnect timer, and closes the
    /// active socket.
    pub fn stop(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.stopped = true;
        inner.cancel_retry_timer();
        inner.detach_socket();
    }

    /// Registers a wake hook invoked when a connection opens, an inbound
    /// command arrives, or the connection closes.
    pub fn set_wake_hook(&self, hook: impl Fn() + 'static) {
        self.inner.borrow_mut().wake_hook = Some(Rc::new(hook));
    }

    /// Returns `1` while the WebSocket is open, or `0` while disconnected.
    pub fn connected_clients(&self) -> usize {
        usize::from(self.inner.borrow().connected)
    }

    /// Returns whether frame capture streaming has been requested by the
    /// connected tool.
    pub fn frame_capture_enabled(&self) -> bool {
        self.inner.borrow().frame_capture_enabled
    }

    /// Returns input tools have asked the app to replay, ready to dispatch.
    ///
    /// Call this at the top of each frame, before layout, and dispatch every
    /// event: [`InjectedInput::Window`] through the window-event handler and
    /// [`InjectedInput::Text`] through `Renderer::dispatch_text_input`.
    /// [`tick`](Self::tick) acknowledges each drained item once the frame has
    /// rendered. Inspector commands received alongside injected input are
    /// preserved for [`drain_inspector_commands`](Self::drain_inspector_commands).
    pub fn drain_input(&self, mut renderer: Option<&mut lumina::Renderer>) -> Vec<InjectedInput> {
        self.handle_commands(&mut renderer);
        let scale_factor = renderer
            .as_deref()
            .map_or(1.0, |r| f64::from(r.scale_factor()));
        let queued: Vec<(u64, SyntheticInput)> = {
            let mut inner = self.inner.borrow_mut();
            inner.pending_input.drain(..).collect()
        };
        let mut events = Vec::new();
        for (seq, input) in queued {
            match input_replay::expand(&input, scale_factor) {
                Ok(expanded) => {
                    events.extend(expanded);
                    self.inner.borrow_mut().replayed_acks.push(seq);
                }
                Err(reason) => self.send_message(&ProtocolMessage::InputAck {
                    seq,
                    error: Some(reason),
                }),
            }
        }
        events
    }

    /// Drains queued inspector commands (`Highlight`, `Select`,
    /// `ClearSelection`, `RequestNodeStyle`, `SetProperty`, `ClearProperty`,
    /// `ClearAllProperties`, `RequestSnapshot`) received since the last call.
    pub fn drain_inspector_commands(&self) -> Vec<InspectorCommand> {
        self.inner.borrow_mut().drain_inspector_commands()
    }

    /// Broadcasts an element selection change (from F12 picking or the
    /// in-process inspector) to the connected tool.
    pub fn broadcast_selection(&self, id: Option<u64>) {
        if self.connected_clients() == 0 {
            return;
        }
        self.send_message(&ProtocolMessage::SelectionChanged { id });
    }

    /// Sends the editable style snapshot for `id` (or
    /// [`ProtocolMessage::NodeStyleNotFound`] if `id` is no longer present).
    pub fn send_node_style(&self, view_tree: &ViewTree, id: u64) {
        if self.connected_clients() == 0 {
            return;
        }
        match view_tree.live_style_snapshot(lumina::ViewId(id)) {
            Some(style) => self.send_message(&ProtocolMessage::NodeStyle { style }),
            None => self.send_message(&ProtocolMessage::NodeStyleNotFound { id }),
        }
    }

    /// Broadcasts a frame capture with its optional [`lumina::FrameProfile`]
    /// when frame capture streaming is enabled.
    pub fn broadcast_frame_capture_with_profile(
        &self,
        capture: &lumina::FrameCapture,
        profile: Option<&lumina::FrameProfile>,
    ) {
        if !self.frame_capture_enabled() {
            return;
        }
        let wire = WireFrameCapture::from_capture_and_profile(capture.clone(), profile);
        self.send_message(&ProtocolMessage::FrameCapture(wire));
    }

    /// Per-frame update: publishes any completed async swapchain screenshot,
    /// sends the current widget tree snapshot (when connected), handles
    /// internal commands, samples continuity recordings, and acknowledges
    /// input replayed on this frame.
    pub fn tick(&self, view_tree: &ViewTree, mut renderer: Option<&mut lumina::Renderer>) {
        self.publish_screenshot(renderer.as_deref_mut());
        if self.connected_clients() > 0 {
            let focused_id = renderer
                .as_deref()
                .and_then(|r| view_tree.accessibility_focus(r.interaction_state()))
                .map(|id| id.0);
            let snapshot = snapshot_with_overlays(view_tree, focused_id);
            self.send_message(&ProtocolMessage::Snapshot { root: snapshot });
        }

        self.handle_commands(&mut renderer);
        self.record_continuity(view_tree);
        self.ack_replayed_input();
    }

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

    fn record_continuity(&self, view_tree: &ViewTree) {
        let (send_started, report) = {
            let mut inner = self.inner.borrow_mut();
            let Some(recording) = inner.continuity.as_mut() else {
                return;
            };
            let now = Instant::now();
            let dt = recording
                .last_frame
                .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
            recording.last_frame = Some(now);
            let is_baseline = recording.recorder.is_empty();
            recording.recorder.push(dt, view_tree.painted_regions());

            let report = if recording.stop_requested {
                inner.continuity.take().map(|rec| rec.recorder.finish())
            } else {
                None
            };
            (is_baseline, report)
        };

        if send_started {
            self.send_message(&ProtocolMessage::ContinuityRecordingStarted);
        }
        if let Some(report) = report {
            self.send_message(&ProtocolMessage::ContinuityReport { report });
        }
    }

    fn ack_replayed_input(&self) {
        let acks: Vec<u64> = {
            let mut inner = self.inner.borrow_mut();
            std::mem::take(&mut inner.replayed_acks)
        };
        for seq in acks {
            self.send_message(&ProtocolMessage::InputAck { seq, error: None });
        }
    }

    fn send_window_list(&self, renderer: Option<&lumina::Renderer>) {
        let (windows, selected_window_id) = match self.inner.borrow().windows.as_ref() {
            Some(reg) => (reg.windows.clone(), reg.selected_window_id.clone()),
            None => (
                vec![synthesize_primary_window(renderer)],
                Some("primary".to_string()),
            ),
        };
        self.send_message(&ProtocolMessage::WindowList {
            windows,
            selected_window_id,
        });
    }

    fn handle_commands(&self, renderer: &mut Option<&mut lumina::Renderer>) {
        let cmds: Vec<InspectorCommand> = {
            let mut inner = self.inner.borrow_mut();
            inner.pending_inbound.drain(..).collect()
        };

        for cmd in cmds {
            self.handle_command(cmd, renderer);
        }
    }

    fn handle_command(&self, cmd: InspectorCommand, renderer: &mut Option<&mut lumina::Renderer>) {
        match cmd {
            InspectorCommand::EnableFrameCapture => {
                self.inner.borrow_mut().frame_capture_enabled = true;
            }
            InspectorCommand::DisableFrameCapture => {
                self.inner.borrow_mut().frame_capture_enabled = false;
            }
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
                self.inner
                    .borrow_mut()
                    .pending_input
                    .push_back((seq, input));
            }
            InspectorCommand::CaptureScreenshot => match renderer {
                Some(r) => r.request_screenshot(),
                None => self.send_message(&ProtocolMessage::ScreenshotFailed {
                    reason: "app gave the devtools client no renderer".into(),
                }),
            },
            InspectorCommand::StartContinuityRecording => {
                self.inner.borrow_mut().continuity = Some(ContinuityRecording {
                    recorder: ContinuityRecorder::new(),
                    last_frame: None,
                    stop_requested: false,
                });
            }
            InspectorCommand::StopContinuityRecording => {
                let was_running = {
                    let mut inner = self.inner.borrow_mut();
                    if let Some(recording) = inner.continuity.as_mut() {
                        recording.stop_requested = true;
                        true
                    } else {
                        false
                    }
                };
                if !was_running {
                    self.send_message(&ProtocolMessage::ContinuityFailed {
                        reason: "no continuity recording is running".into(),
                    });
                }
            }
            InspectorCommand::EnableTracing { .. } | InspectorCommand::DisableTracing => {}
            InspectorCommand::StartTraceCapture => {
                let recorder = self.inner.borrow().trace_recorder.clone();
                match recorder {
                    Some(rec) => {
                        rec.clear();
                        rec.set_armed(true);
                        self.send_message(&ProtocolMessage::TraceCaptureStarted);
                    }
                    None => self.send_message(&ProtocolMessage::TraceDumpFailed {
                        reason: "no trace flight recorder is attached".into(),
                    }),
                }
            }
            InspectorCommand::StopTraceCapture => {
                let recorder = self.inner.borrow().trace_recorder.clone();
                match recorder {
                    Some(rec) => {
                        rec.set_armed(false);
                        let capture = rec.freeze_capture();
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
                    None => self.send_message(&ProtocolMessage::TraceDumpFailed {
                        reason: "no trace flight recorder is attached".into(),
                    }),
                }
            }
            InspectorCommand::DumpTraceRing => {
                let recorder = self.inner.borrow().trace_recorder.clone();
                match recorder {
                    Some(rec) => {
                        let capture = rec.freeze_capture();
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
                    None => self.send_message(&ProtocolMessage::TraceDumpFailed {
                        reason: "no trace flight recorder is attached".into(),
                    }),
                }
            }
            InspectorCommand::ListWindows => {
                self.send_window_list(renderer.as_deref());
            }
            InspectorCommand::SelectWindow { window_id } => {
                let has_registry = self.inner.borrow().windows.is_some();
                if has_registry {
                    self.inner
                        .borrow_mut()
                        .pending_window_selects
                        .push_back(window_id);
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
            other if is_inspector_command(&other) => {
                self.inner
                    .borrow_mut()
                    .pending_inspector_commands
                    .push_back(other);
            }
            _ => {}
        }
    }

    fn send_message(&self, msg: &ProtocolMessage) {
        let json = match serde_json::to_string(msg) {
            Ok(json) => json,
            Err(e) => {
                warn!("Failed to serialize devtools message: {e}");
                return;
            }
        };

        let inner = self.inner.borrow();
        let Some(ws) = inner.socket.as_ref() else {
            return;
        };
        if !inner.connected || ws.ready_state() != WebSocket::OPEN {
            return;
        }
        if ws.buffered_amount() > MAX_BUFFERED_BYTES {
            return;
        }
        if let Err(err) = ws.send_with_str(&json) {
            warn!("Failed to send devtools WebSocket frame: {err:?}");
        }
    }
}

impl Drop for WasmDevToolsClient {
    fn drop(&mut self) {
        self.stop();
    }
}

fn invoke_wake(inner: &Rc<RefCell<ClientInner>>) {
    let hook = inner.borrow().wake_hook.clone();
    if let Some(wake) = hook {
        wake();
    }
}

fn open_socket(inner: &Rc<RefCell<ClientInner>>) -> Result<(), String> {
    let url = {
        let mut st = inner.borrow_mut();
        if st.stopped {
            return Ok(());
        }
        st.detach_socket();
        st.url.clone()
    };

    let ws = WebSocket::new(&url)
        .map_err(|e| format!("Failed to open devtools WebSocket to {url}: {e:?}"))?;

    let onopen = {
        let inner = Rc::clone(inner);
        let url_for_log = url.clone();
        Closure::wrap(Box::new(move || {
            {
                let mut st = inner.borrow_mut();
                if st.stopped {
                    return;
                }
                st.connected = true;
                st.retry_delay_ms = INITIAL_RETRY_MS;
            }
            info!("DevTools connected to {url_for_log}");
            invoke_wake(&inner);
        }) as Box<dyn FnMut()>)
    };

    let onmessage = {
        let inner = Rc::clone(inner);
        Closure::wrap(Box::new(move |event: MessageEvent| {
            let Some(text) = event.data().as_string() else {
                return;
            };
            let accepted = inner.borrow_mut().enqueue_inbound_json(&text);
            if accepted {
                invoke_wake(&inner);
            }
        }) as Box<dyn FnMut(MessageEvent)>)
    };

    let onerror = Closure::wrap(Box::new(move |_event: ErrorEvent| {
        // Browser always follows an error on a failed connect with `onclose`,
        // which schedules the reconnect timer.
    }) as Box<dyn FnMut(ErrorEvent)>);

    let onclose = {
        let inner = Rc::clone(inner);
        Closure::wrap(Box::new(move |_event: CloseEvent| {
            let should_reconnect = {
                let mut st = inner.borrow_mut();
                st.detach_socket();
                !st.stopped
            };
            invoke_wake(&inner);
            if should_reconnect {
                schedule_reconnect(&inner);
            }
        }) as Box<dyn FnMut(CloseEvent)>)
    };

    ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));
    ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

    let mut st = inner.borrow_mut();
    st.socket = Some(ws);
    st.closures = Some(SocketClosures {
        _onopen: onopen,
        _onmessage: onmessage,
        _onerror: onerror,
        _onclose: onclose,
    });
    Ok(())
}

fn schedule_reconnect(inner: &Rc<RefCell<ClientInner>>) {
    let Some(window) = web_sys::window() else {
        return;
    };

    let delay_ms = {
        let mut st = inner.borrow_mut();
        if st.stopped || st.retry_timer_id.is_some() {
            return;
        }
        let delay = st.retry_delay_ms;
        st.retry_delay_ms = (delay.saturating_mul(2)).min(MAX_RETRY_MS);
        delay
    };

    let inner_cb = Rc::clone(inner);
    let cb = Closure::wrap(Box::new(move || {
        {
            let mut st = inner_cb.borrow_mut();
            st.retry_timer_id = None;
            st.retry_closure = None;
            if st.stopped {
                return;
            }
        }
        if let Err(err) = open_socket(&inner_cb) {
            warn!("{err}");
            schedule_reconnect(&inner_cb);
        }
    }) as Box<dyn FnMut()>);

    if let Ok(timer_id) = window.set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.as_ref().unchecked_ref(),
        delay_ms,
    ) {
        let mut st = inner.borrow_mut();
        st.retry_timer_id = Some(timer_id);
        st.retry_closure = Some(cb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_url_defaults_and_explicit_overrides() {
        assert_eq!(
            resolve_devtools_url(None, None, None).as_deref(),
            Some("ws://127.0.0.1:9229")
        );
        assert_eq!(
            resolve_devtools_url(None, Some(9230), None).as_deref(),
            Some("ws://127.0.0.1:9230")
        );
        assert_eq!(
            resolve_devtools_url(Some("localhost:9400"), Some(9230), None).as_deref(),
            Some("ws://localhost:9400")
        );
        assert_eq!(
            resolve_devtools_url(Some("wss://inspect.example.com/ws"), None, None).as_deref(),
            Some("wss://inspect.example.com/ws")
        );
    }

    #[test]
    fn resolve_url_parses_query_param_variants_and_disable_flags() {
        assert_eq!(
            resolve_devtools_url(None, None, Some("?devtools=9235")).as_deref(),
            Some("ws://127.0.0.1:9235")
        );
        assert_eq!(
            resolve_devtools_url(None, None, Some("?foo=bar&devtools=:9240&baz=1")).as_deref(),
            Some("ws://127.0.0.1:9240")
        );
        assert_eq!(
            resolve_devtools_url(None, None, Some("?devtools=ws%3A%2F%2F127.0.0.1%3A9241"))
                .as_deref(),
            Some("ws://127.0.0.1:9241")
        );
        assert_eq!(
            resolve_devtools_url(None, Some(9230), Some("?devtools")).as_deref(),
            Some("ws://127.0.0.1:9230")
        );
        assert_eq!(
            resolve_devtools_url(None, Some(9230), Some("?devtools=true")).as_deref(),
            Some("ws://127.0.0.1:9230")
        );
        assert_eq!(
            resolve_devtools_url(None, Some(9230), Some("?devtools=off")),
            None
        );
        assert_eq!(
            resolve_devtools_url(None, Some(9230), Some("?devtools=0")),
            None
        );
        assert_eq!(
            resolve_devtools_url(None, Some(9230), Some("?devtools=false")),
            None
        );
    }

    #[test]
    fn resolve_url_invalid_query_falls_back_to_default() {
        assert_eq!(
            resolve_devtools_url(None, Some(9230), Some("?devtools=http://bad")).as_deref(),
            Some("ws://127.0.0.1:9230")
        );
    }

    #[test]
    fn client_inner_routes_inspector_commands_before_renderer_commands() {
        let mut inner = ClientInner::new("ws://127.0.0.1:9229".into());
        assert!(inner.enqueue_inbound_json(r#"{"type":"Command","method":"Highlight","id":7}"#));
        assert!(inner.enqueue_inbound_json(r#"{"type":"Command","method":"EnableFrameCapture"}"#));
        assert!(
            inner.enqueue_inbound_json(r#"{"type":"Command","method":"RequestNodeStyle","id":7}"#)
        );
        assert!(!inner.enqueue_inbound_json(r#"{"type":"Unknown"}"#));

        let inspector = inner.drain_inspector_commands();
        assert_eq!(inspector.len(), 2);
        assert!(matches!(
            inspector[0],
            InspectorCommand::Highlight { id: 7 }
        ));
        assert!(matches!(
            inspector[1],
            InspectorCommand::RequestNodeStyle { id: 7 }
        ));
        assert_eq!(inner.pending_inbound.len(), 1);
        assert!(matches!(
            inner.pending_inbound.front(),
            Some(InspectorCommand::EnableFrameCapture)
        ));
    }

    #[test]
    fn drain_input_expands_events_records_acks_and_preserves_inspector_commands() {
        let client = WasmDevToolsClient::new("ws://127.0.0.1:9229");
        let click_json =
            serde_json::to_string(&ProtocolMessage::Command(InspectorCommand::InjectInput {
                seq: 11,
                input: SyntheticInput::Click {
                    x: 10.0,
                    y: 20.0,
                    button: 0,
                },
            }))
            .expect("serialize click");
        let bad_key_json =
            serde_json::to_string(&ProtocolMessage::Command(InspectorCommand::InjectInput {
                seq: 12,
                input: SyntheticInput::KeyPress {
                    key: "NotARealKey".into(),
                    modifiers: Vec::new(),
                },
            }))
            .expect("serialize bad key");
        {
            let mut inner = client.inner.borrow_mut();
            assert!(inner.enqueue_inbound_json(&click_json));
            assert!(
                inner.enqueue_inbound_json(r#"{"type":"Command","method":"Highlight","id":42}"#)
            );
            assert!(inner.enqueue_inbound_json(&bad_key_json));
        }

        let events = client.drain_input(None);
        // Click expands into CursorMoved + MouseInput(Pressed) + MouseInput(Released).
        assert_eq!(events.len(), 3);
        assert_eq!(client.inner.borrow().replayed_acks, vec![11]);

        let inspector = client.drain_inspector_commands();
        assert_eq!(inspector.len(), 1);
        assert!(matches!(
            inspector[0],
            InspectorCommand::Highlight { id: 42 }
        ));
    }

    #[test]
    fn continuity_start_and_stop_lifecycle_tracks_frames() {
        let client = WasmDevToolsClient::new("ws://127.0.0.1:9229");
        let root = lumina::View::new().style(lumina::Style::new().width(100.0).height(50.0));
        let mut tree = ViewTree::new(root).expect("view tree");
        tree.compute_layout(100.0, 50.0).expect("layout");

        client
            .inner
            .borrow_mut()
            .enqueue_inbound_json(r#"{"type":"Command","method":"StartContinuityRecording"}"#);
        client.tick(&tree, None);
        assert!(client.inner.borrow().continuity.is_some());

        client
            .inner
            .borrow_mut()
            .enqueue_inbound_json(r#"{"type":"Command","method":"StopContinuityRecording"}"#);
        client.tick(&tree, None);
        assert!(client.inner.borrow().continuity.is_none());
    }

    #[test]
    fn multi_window_helpers_queue_and_update_selected_window() {
        let client = WasmDevToolsClient::new("ws://127.0.0.1:9229");
        client.set_windows(
            vec![
                WindowSummary::new("primary", "Web App", 1280, 720, 2.0, true, true),
                WindowSummary::new("panel", "Panel", 400, 600, 2.0, false, false),
            ],
            Some("primary".into()),
        );

        {
            let mut inner = client.inner.borrow_mut();
            assert!(inner.enqueue_inbound_json(
                r#"{"type":"Command","method":"SelectWindow","window_id":"panel"}"#
            ));
            assert!(
                inner.enqueue_inbound_json(r#"{"type":"Command","method":"Highlight","id":9}"#)
            );
        }

        assert_eq!(
            client.take_pending_window_select().as_deref(),
            Some("panel")
        );
        assert_eq!(client.take_pending_window_select(), None);

        client.send_window_selected("panel");
        assert_eq!(
            client
                .inner
                .borrow()
                .windows
                .as_ref()
                .and_then(|w| w.selected_window_id.as_deref()),
            Some("panel")
        );

        let inspector = client.drain_inspector_commands();
        assert_eq!(inspector.len(), 1);
        assert!(matches!(
            inspector[0],
            InspectorCommand::Highlight { id: 9 }
        ));
    }
}
