//! Async WebSocket client that connects to a running Lumina app's devtools.
//!
//! This is the inverse of `websocket.rs` (which is a server apps embed).
//! The MCP server uses this to query the widget tree and send commands.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify, oneshot};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use lumina::tools::ContinuityReport;

use crate::protocol::{
    InspectorCommand, ProtocolMessage, SyntheticInput, WidgetSnapshot, WindowSummary,
    WireFrameCapture,
};

/// How long to wait for the app to answer a request that needs a frame.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors from the devtools WebSocket client.
#[derive(Debug)]
#[non_exhaustive]
pub enum ClientError {
    /// Failed to connect to the devtools WebSocket.
    ConnectionFailed(String),
    /// Failed to send a message.
    SendFailed(String),
    /// Failed to receive or parse a message.
    ReceiveFailed(String),
    /// No snapshot is available (app hasn't sent one yet).
    NoSnapshot,
    /// Element not found in the widget tree.
    ElementNotFound(u64),
    /// The app refused to replay injected input (e.g. an unknown key name).
    InputRejected(String),
    /// The app could not read back its frame.
    ScreenshotFailed(String),
    /// The app could not report a continuity recording.
    ContinuityFailed(String),
    /// The app could not produce a flight-recorder trace capture.
    TraceFailed(String),
    /// The app rejected a window selection request (e.g. unknown or closed window ID).
    WindowSelectFailed(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConnectionFailed(msg) => write!(f, "connection failed: {msg}"),
            Self::SendFailed(msg) => write!(f, "send failed: {msg}"),
            Self::ReceiveFailed(msg) => write!(f, "receive failed: {msg}"),
            Self::NoSnapshot => write!(f, "no widget tree snapshot available"),
            Self::ElementNotFound(id) => write!(f, "element not found: {id}"),
            Self::InputRejected(reason) => write!(f, "input rejected by app: {reason}"),
            Self::ScreenshotFailed(reason) => {
                write!(f, "app could not capture its frame: {reason}")
            }
            Self::ContinuityFailed(reason) => {
                write!(f, "app could not report continuity: {reason}")
            }
            Self::TraceFailed(reason) => {
                write!(f, "app could not capture trace: {reason}")
            }
            Self::WindowSelectFailed(reason) => {
                write!(f, "app could not select window: {reason}")
            }
        }
    }
}

impl std::error::Error for ClientError {}

/// Window content origin and size reported by the app.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct WindowInfo {
    /// Screen X of the content area's top-left corner, in physical pixels.
    pub content_x: i32,
    /// Screen Y of the content area's top-left corner, in physical pixels.
    pub content_y: i32,
    /// Content area width in physical pixels.
    pub content_width: u32,
    /// Content area height in physical pixels.
    pub content_height: u32,
    /// Physical pixels per logical pixel on the window's display.
    pub scale_factor: f64,
}

/// Open application windows and active devtools target reported by the app.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct WindowList {
    /// Currently open application windows.
    pub windows: Vec<WindowSummary>,
    /// Stable ID of the window currently targeted by devtools, if any.
    pub selected_window_id: Option<String>,
}

struct ClientState {
    /// The most recent widget tree snapshot.
    snapshot: Option<WidgetSnapshot>,
    /// Pending snapshot request (fulfilled when the next snapshot arrives).
    pending_snapshot: Option<oneshot::Sender<WidgetSnapshot>>,
    /// Pending window info request.
    pending_window_info: Option<oneshot::Sender<WindowInfo>>,
    /// Pending `ListWindows` request.
    pending_window_list: Option<oneshot::Sender<WindowList>>,
    /// Pending `SelectWindow` request (selected window ID, or failure reason).
    pending_window_select: Option<oneshot::Sender<Result<String, String>>>,
    /// Injected input awaiting its acknowledgement, keyed by sequence number.
    pending_input: HashMap<u64, oneshot::Sender<Result<(), String>>>,
    /// Pending screenshot request (PNG bytes, or the app's reason for failing).
    pending_screenshot: Option<oneshot::Sender<Result<Vec<u8>, String>>>,
    /// Pending continuity start, fulfilled once the baseline frame is sampled.
    pending_continuity_start: Option<oneshot::Sender<()>>,
    /// Pending continuity report (the report, or the app's reason for failing).
    pending_continuity_report: Option<oneshot::Sender<Result<ContinuityReport, String>>>,
    /// Pending `StartTraceCapture` acknowledgement.
    pending_trace_start: Option<oneshot::Sender<Result<(), String>>>,
    /// Pending binary `.lumina-trace` dump (`StopTraceCapture` or `DumpTraceRing`).
    pending_trace_dump: Option<oneshot::Sender<Result<Vec<u8>, String>>>,
    /// Sender for streaming frame captures to a collector.
    frame_capture_tx: Option<tokio::sync::mpsc::UnboundedSender<WireFrameCapture>>,
    /// Sender for streaming tracing messages to a collector.
    tracing_tx: Option<tokio::sync::mpsc::UnboundedSender<ProtocolMessage>>,
}

/// Async WebSocket client to a running Lumina app's devtools server (or an
/// accepted reverse-connect browser WASM client).
pub struct DevToolsClient {
    state: Arc<Mutex<ClientState>>,
    cmd_tx: tokio::sync::mpsc::Sender<String>,
    next_input_seq: AtomicU64,
    closed: Arc<AtomicBool>,
    closed_notify: Arc<Notify>,
}

impl DevToolsClient {
    /// Connects to a Lumina app's devtools WebSocket.
    pub async fn connect(url: &str) -> Result<Self, ClientError> {
        let (ws_stream, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| ClientError::ConnectionFailed(e.to_string()))?;

        Ok(Self::from_ws_stream(ws_stream))
    }

    /// Accepts one incoming WebSocket connection on `listener` (used for
    /// reverse-connect browser WASM apps running `WasmDevToolsClient`).
    pub async fn accept(listener: &TcpListener) -> Result<(Self, SocketAddr), ClientError> {
        let (stream, peer) = listener
            .accept()
            .await
            .map_err(|e| ClientError::ConnectionFailed(e.to_string()))?;
        let ws_stream = tokio_tungstenite::accept_async(stream)
            .await
            .map_err(|e| ClientError::ConnectionFailed(e.to_string()))?;
        Ok((Self::from_ws_stream(ws_stream), peer))
    }

    /// Returns `true` once the underlying WebSocket read loop has ended.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Returns a handle notified once the underlying WebSocket connection closes.
    pub fn closed_signal(&self) -> Arc<Notify> {
        Arc::clone(&self.closed_notify)
    }

    fn from_ws_stream<S>(ws_stream: WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut ws_sink, mut ws_stream_rx) = ws_stream.split();

        let state = Arc::new(Mutex::new(ClientState {
            snapshot: None,
            pending_snapshot: None,
            pending_window_info: None,
            pending_window_list: None,
            pending_window_select: None,
            pending_input: HashMap::new(),
            pending_screenshot: None,
            pending_continuity_start: None,
            pending_continuity_report: None,
            pending_trace_start: None,
            pending_trace_dump: None,
            frame_capture_tx: None,
            tracing_tx: None,
        }));
        let closed = Arc::new(AtomicBool::new(false));
        let closed_notify = Arc::new(Notify::new());

        // Channel for sending messages to the WebSocket
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel::<String>(32);

        // Spawn task to forward outbound messages; send a Close frame when
        // `DevToolsClient` drops `cmd_tx` so the peer and read task shut down
        // cleanly instead of keeping the socket open.
        let sink_handle = tokio::spawn(async move {
            while let Some(msg) = cmd_rx.recv().await {
                if ws_sink.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            let _ = ws_sink.close().await;
        });

        // Spawn task to read inbound messages
        let read_state = Arc::clone(&state);
        let read_closed = Arc::clone(&closed);
        let read_notify = Arc::clone(&closed_notify);
        let read_handle = tokio::spawn(async move {
            while let Some(Ok(msg)) = ws_stream_rx.next().await {
                if let Message::Text(text) = msg {
                    let text: &str = &text;
                    if let Ok(protocol_msg) = serde_json::from_str::<ProtocolMessage>(text) {
                        match protocol_msg {
                            ProtocolMessage::Snapshot { root } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_snapshot.take() {
                                    let _ = tx.send(root.clone());
                                }
                                st.snapshot = Some(root);
                            }
                            ProtocolMessage::FrameCapture(fc) => {
                                let st = read_state.lock().await;
                                if let Some(ref tx) = st.frame_capture_tx {
                                    let _ = tx.send(fc);
                                }
                            }
                            ProtocolMessage::SpanOpen { .. }
                            | ProtocolMessage::SpanClose { .. }
                            | ProtocolMessage::TracingEvent { .. } => {
                                let st = read_state.lock().await;
                                if let Some(ref tx) = st.tracing_tx {
                                    let _ = tx.send(protocol_msg);
                                }
                            }
                            ProtocolMessage::WindowInfo {
                                content_x,
                                content_y,
                                content_width,
                                content_height,
                                scale_factor,
                            } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_window_info.take() {
                                    let _ = tx.send(WindowInfo {
                                        content_x,
                                        content_y,
                                        content_width,
                                        content_height,
                                        scale_factor,
                                    });
                                }
                            }
                            ProtocolMessage::InputAck { seq, error } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_input.remove(&seq) {
                                    let _ = tx.send(error.map_or(Ok(()), Err));
                                }
                            }
                            ProtocolMessage::Screenshot { png_base64, .. } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_screenshot.take() {
                                    let decoded = base64::engine::general_purpose::STANDARD
                                        .decode(png_base64)
                                        .map_err(|e| format!("malformed screenshot payload: {e}"));
                                    let _ = tx.send(decoded);
                                }
                            }
                            ProtocolMessage::ScreenshotFailed { reason } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_screenshot.take() {
                                    let _ = tx.send(Err(reason));
                                }
                            }
                            ProtocolMessage::ContinuityRecordingStarted => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_continuity_start.take() {
                                    let _ = tx.send(());
                                }
                            }
                            ProtocolMessage::ContinuityReport { report } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_continuity_report.take() {
                                    let _ = tx.send(Ok(report));
                                }
                            }
                            ProtocolMessage::ContinuityFailed { reason } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_continuity_report.take() {
                                    let _ = tx.send(Err(reason));
                                }
                            }
                            ProtocolMessage::TraceCaptureStarted => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_trace_start.take() {
                                    let _ = tx.send(Ok(()));
                                }
                            }
                            ProtocolMessage::TraceDump { trace_base64, .. } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_trace_dump.take() {
                                    let decoded = base64::engine::general_purpose::STANDARD
                                        .decode(trace_base64)
                                        .map_err(|e| format!("malformed trace payload: {e}"));
                                    let _ = tx.send(decoded);
                                }
                            }
                            ProtocolMessage::TraceDumpFailed { reason } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_trace_start.take() {
                                    let _ = tx.send(Err(reason.clone()));
                                }
                                if let Some(tx) = st.pending_trace_dump.take() {
                                    let _ = tx.send(Err(reason));
                                }
                            }
                            ProtocolMessage::WindowList {
                                windows,
                                selected_window_id,
                            } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_window_list.take() {
                                    let _ = tx.send(WindowList {
                                        windows,
                                        selected_window_id,
                                    });
                                }
                            }
                            ProtocolMessage::WindowSelected { window_id } => {
                                let mut st = read_state.lock().await;
                                // Invalidate the cached snapshot so subsequent queries
                                // read the newly targeted window's widget tree.
                                st.snapshot = None;
                                if let Some(tx) = st.pending_window_select.take() {
                                    let _ = tx.send(Ok(window_id));
                                }
                            }
                            ProtocolMessage::WindowSelectFailed { window_id, reason } => {
                                let mut st = read_state.lock().await;
                                if let Some(tx) = st.pending_window_select.take() {
                                    let detail = if reason.contains(&window_id) {
                                        reason
                                    } else {
                                        format!("window \"{window_id}\": {reason}")
                                    };
                                    let _ = tx.send(Err(detail));
                                }
                            }
                            ProtocolMessage::SelectionChanged { .. }
                            | ProtocolMessage::NodeStyle { .. }
                            | ProtocolMessage::NodeStyleNotFound { .. }
                            | ProtocolMessage::Command(_) => {}
                        }
                    }
                }
            }
            // Connection closed — mark state and wake anyone awaiting disconnect
            read_closed.store(true, Ordering::Release);
            read_notify.notify_waiters();
            drop(sink_handle);
        });

        // Detach the read task
        drop(read_handle);

        Self {
            state,
            cmd_tx,
            next_input_seq: AtomicU64::new(1),
            closed,
            closed_notify,
        }
    }

    /// Sends `cmd` and waits up to [`REPLY_TIMEOUT`] for a reply registered on
    /// `ClientState`, clearing the slot if sending fails or the wait times out.
    async fn request_reply<T>(
        &self,
        cmd: InspectorCommand,
        register: impl FnOnce(&mut ClientState, oneshot::Sender<T>),
        clear: impl FnOnce(&mut ClientState),
        on_timeout: impl FnOnce(&ClientState) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        self.request_reply_with_timeout(cmd, REPLY_TIMEOUT, register, clear, on_timeout)
            .await
    }

    async fn request_reply_with_timeout<T>(
        &self,
        cmd: InspectorCommand,
        timeout: Duration,
        register: impl FnOnce(&mut ClientState, oneshot::Sender<T>),
        clear: impl FnOnce(&mut ClientState),
        on_timeout: impl FnOnce(&ClientState) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        let (tx, rx) = oneshot::channel();
        register(&mut *self.state.lock().await, tx);

        if let Err(e) = self.send_command(cmd).await {
            clear(&mut *self.state.lock().await);
            return Err(e);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => {
                let mut state = self.state.lock().await;
                clear(&mut state);
                on_timeout(&state)
            }
        }
    }

    /// Replays input into the app and waits until it has been dispatched
    /// and a frame rendered, so a following snapshot reflects its effect.
    pub async fn inject_input(&self, input: SyntheticInput) -> Result<(), ClientError> {
        let seq = self.next_input_seq.fetch_add(1, Ordering::Relaxed);
        self.request_reply(
            InspectorCommand::InjectInput { seq, input },
            |s, tx| {
                s.pending_input.insert(seq, tx);
            },
            |s| {
                s.pending_input.remove(&seq);
            },
            |_| {
                Err(ClientError::ReceiveFailed(
                    "the app did not acknowledge the input — its frame loop must call \
                     DevToolsServer::drain_input and dispatch what it returns"
                        .into(),
                ))
            },
        )
        .await?
        .map_err(ClientError::InputRejected)
    }

    /// Starts a continuity recording and waits until the app has sampled its
    /// baseline frame, so input sent afterwards lands in a later frame.
    pub async fn start_continuity(&self) -> Result<(), ClientError> {
        self.request_reply(
            InspectorCommand::StartContinuityRecording,
            |s, tx| s.pending_continuity_start = Some(tx),
            |s| s.pending_continuity_start = None,
            |_| {
                Err(ClientError::ReceiveFailed(
                    "the app did not start a continuity recording — its frame loop must \
                     call DevToolsServer::tick after rendering"
                        .into(),
                ))
            },
        )
        .await
    }

    /// Stops the running continuity recording after the app's next frame and
    /// returns what it found.
    pub async fn stop_continuity(&self) -> Result<ContinuityReport, ClientError> {
        self.request_reply(
            InspectorCommand::StopContinuityRecording,
            |s, tx| s.pending_continuity_report = Some(tx),
            |s| s.pending_continuity_report = None,
            |_| {
                Err(ClientError::ReceiveFailed(
                    "continuity report timed out".into(),
                ))
            },
        )
        .await?
        .map_err(ClientError::ContinuityFailed)
    }

    /// Asks the app for a PNG of its next presented frame.
    ///
    /// The app reads the frame back from its own swapchain, so this works
    /// wherever the app renders — Wayland included — and shows exactly the
    /// window content, without decorations or overlapping windows.
    pub async fn capture_screenshot(&self) -> Result<Vec<u8>, ClientError> {
        self.request_reply(
            InspectorCommand::CaptureScreenshot,
            |s, tx| s.pending_screenshot = Some(tx),
            |s| s.pending_screenshot = None,
            |_| {
                Err(ClientError::ReceiveFailed(
                    "screenshot request timed out".into(),
                ))
            },
        )
        .await?
        .map_err(ClientError::ScreenshotFailed)
    }

    /// Requests a fresh snapshot from the app and waits for it.
    pub async fn request_snapshot(&self) -> Result<WidgetSnapshot, ClientError> {
        self.request_reply(
            InspectorCommand::RequestSnapshot,
            |s, tx| s.pending_snapshot = Some(tx),
            |s| s.pending_snapshot = None,
            |s| s.snapshot.clone().ok_or(ClientError::NoSnapshot),
        )
        .await
    }

    /// Requests the window's content origin and size from the running app.
    pub async fn get_window_info(&self) -> Result<WindowInfo, ClientError> {
        self.request_reply(
            InspectorCommand::RequestWindowInfo,
            |s, tx| s.pending_window_info = Some(tx),
            |s| s.pending_window_info = None,
            |_| {
                Err(ClientError::ReceiveFailed(
                    "window info request timed out".into(),
                ))
            },
        )
        .await
    }

    /// Queries the app's open windows and which window is currently targeted
    /// by devtools inspection, input, and screenshots.
    pub async fn list_windows(&self) -> Result<WindowList, ClientError> {
        self.request_reply(
            InspectorCommand::ListWindows,
            |s, tx| s.pending_window_list = Some(tx),
            |s| s.pending_window_list = None,
            |_| {
                Err(ClientError::ReceiveFailed(
                    "list_windows request timed out".into(),
                ))
            },
        )
        .await
    }

    /// Switches the active devtools inspection, input, and screenshot target
    /// to `window_id`.
    ///
    /// Invalidates any cached widget snapshot on success so subsequent
    /// snapshot queries reflect the newly targeted window.
    pub async fn select_window(&self, window_id: impl Into<String>) -> Result<String, ClientError> {
        let window_id = window_id.into();
        self.request_reply(
            InspectorCommand::SelectWindow { window_id },
            |s, tx| s.pending_window_select = Some(tx),
            |s| s.pending_window_select = None,
            |_| {
                Err(ClientError::ReceiveFailed(
                    "select_window request timed out".into(),
                ))
            },
        )
        .await?
        .map_err(ClientError::WindowSelectFailed)
    }

    /// Returns the cached snapshot, or requests one if none is cached.
    pub async fn get_snapshot(&self) -> Result<WidgetSnapshot, ClientError> {
        {
            let state = self.state.lock().await;
            if let Some(ref snapshot) = state.snapshot {
                return Ok(snapshot.clone());
            }
        }
        self.request_snapshot().await
    }

    /// Sends a highlight command to the app.
    pub async fn highlight(&self, id: u64) -> Result<(), ClientError> {
        self.send_command(InspectorCommand::Highlight { id }).await
    }

    /// Sends a select command to the app.
    pub async fn select(&self, id: u64) -> Result<(), ClientError> {
        self.send_command(InspectorCommand::Select { id }).await
    }

    /// Sends an arbitrary inspector command.
    pub async fn send_command(&self, cmd: InspectorCommand) -> Result<(), ClientError> {
        let msg = ProtocolMessage::Command(cmd);
        let json =
            serde_json::to_string(&msg).map_err(|e| ClientError::SendFailed(e.to_string()))?;
        self.cmd_tx
            .send(json)
            .await
            .map_err(|e| ClientError::SendFailed(e.to_string()))?;
        Ok(())
    }

    /// Starts streaming frame captures from the connected app and returns a
    /// receiver that yields every captured frame until
    /// [`stop_frame_capture`](Self::stop_frame_capture) is called.
    pub async fn start_frame_capture(
        &self,
    ) -> Result<tokio::sync::mpsc::UnboundedReceiver<WireFrameCapture>, ClientError> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        {
            let mut state = self.state.lock().await;
            state.frame_capture_tx = Some(tx);
        }

        if let Err(e) = self
            .send_command(InspectorCommand::EnableFrameCapture)
            .await
        {
            let mut state = self.state.lock().await;
            state.frame_capture_tx = None;
            return Err(e);
        }

        Ok(rx)
    }

    /// Stops streaming frame captures and drops the client-side sender.
    pub async fn stop_frame_capture(&self) -> Result<(), ClientError> {
        let res = self
            .send_command(InspectorCommand::DisableFrameCapture)
            .await;
        {
            let mut state = self.state.lock().await;
            state.frame_capture_tx = None;
        }
        res
    }

    /// Captures `count` frames of render statistics.
    ///
    /// Sends `EnableFrameCapture`, collects the requested number of captures,
    /// then sends `DisableFrameCapture`.
    pub async fn collect_frame_captures(
        &self,
        count: u32,
        timeout: std::time::Duration,
    ) -> Result<Vec<WireFrameCapture>, ClientError> {
        let mut rx = self.start_frame_capture().await?;

        let mut captures = Vec::with_capacity(count as usize);
        let deadline = tokio::time::Instant::now() + timeout;

        while captures.len() < count as usize {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(fc)) => captures.push(fc),
                Ok(None) => break,
                Err(_) => break, // timeout
            }
        }

        self.stop_frame_capture().await?;

        Ok(captures)
    }

    /// Captures a burst of tracing data for the given duration.
    ///
    /// Sends `EnableTracing`, collects messages for the specified duration,
    /// then sends `DisableTracing`.
    pub async fn collect_tracing_data(
        &self,
        duration: std::time::Duration,
        level: &str,
        target: Option<&str>,
    ) -> Result<Vec<ProtocolMessage>, ClientError> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        {
            let mut state = self.state.lock().await;
            state.tracing_tx = Some(tx);
        }

        self.send_command(InspectorCommand::EnableTracing {
            level: level.to_string(),
            target: target.map(|t| t.to_string()),
        })
        .await?;

        tokio::time::sleep(duration).await;

        self.send_command(InspectorCommand::DisableTracing).await?;

        // Drain any remaining messages
        let mut messages = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            messages.push(msg);
        }

        {
            let mut state = self.state.lock().await;
            state.tracing_tx = None;
        }

        Ok(messages)
    }

    /// Arms and clears the remote app's binary flight-recorder ring buffer.
    pub async fn start_trace_capture(&self) -> Result<(), ClientError> {
        let res = self
            .request_reply(
                InspectorCommand::StartTraceCapture,
                |s, tx| s.pending_trace_start = Some(tx),
                |s| s.pending_trace_start = None,
                |_| {
                    Err(ClientError::ReceiveFailed(
                        "timed out waiting for TraceCaptureStarted".into(),
                    ))
                },
            )
            .await?;
        res.map_err(ClientError::TraceFailed)
    }

    /// Freezes the remote flight recorder and retrieves the encoded `.lumina-trace` bytes.
    pub async fn stop_trace_capture(&self) -> Result<Vec<u8>, ClientError> {
        let res = self
            .request_reply_with_timeout(
                InspectorCommand::StopTraceCapture,
                Duration::from_secs(15),
                |s, tx| s.pending_trace_dump = Some(tx),
                |s| s.pending_trace_dump = None,
                |_| {
                    Err(ClientError::ReceiveFailed(
                        "timed out waiting for TraceDump".into(),
                    ))
                },
            )
            .await?;
        res.map_err(ClientError::TraceFailed)
    }

    /// Snapshots the remote flight-recorder ring buffer without clearing it first.
    pub async fn dump_trace_ring(&self) -> Result<Vec<u8>, ClientError> {
        let res = self
            .request_reply_with_timeout(
                InspectorCommand::DumpTraceRing,
                Duration::from_secs(15),
                |s, tx| s.pending_trace_dump = Some(tx),
                |s| s.pending_trace_dump = None,
                |_| {
                    Err(ClientError::ReceiveFailed(
                        "timed out waiting for TraceDump".into(),
                    ))
                },
            )
            .await?;
        res.map_err(ClientError::TraceFailed)
    }
}

/// Finds an element by ID in a widget tree, returning its snapshot.
pub fn find_element(tree: &WidgetSnapshot, id: u64) -> Option<&WidgetSnapshot> {
    if tree.id == id {
        return Some(tree);
    }
    for child in &tree.children {
        if let Some(found) = find_element(child, id) {
            return Some(found);
        }
    }
    None
}

/// Finds an element by display label (case-insensitive partial match).
pub fn find_element_by_label<'a>(
    tree: &'a WidgetSnapshot,
    label: &str,
) -> Option<&'a WidgetSnapshot> {
    let label_lower = label.to_lowercase();
    find_element_by_predicate(tree, &|node: &WidgetSnapshot| {
        node.display_label.to_lowercase().contains(&label_lower)
    })
}

/// Finds an element by type name (case-insensitive).
pub fn find_element_by_type<'a>(
    tree: &'a WidgetSnapshot,
    type_name: &str,
) -> Option<&'a WidgetSnapshot> {
    let type_lower = type_name.to_lowercase();
    find_element_by_predicate(tree, &|node: &WidgetSnapshot| {
        node.type_name.to_lowercase() == type_lower
    })
}

fn find_element_by_predicate<'a>(
    tree: &'a WidgetSnapshot,
    predicate: &dyn Fn(&WidgetSnapshot) -> bool,
) -> Option<&'a WidgetSnapshot> {
    if predicate(tree) {
        return Some(tree);
    }
    for child in &tree.children {
        if let Some(found) = find_element_by_predicate(child, predicate) {
            return Some(found);
        }
    }
    None
}

/// Returns the center point of a widget's bounds `[x, y, w, h]`.
pub fn element_center(bounds: &[f32; 4]) -> (f32, f32) {
    let [x, y, w, h] = *bounds;
    (x + w / 2.0, y + h / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> WidgetSnapshot {
        let mut save = WidgetSnapshot::default();
        save.id = 2;
        save.type_name = "Button".into();
        save.display_label = "Save".into();
        save.bounds = [10.0, 10.0, 100.0, 40.0];
        save.padding = [4.0, 8.0, 4.0, 8.0];

        let mut cancel = WidgetSnapshot::default();
        cancel.id = 3;
        cancel.type_name = "Button".into();
        cancel.display_label = "Cancel".into();
        cancel.bounds = [120.0, 10.0, 100.0, 40.0];
        cancel.padding = [4.0, 8.0, 4.0, 8.0];

        let mut root = WidgetSnapshot::default();
        root.id = 1;
        root.type_name = "Column".into();
        root.display_label = "root".into();
        root.bounds = [0.0, 0.0, 400.0, 300.0];
        root.children = vec![save, cancel];
        root
    }

    fn disconnected_client(
        cmd_tx: tokio::sync::mpsc::Sender<String>,
        cached_snapshot: Option<WidgetSnapshot>,
    ) -> DevToolsClient {
        DevToolsClient {
            state: Arc::new(Mutex::new(ClientState {
                snapshot: cached_snapshot,
                pending_snapshot: None,
                pending_window_info: None,
                pending_window_list: None,
                pending_window_select: None,
                pending_input: HashMap::new(),
                pending_screenshot: None,
                pending_continuity_start: None,
                pending_continuity_report: None,
                pending_trace_start: None,
                pending_trace_dump: None,
                frame_capture_tx: None,
                tracing_tx: None,
            })),
            cmd_tx,
            next_input_seq: AtomicU64::new(1),
            closed: Arc::new(AtomicBool::new(false)),
            closed_notify: Arc::new(Notify::new()),
        }
    }

    #[tokio::test]
    async fn request_reply_clears_slot_on_send_failure() {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        drop(rx); // close receiver so send_command fails immediately
        let client = disconnected_client(tx, None);

        let err = client
            .request_reply_with_timeout(
                InspectorCommand::RequestWindowInfo,
                Duration::from_millis(20),
                |s, tx| s.pending_window_info = Some(tx),
                |s| s.pending_window_info = None,
                |_| Err(ClientError::ReceiveFailed("timed out".into())),
            )
            .await
            .expect_err("send should fail");
        assert!(matches!(err, ClientError::SendFailed(_)));
        assert!(client.state.lock().await.pending_window_info.is_none());
    }

    #[tokio::test]
    async fn request_reply_clears_slot_on_timeout_and_allows_fallback() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let client = disconnected_client(tx, Some(sample_tree()));

        // No reader answers — wait times out, clears pending_snapshot, and returns cached snapshot.
        let snap = client
            .request_reply_with_timeout(
                InspectorCommand::RequestSnapshot,
                Duration::from_millis(10),
                |s, tx| s.pending_snapshot = Some(tx),
                |s| s.pending_snapshot = None,
                |s| s.snapshot.clone().ok_or(ClientError::NoSnapshot),
            )
            .await
            .expect("cached snapshot fallback");
        assert_eq!(snap.id, 1);
        assert!(client.state.lock().await.pending_snapshot.is_none());
        assert!(rx.try_recv().is_ok());

        // Window info timeout also clears its pending slot.
        let err = client
            .request_reply_with_timeout(
                InspectorCommand::RequestWindowInfo,
                Duration::from_millis(10),
                |s, tx| s.pending_window_info = Some(tx),
                |s| s.pending_window_info = None,
                |_| Err(ClientError::ReceiveFailed("timed out".into())),
            )
            .await
            .expect_err("window info should time out");
        assert!(matches!(err, ClientError::ReceiveFailed(_)));
        assert!(client.state.lock().await.pending_window_info.is_none());
    }

    #[test]
    fn find_by_id() {
        let tree = sample_tree();
        assert_eq!(find_element(&tree, 2).unwrap().display_label, "Save");
        assert_eq!(find_element(&tree, 3).unwrap().display_label, "Cancel");
        assert!(find_element(&tree, 99).is_none());
    }

    #[test]
    fn find_by_label() {
        let tree = sample_tree();
        assert_eq!(find_element_by_label(&tree, "save").unwrap().id, 2);
        assert_eq!(find_element_by_label(&tree, "Cancel").unwrap().id, 3);
        assert!(find_element_by_label(&tree, "nonexistent").is_none());
    }

    #[test]
    fn find_by_type() {
        let tree = sample_tree();
        // Returns the first match
        assert_eq!(find_element_by_type(&tree, "button").unwrap().id, 2);
        assert_eq!(find_element_by_type(&tree, "column").unwrap().id, 1);
    }

    #[test]
    fn center_computation() {
        let (cx, cy) = element_center(&[10.0, 20.0, 100.0, 40.0]);
        assert!((cx - 60.0).abs() < 0.001);
        assert!((cy - 40.0).abs() < 0.001);
    }
}
