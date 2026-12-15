//! Async WebSocket client that connects to a running Lumina app's devtools.
//!
//! This is the inverse of `websocket.rs` (which is a server apps embed).
//! The MCP server uses this to query the widget tree and send commands.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{Mutex, oneshot};
use tokio_tungstenite::tungstenite::Message;

use lumina::tools::ContinuityReport;

use crate::protocol::{
    InspectorCommand, ProtocolMessage, SyntheticInput, WidgetSnapshot, WireFrameCapture,
};

/// How long to wait for the app to answer a request that needs a frame.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors from the devtools WebSocket client.
#[derive(Debug)]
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
        }
    }
}

impl std::error::Error for ClientError {}

/// Shared state for the WebSocket connection.
/// Window content origin and size from the app.
#[derive(Debug, Clone, Copy)]
pub struct WindowInfo {
    pub content_x: i32,
    pub content_y: i32,
    pub content_width: u32,
    pub content_height: u32,
    pub scale_factor: f64,
}

struct ClientState {
    /// The most recent widget tree snapshot.
    snapshot: Option<WidgetSnapshot>,
    /// Pending snapshot request (fulfilled when the next snapshot arrives).
    pending_snapshot: Option<oneshot::Sender<WidgetSnapshot>>,
    /// Pending window info request.
    pending_window_info: Option<oneshot::Sender<WindowInfo>>,
    /// Injected input awaiting its acknowledgement, keyed by sequence number.
    pending_input: HashMap<u64, oneshot::Sender<Result<(), String>>>,
    /// Pending screenshot request (PNG bytes, or the app's reason for failing).
    pending_screenshot: Option<oneshot::Sender<Result<Vec<u8>, String>>>,
    /// Pending continuity start, fulfilled once the baseline frame is sampled.
    pending_continuity_start: Option<oneshot::Sender<()>>,
    /// Pending continuity report (the report, or the app's reason for failing).
    pending_continuity_report: Option<oneshot::Sender<Result<ContinuityReport, String>>>,
    /// Sender for streaming frame captures to a collector.
    frame_capture_tx: Option<tokio::sync::mpsc::UnboundedSender<WireFrameCapture>>,
    /// Sender for streaming tracing messages to a collector.
    tracing_tx: Option<tokio::sync::mpsc::UnboundedSender<ProtocolMessage>>,
}

/// Async WebSocket client to a running Lumina app's devtools server.
pub struct DevToolsClient {
    state: Arc<Mutex<ClientState>>,
    cmd_tx: tokio::sync::mpsc::Sender<String>,
    next_input_seq: AtomicU64,
}

impl DevToolsClient {
    /// Connects to a Lumina app's devtools WebSocket.
    pub async fn connect(url: &str) -> Result<Self, ClientError> {
        let (ws_stream, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| ClientError::ConnectionFailed(e.to_string()))?;

        let (mut ws_sink, mut ws_stream_rx) = ws_stream.split();

        let state = Arc::new(Mutex::new(ClientState {
            snapshot: None,
            pending_snapshot: None,
            pending_window_info: None,
            pending_input: HashMap::new(),
            pending_screenshot: None,
            pending_continuity_start: None,
            pending_continuity_report: None,
            frame_capture_tx: None,
            tracing_tx: None,
        }));

        // Channel for sending messages to the WebSocket
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel::<String>(32);

        // Spawn task to forward outbound messages
        let sink_handle = tokio::spawn(async move {
            while let Some(msg) = cmd_rx.recv().await {
                if ws_sink.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
        });

        // Spawn task to read inbound messages
        let read_state = Arc::clone(&state);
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
                            ProtocolMessage::SelectionChanged { .. }
                            | ProtocolMessage::NodeStyle { .. }
                            | ProtocolMessage::NodeStyleNotFound { .. }
                            | ProtocolMessage::Command(_) => {}
                        }
                    }
                }
            }
            // Connection closed — mark state
            drop(sink_handle);
        });

        // Detach the read task
        drop(read_handle);

        Ok(Self {
            state,
            cmd_tx,
            next_input_seq: AtomicU64::new(1),
        })
    }

    /// Replays input into the app and waits until it has been dispatched
    /// and a frame rendered, so a following snapshot reflects its effect.
    pub async fn inject_input(&self, input: SyntheticInput) -> Result<(), ClientError> {
        let seq = self.next_input_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.state.lock().await.pending_input.insert(seq, tx);

        if let Err(e) = self
            .send_command(InspectorCommand::InjectInput { seq, input })
            .await
        {
            self.state.lock().await.pending_input.remove(&seq);
            return Err(e);
        }

        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(reason))) => Err(ClientError::InputRejected(reason)),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => {
                self.state.lock().await.pending_input.remove(&seq);
                Err(ClientError::ReceiveFailed(
                    "the app did not acknowledge the input — its frame loop must call \
                     DevToolsServer::drain_input and dispatch what it returns"
                        .into(),
                ))
            }
        }
    }

    /// Starts a continuity recording and waits until the app has sampled its
    /// baseline frame, so input sent afterwards lands in a later frame.
    pub async fn start_continuity(&self) -> Result<(), ClientError> {
        let (tx, rx) = oneshot::channel();
        self.state.lock().await.pending_continuity_start = Some(tx);

        if let Err(e) = self
            .send_command(InspectorCommand::StartContinuityRecording)
            .await
        {
            self.state.lock().await.pending_continuity_start = None;
            return Err(e);
        }

        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => {
                self.state.lock().await.pending_continuity_start = None;
                Err(ClientError::ReceiveFailed(
                    "the app did not start a continuity recording — its frame loop must \
                     call DevToolsServer::tick after rendering"
                        .into(),
                ))
            }
        }
    }

    /// Stops the running continuity recording after the app's next frame and
    /// returns what it found.
    pub async fn stop_continuity(&self) -> Result<ContinuityReport, ClientError> {
        let (tx, rx) = oneshot::channel();
        self.state.lock().await.pending_continuity_report = Some(tx);

        if let Err(e) = self
            .send_command(InspectorCommand::StopContinuityRecording)
            .await
        {
            self.state.lock().await.pending_continuity_report = None;
            return Err(e);
        }

        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(Ok(report))) => Ok(report),
            Ok(Ok(Err(reason))) => Err(ClientError::ContinuityFailed(reason)),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => {
                self.state.lock().await.pending_continuity_report = None;
                Err(ClientError::ReceiveFailed(
                    "continuity report timed out".into(),
                ))
            }
        }
    }

    /// Asks the app for a PNG of its next presented frame.
    ///
    /// The app reads the frame back from its own swapchain, so this works
    /// wherever the app renders — Wayland included — and shows exactly the
    /// window content, without decorations or overlapping windows.
    pub async fn capture_screenshot(&self) -> Result<Vec<u8>, ClientError> {
        let (tx, rx) = oneshot::channel();
        self.state.lock().await.pending_screenshot = Some(tx);

        if let Err(e) = self.send_command(InspectorCommand::CaptureScreenshot).await {
            self.state.lock().await.pending_screenshot = None;
            return Err(e);
        }

        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(Ok(png))) => Ok(png),
            Ok(Ok(Err(reason))) => Err(ClientError::ScreenshotFailed(reason)),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => {
                self.state.lock().await.pending_screenshot = None;
                Err(ClientError::ReceiveFailed(
                    "screenshot request timed out".into(),
                ))
            }
        }
    }

    /// Requests a fresh snapshot from the app and waits for it.
    pub async fn request_snapshot(&self) -> Result<WidgetSnapshot, ClientError> {
        let (tx, rx) = oneshot::channel();

        {
            let mut state = self.state.lock().await;
            state.pending_snapshot = Some(tx);
        }

        // Send RequestSnapshot command
        let cmd = ProtocolMessage::Command(InspectorCommand::RequestSnapshot);
        let json =
            serde_json::to_string(&cmd).map_err(|e| ClientError::SendFailed(e.to_string()))?;
        self.cmd_tx
            .send(json)
            .await
            .map_err(|e| ClientError::SendFailed(e.to_string()))?;

        // Wait for snapshot response (with timeout)
        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(snapshot)) => Ok(snapshot),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => {
                // Timeout — check if we have a cached snapshot
                let state = self.state.lock().await;
                state.snapshot.clone().ok_or(ClientError::NoSnapshot)
            }
        }
    }

    /// Requests the window's content origin and size from the running app.
    pub async fn get_window_info(&self) -> Result<WindowInfo, ClientError> {
        let (tx, rx) = oneshot::channel();

        {
            let mut state = self.state.lock().await;
            state.pending_window_info = Some(tx);
        }

        let cmd = ProtocolMessage::Command(InspectorCommand::RequestWindowInfo);
        let json =
            serde_json::to_string(&cmd).map_err(|e| ClientError::SendFailed(e.to_string()))?;
        self.cmd_tx
            .send(json)
            .await
            .map_err(|e| ClientError::SendFailed(e.to_string()))?;

        match tokio::time::timeout(REPLY_TIMEOUT, rx).await {
            Ok(Ok(info)) => Ok(info),
            Ok(Err(_)) => Err(ClientError::ReceiveFailed("channel closed".into())),
            Err(_) => Err(ClientError::ReceiveFailed(
                "window info request timed out".into(),
            )),
        }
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

/// Returns the center point of a widget's bounds [x, y, w, h].
pub fn element_center(bounds: &[f32; 4]) -> (f32, f32) {
    (bounds[0] + bounds[2] / 2.0, bounds[1] + bounds[3] / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> WidgetSnapshot {
        WidgetSnapshot {
            id: 1,
            type_name: "Column".into(),
            display_label: "root".into(),
            bounds: [0.0, 0.0, 400.0, 300.0],
            padding: [0.0; 4],
            margin: [0.0; 4],
            children: vec![
                WidgetSnapshot {
                    id: 2,
                    type_name: "Button".into(),
                    display_label: "Save".into(),
                    bounds: [10.0, 10.0, 100.0, 40.0],
                    padding: [4.0, 8.0, 4.0, 8.0],
                    margin: [0.0; 4],
                    children: vec![],
                    ..Default::default()
                },
                WidgetSnapshot {
                    id: 3,
                    type_name: "Button".into(),
                    display_label: "Cancel".into(),
                    bounds: [120.0, 10.0, 100.0, 40.0],
                    padding: [4.0, 8.0, 4.0, 8.0],
                    margin: [0.0; 4],
                    children: vec![],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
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
