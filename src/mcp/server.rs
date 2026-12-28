//! MCP server exposing Lumina inspection and interaction tools.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify};

use super::app_launcher::AppLauncher;
use super::screenshot::{self, WindowRegion};
use super::ws_client::{self, DevToolsClient};
use lumina::tools::ContinuityReport;

use crate::protocol::{SyntheticInput, WidgetSnapshot};

const DEFAULT_WS_URL: &str = "ws://127.0.0.1:9229";

/// Identifies a UI target by widget ID, accessibility label, or explicit
/// logical window-content coordinates.
#[derive(Debug, Default, Clone, PartialEq, Deserialize, serde::Serialize, JsonSchema)]
pub struct ElementTarget {
    /// Element ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<u64>,
    /// Element label to search for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// X in logical pixels from the left of the window content area (the
    /// same space as `list_elements` bounds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    /// Y in logical pixels from the top of the window content area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
}

impl ElementTarget {
    fn as_ref(&self) -> TargetRef<'_> {
        TargetRef {
            element_id: self.element_id,
            label: self.label.as_deref(),
            x: self.x,
            y: self.y,
        }
    }
}

#[derive(Clone, Copy)]
struct TargetRef<'a> {
    element_id: Option<u64>,
    label: Option<&'a str>,
    x: Option<f32>,
    y: Option<f32>,
}

impl TargetRef<'_> {
    fn is_specified(self) -> bool {
        self.element_id.is_some() || self.label.is_some() || self.x.is_some() || self.y.is_some()
    }
}

/// Parameters for the `connect` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectParams {
    /// WebSocket URL (default: ws://127.0.0.1:9229).
    pub url: Option<String>,
}

/// Parameters for the `listen` MCP tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ListenParams {
    /// Local TCP port to bind (default: `9229`; pass `0` for an ephemeral port).
    pub port: Option<u16>,
    /// Local host interface to bind (default: `"127.0.0.1"`, loopback only).
    pub host: Option<String>,
    /// Wait for the first browser WASM app to connect before returning (default: `true`).
    /// Set `false` to bind immediately and return so you can launch/open the browser next;
    /// the background listener stays bound and automatically re-attaches across page reloads.
    pub wait: Option<bool>,
    /// Seconds to wait when `wait` is `true` (default: `30`).
    pub timeout_secs: Option<u64>,
}

/// Parameters for the `launch` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct LaunchParams {
    /// Name of a Lumina example to run (mutually exclusive with `bin`).
    /// Runs `cargo run --example <name>`.
    pub example: Option<String>,
    /// Name of a cargo binary target to run (mutually exclusive with `example`).
    /// Runs `cargo run --bin <name>`. If neither `example` nor `bin` is set,
    /// runs the crate's default binary.
    pub bin: Option<String>,
    /// Seconds to wait for devtools (default: 30).
    pub timeout_secs: Option<u64>,
    /// Cargo features to enable (e.g., "devtools", "example-scenes,devtools", or "devtools,profiler").
    pub features: Option<String>,
    /// Project directory override. Useful when targeting a different project
    /// (e.g., lumina-ui, lumina-builder, or a git worktree) that hosts
    /// `DevToolsServer` under `devtools` (raw `lumina` examples do not). If
    /// omitted, uses `LUMINA_PROJECT_DIR` or defaults to `../lumina-ui`.
    pub project_dir: Option<String>,
    /// DevTools WebSocket port override (propagated via `LUMINA_DEVTOOLS_PORT`).
    /// When omitted, connects on the active URL (default `ws://127.0.0.1:9229`).
    pub port: Option<u16>,
}

/// Parameters for the `click` MCP tool.
#[derive(Debug, Default, Deserialize, serde::Serialize, JsonSchema)]
pub struct ClickParams {
    /// Target element or coordinates to click.
    #[serde(flatten)]
    pub target: ElementTarget,
    /// Mouse button: "left" (default), "right", or "middle".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
}

/// Parameters for the `drag` MCP tool.
#[derive(Debug, Default, Deserialize, serde::Serialize, JsonSchema)]
pub struct DragParams {
    /// Starting element ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_element_id: Option<u64>,
    /// Starting element label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_label: Option<String>,
    /// Starting X in logical pixels from the left of the window content area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_x: Option<f32>,
    /// Starting Y in logical pixels from the top of the window content area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_y: Option<f32>,
    /// Ending element ID (alternative to `to_label`, `to_x`/`to_y`, or `dx`/`dy`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_element_id: Option<u64>,
    /// Ending element label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_label: Option<String>,
    /// Ending X in logical pixels from the left of the window content area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_x: Option<f32>,
    /// Ending Y in logical pixels from the top of the window content area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_y: Option<f32>,
    /// Horizontal drag delta in logical pixels from the start point (alternative to `to_*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dx: Option<f32>,
    /// Vertical drag delta in logical pixels from the start point (alternative to `to_*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dy: Option<f32>,
    /// Mouse button: "left" (default), "right", or "middle".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button: Option<String>,
    /// Number of intermediate pointer-move steps (default: 10, clamped to 1..=60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
}

impl DragParams {
    fn start_target(&self) -> TargetRef<'_> {
        TargetRef {
            element_id: self.from_element_id,
            label: self.from_label.as_deref(),
            x: self.from_x,
            y: self.from_y,
        }
    }

    fn end_target(&self) -> TargetRef<'_> {
        TargetRef {
            element_id: self.to_element_id,
            label: self.to_label.as_deref(),
            x: self.to_x,
            y: self.to_y,
        }
    }
}

/// Parameters for the `hover` MCP tool.
#[derive(Debug, Default, Deserialize, serde::Serialize, JsonSchema)]
pub struct HoverParams {
    /// Target element or coordinates to hover over.
    #[serde(flatten)]
    pub target: ElementTarget,
}

/// Parameters for the `type_text` MCP tool.
#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
pub struct TypeTextParams {
    /// The text string to type.
    pub text: String,
}

/// Parameters for the `press_key` MCP tool.
#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
pub struct PressKeyParams {
    /// Key name: enter, tab, escape, space, backspace, delete, up, down, left, right, home, end, pageup, pagedown, f1-f12, or a single character.
    pub key: String,
    /// Optional modifier keys to hold: "shift", "ctrl", "alt"/"option", "cmd"/"meta"/"super", or "primary".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<Vec<String>>,
}

/// Parameters for the `scroll` MCP tool.
#[derive(Debug, Default, Deserialize, serde::Serialize, JsonSchema)]
pub struct ScrollParams {
    /// Horizontal wheel lines (positive = left, winit's convention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dx: Option<i32>,
    /// Vertical wheel lines (positive = up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dy: Option<i32>,
    /// Optional target element or coordinates to scroll over (moves the pointer there first).
    #[serde(flatten)]
    pub target: ElementTarget,
}

/// Parameters for the `select_window` MCP tool.
#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
pub struct SelectWindowParams {
    /// Stable window ID to target (from `list_windows`, e.g. `"primary"` or `"window-2"`).
    pub window_id: String,
}

/// Parameters for the `list_elements` MCP tool.
#[derive(Debug, Default, Deserialize, serde::Serialize, JsonSchema)]
pub struct ListElementsParams {
    /// Optional window ID to target before reading the widget tree (from `list_windows`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
}

/// Parameters for the `screenshot` MCP tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ScreenshotParams {
    /// Maximum image width in pixels. The image is downscaled (preserving
    /// aspect ratio) if wider than this. Set to 0 to disable downscaling.
    /// Default: 800.
    pub max_width: Option<u32>,
    /// JPEG quality (1–100). Default: 75.
    pub quality: Option<u8>,
    /// Output format: "jpeg" (default) or "png".
    pub format: Option<String>,
    /// Capture the full screen instead of just the app window. Default: false.
    pub full_screen: Option<bool>,
    /// Optional window ID to select before capturing that window's swapchain
    /// frame (from `list_windows`). Ignored when `full_screen` is `true`
    /// (which captures the entire OS display showing all open windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
}

/// Parameters for the `resize` MCP tool.
#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
pub struct ResizeParams {
    /// Target window content width in logical pixels.
    pub width: f32,
    /// Target window content height in logical pixels.
    pub height: f32,
    /// Maximum milliseconds to wait for the size to settle (default: 3000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Parameters for the `wait_for_idle` MCP tool.
#[derive(Debug, Default, Deserialize, serde::Serialize, JsonSchema)]
pub struct WaitForIdleParams {
    /// Maximum wait time in milliseconds (default: 5000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Parameters for the `check_continuity` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct CheckContinuityParams {
    /// The interaction to check: one `click`, `hover`, `type_text`,
    /// `press_key` or `scroll` step, written as in `batch`.
    pub interaction: BatchAction,
    /// How long to let the UI settle after the interaction, in milliseconds
    /// (default: 5000).
    pub timeout_ms: Option<u64>,
}

/// Parameters for the `get_frame_stats` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct FrameStatsParams {
    /// Number of frames to capture (default: 60).
    pub frame_count: Option<u32>,
    /// Optional path to write the raw per-frame `WireFrameCapture` JSON array.
    pub output_json_path: Option<String>,
}

/// Parameters for the `set_debug_overlay` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetDebugOverlayParams {
    /// Mode: "none", "z_index", "render_layer", "material_id", "wireframe".
    pub mode: String,
}

/// Parameters for the `get_tracing_snapshot` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct TracingSnapshotParams {
    /// Duration to capture in milliseconds (default: 1000).
    pub duration_ms: Option<u64>,
    /// Minimum tracing level: "trace", "debug", "info" (default: "debug").
    pub level: Option<String>,
    /// Target filter prefix (default: "lumina").
    pub target: Option<String>,
}

/// Parameters for the `capture_trace` MCP tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct CaptureTraceParams {
    /// `"dump"` snapshots the live flight-recorder ring immediately (default);
    /// `"record"` clears/arms the ring, records for `duration_ms`, then stops and pulls.
    pub mode: Option<String>,
    /// Recording duration in milliseconds when `mode == "record"` (default: 1000).
    pub duration_ms: Option<u64>,
    /// Optional filesystem path to save the `.lumina-trace` capture for visual
    /// inspection in Lumina Builder or `try-trace.html`.
    pub save_path: Option<String>,
    /// When `true`, scrubs dynamic string payloads (`TraceCapture::redact_strings`)
    /// before saving to `save_path` (default: `false`).
    pub redact: Option<bool>,
    /// Maximum number of top span hotspots to include in the returned summary (default: 10).
    pub top_spans: Option<usize>,
}

/// Parameters for the `summarize_trace` MCP tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SummarizeTraceParams {
    /// Optional path to a `.lumina-trace` file. If omitted, summarizes the last
    /// trace captured via `capture_trace`.
    pub path: Option<String>,
    /// Optional path to a baseline `.lumina-trace` file for A/B diff comparison.
    pub baseline_path: Option<String>,
    /// Maximum number of top span hotspots to include (default: 10).
    pub top_spans: Option<usize>,
}

/// Parameters for the `inspect_trace_frame` MCP tool.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct InspectTraceFrameParams {
    /// Zero-based frame index to inspect. When omitted, selects the slowest
    /// (worst) frame in the session.
    pub frame_index: Option<usize>,
    /// Optional path to a `.lumina-trace` file. If omitted, inspects the last
    /// trace captured via `capture_trace`.
    pub path: Option<String>,
    /// Optional substring filter applied to span names and targets.
    pub span_filter: Option<String>,
}

/// One step inside a [`BatchParams`] sequence.
#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
#[non_exhaustive]
pub enum BatchAction {
    /// Click on an element by ID, label, or coordinates.
    Click(ClickParams),
    /// Press, drag across intermediate frames, and release.
    Drag(DragParams),
    /// Hover over an element by ID, label, or coordinates.
    Hover(HoverParams),
    /// Type a text string.
    TypeText(TypeTextParams),
    /// Press a key with optional modifier keys.
    PressKey(PressKeyParams),
    /// Scroll the mouse wheel, optionally over an element or position.
    Scroll(ScrollParams),
    /// Resize the app window to a target content size in logical pixels.
    /// Set `wait_for_settle` to `false` during live-resize profiling sweeps
    /// to fire the resize request without waiting for the WM size to settle.
    Resize {
        /// Target dimensions and optional settle timeout.
        #[serde(flatten)]
        params: ResizeParams,
        /// Whether to wait for the window manager size to settle (default: `true`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_for_settle: Option<bool>,
    },
    /// Take a screenshot (window only, no full_screen option).
    Screenshot {
        /// Maximum output width in pixels (`0` disables downscaling; default: `800`).
        max_width: Option<u32>,
        /// JPEG quality 1–100 (default: `75`).
        quality: Option<u8>,
        /// Output format: `"jpeg"` (default) or `"png"`.
        format: Option<String>,
        /// Optional window ID to select before capturing its swapchain frame.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
    },
    /// Wait for UI to settle.
    WaitForIdle(WaitForIdleParams),
    /// Perform one interaction and report what it moved discontinuously.
    CheckContinuity {
        /// Interaction step (`click`, `drag`, `hover`, `type_text`, `press_key`, or `scroll`).
        interaction: Box<BatchAction>,
        /// Maximum settle wait time in milliseconds (default: `5000`).
        timeout_ms: Option<u64>,
    },
    /// Get the element tree.
    ListElements {
        /// Optional window ID to select before reading the element tree.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
    },
    /// List open application windows and the active devtools target.
    ListWindows {},
    /// Switch the active devtools target to another open window.
    SelectWindow(SelectWindowParams),
    /// Pause execution (capped at 5000ms).
    Sleep {
        /// Milliseconds to sleep (clamped to `5000`).
        ms: u64,
    },
}

/// Parameters for the `batch` MCP tool.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Sequence of actions to execute in order.
    pub actions: Vec<BatchAction>,
    /// If true, continue executing remaining actions after an error (default: false).
    pub continue_on_error: Option<bool>,
    /// If true, enable frame capture across the entire batch and append render
    /// and CPU/GPU profiling statistics (p50/p95/p99) for every frame rendered
    /// while the actions ran.
    pub capture_frames: Option<bool>,
    /// Optional path to write the raw captured `WireFrameCapture` JSON array
    /// (implies `capture_frames = true`).
    pub output_json_path: Option<String>,
}

enum BatchStepResult {
    Text(String),
    Image { base64: String, mime: &'static str },
    Error(String),
}

fn batch_action_name(action: &BatchAction) -> &'static str {
    match action {
        BatchAction::Click(_) => "click",
        BatchAction::Drag(_) => "drag",
        BatchAction::Hover(_) => "hover",
        BatchAction::TypeText(_) => "type_text",
        BatchAction::PressKey(_) => "press_key",
        BatchAction::Scroll(_) => "scroll",
        BatchAction::Resize { .. } => "resize",
        BatchAction::Screenshot { .. } => "screenshot",
        BatchAction::WaitForIdle(_) => "wait_for_idle",
        BatchAction::CheckContinuity { .. } => "check_continuity",
        BatchAction::ListElements { .. } => "list_elements",
        BatchAction::ListWindows {} => "list_windows",
        BatchAction::SelectWindow(_) => "select_window",
        BatchAction::Sleep { .. } => "sleep",
    }
}

fn parse_mouse_button(button: Option<&str>) -> Result<u8, String> {
    match button.map(str::to_lowercase).as_deref() {
        None | Some("left") => Ok(0),
        Some("right") => Ok(1),
        Some("middle") => Ok(2),
        Some("back") => Ok(3),
        Some("forward") => Ok(4),
        Some(other) => Err(format!(
            "unrecognized mouse button \"{other}\" (use \"left\", \"right\", or \"middle\")"
        )),
    }
}

/// MCP server handling tool calls against a connected Lumina app.
#[derive(Clone)]
pub struct LuminaMcpServer {
    ws_client: Arc<Mutex<Option<DevToolsClient>>>,
    launcher: Arc<Mutex<AppLauncher>>,
    ws_url: Arc<Mutex<String>>,
    listener_task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    browser_connected: Arc<Notify>,
    last_trace_session: Arc<Mutex<Option<crate::trace::TraceSession>>>,
    tool_router: ToolRouter<Self>,
}

impl Default for LuminaMcpServer {
    fn default() -> Self {
        Self::new()
    }
}

impl LuminaMcpServer {
    /// Creates a new disconnected [`LuminaMcpServer`] configured for the default devtools URL.
    pub fn new() -> Self {
        Self {
            ws_client: Arc::new(Mutex::new(None)),
            launcher: Arc::new(Mutex::new(AppLauncher::new())),
            ws_url: Arc::new(Mutex::new(DEFAULT_WS_URL.to_string())),
            listener_task: Arc::new(Mutex::new(None)),
            browser_connected: Arc::new(Notify::new()),
            last_trace_session: Arc::new(Mutex::new(None)),
            tool_router: Self::tool_router(),
        }
    }

    async fn stop_listener(&self) {
        if let Some(handle) = self.listener_task.lock().await.take() {
            handle.abort();
        }
    }

    /// Ensures a WebSocket connection exists and returns a locked guard to the
    /// connected [`DevToolsClient`].
    async fn connected_client(
        &self,
    ) -> Result<tokio::sync::MappedMutexGuard<'_, DevToolsClient>, String> {
        let listening = self.listener_task.lock().await.is_some();
        if listening {
            // If the browser tab is still connecting or reloading, wait briefly
            // for the active listener task to accept the incoming socket.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let notified = self.browser_connected.notified();
                {
                    let guard = self.ws_client.lock().await;
                    if guard.as_ref().is_some_and(|c| !c.is_closed()) {
                        return tokio::sync::MutexGuard::try_map(guard, |opt| opt.as_mut())
                            .map_err(|_| "Not connected".to_string());
                    }
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    let url = self.ws_url.lock().await.clone();
                    return Err(format!(
                        "Listening on {url}, but no browser app is currently connected"
                    ));
                }
                let _ = tokio::time::timeout(remaining, notified).await;
            }
        }

        let mut guard = self.ws_client.lock().await;
        if guard.as_ref().is_none_or(DevToolsClient::is_closed) {
            let url = self.ws_url.lock().await.clone();
            let client = DevToolsClient::connect(&url)
                .await
                .map_err(|e| format!("Failed to connect to {url}: {e}"))?;
            *guard = Some(client);
        }
        tokio::sync::MutexGuard::try_map(guard, |opt| opt.as_mut())
            .map_err(|_| "Not connected".to_string())
    }

    /// Resolves an element, label, or explicit position to a point in the
    /// window's content area, in logical pixels — the space `list_elements`
    /// reports bounds in and the space injected input is delivered in. No
    /// screen coordinates are involved, so this works on Wayland, which
    /// never tells a client where its window is.
    async fn resolve_point(&self, target: TargetRef<'_>) -> Result<(f32, f32), String> {
        self.resolve_optional_point(target)
            .await?
            .ok_or_else(|| "Provide element_id, label, or x/y coordinates".to_string())
    }

    /// Like [`resolve_point`](Self::resolve_point), but `Ok(None)` when no
    /// target was given at all.
    async fn resolve_optional_point(
        &self,
        target: TargetRef<'_>,
    ) -> Result<Option<(f32, f32)>, String> {
        match (target.element_id, target.label) {
            (Some(id), _) => {
                let client = self.connected_client().await?;
                let snapshot = client.get_snapshot().await.map_err(|e| e.to_string())?;
                let el = ws_client::find_element(&snapshot, id)
                    .ok_or_else(|| format!("Element {id} not found"))?;
                return Ok(Some(ws_client::element_center(&el.bounds)));
            }
            (None, Some(lbl)) => {
                let client = self.connected_client().await?;
                let snapshot = client.get_snapshot().await.map_err(|e| e.to_string())?;
                let el = ws_client::find_element_by_label(&snapshot, lbl)
                    .ok_or_else(|| format!("No element matching \"{lbl}\""))?;
                return Ok(Some(ws_client::element_center(&el.bounds)));
            }
            (None, None) => {}
        }

        match (target.x, target.y) {
            (Some(x), Some(y)) => Ok(Some((x, y))),
            (None, None) => Ok(None),
            _ => Err("Provide both x and y".into()),
        }
    }

    /// Replays input into the app and waits for the frame that dispatched it.
    async fn inject(&self, input: SyntheticInput) -> Result<(), String> {
        let client = self.connected_client().await?;
        client.inject_input(input).await.map_err(|e| e.to_string())
    }

    /// Captures the app window as PNG, optionally selecting `window_id` first.
    ///
    /// The app reads its own frame back first — exact window content on
    /// every platform. If `window_id` is explicitly specified and rejected by
    /// the app (e.g. unknown window ID), returns that error immediately rather
    /// than falling back to OS capture. Otherwise, if swapchain readback fails,
    /// the OS captures the screen instead: cropped to the window when the app
    /// can report its position (X11, macOS), the full screen otherwise.
    async fn capture_window_png(&self, window_id: Option<&str>) -> Result<Vec<u8>, String> {
        let mut failures = Vec::new();
        let region = {
            let client = self.connected_client().await?;
            if let Some(id) = window_id {
                client.select_window(id).await.map_err(|e| e.to_string())?;
            }
            match client.capture_screenshot().await {
                Ok(png) => return Ok(png),
                Err(e) => failures.push(format!("app frame readback: {e}")),
            }
            client
                .get_window_info()
                .await
                .ok()
                .map(|info| WindowRegion {
                    x: info.content_x,
                    y: info.content_y,
                    width: info.content_width,
                    height: info.content_height,
                    scale_factor: info.scale_factor,
                })
        };

        let os_capture = match region {
            Some(region) => screenshot::capture_window_region(region).await,
            None => screenshot::capture_screen().await,
        };
        os_capture.map_err(|e| {
            failures.push(format!("OS capture: {e}"));
            failures.join("; ")
        })
    }

    /// Encodes a captured PNG for the agent — downscaled and JPEG by default —
    /// returning the base64 payload and its MIME type.
    fn encode_for_agent(
        png: Vec<u8>,
        max_width: Option<u32>,
        quality: Option<u8>,
        format: Option<&str>,
    ) -> Result<(String, &'static str), String> {
        let max_width = match max_width {
            Some(0) => None,
            Some(w) => Some(w),
            None => Some(800),
        };
        let quality = match format {
            Some("png") => None,
            _ => Some(quality.unwrap_or(75)),
        };
        let processed = screenshot::process_image(png, max_width, quality)
            .map_err(|e| format!("image processing failed: {e}"))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&processed.bytes);
        Ok((b64, processed.mime_type))
    }

    async fn execute_batch_step(&self, action: &BatchAction) -> BatchStepResult {
        match action {
            BatchAction::Click(params) => match self.click_at(params).await {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::Drag(params) => match self.drag_from_to(params).await {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::Hover(params) => match self.hover_at(params).await {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::TypeText(params) => match self.type_string(&params.text).await {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::PressKey(params) => match self.press(params).await {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::Scroll(params) => match self.scroll_by(params).await {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::Resize {
                params,
                wait_for_settle,
            } => match self
                .resize_window(
                    params.width,
                    params.height,
                    params.timeout_ms,
                    wait_for_settle.unwrap_or(true),
                )
                .await
            {
                Ok(msg) => BatchStepResult::Text(msg),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::Screenshot {
                max_width,
                quality,
                format,
                window_id,
            } => {
                // Always the window (no full_screen in batch).
                let png = match self.capture_window_png(window_id.as_deref()).await {
                    Ok(png) => png,
                    Err(e) => return BatchStepResult::Error(format!("screenshot failed: {e}")),
                };
                match Self::encode_for_agent(png, *max_width, *quality, format.as_deref()) {
                    Ok((base64, mime)) => BatchStepResult::Image { base64, mime },
                    Err(e) => BatchStepResult::Error(e),
                }
            }

            BatchAction::WaitForIdle(params) => {
                match self.wait_until_idle(idle_timeout(params.timeout_ms)).await {
                    Ok(elapsed) => {
                        BatchStepResult::Text(format!("settled in {}ms", elapsed.as_millis()))
                    }
                    Err(e) => BatchStepResult::Error(e),
                }
            }

            BatchAction::CheckContinuity {
                interaction,
                timeout_ms,
            } => match self
                .check_continuity_of(interaction, idle_timeout(*timeout_ms))
                .await
            {
                Ok(report) => BatchStepResult::Text(report),
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::ListElements { window_id } => {
                let client = match self.connected_client().await {
                    Ok(c) => c,
                    Err(e) => return BatchStepResult::Error(e),
                };
                if let Some(id) = window_id.as_deref()
                    && let Err(e) = client.select_window(id).await
                {
                    return BatchStepResult::Error(format!(
                        "failed to select window \"{id}\": {e}"
                    ));
                }
                match client.get_snapshot().await {
                    Ok(snapshot) => {
                        BatchStepResult::Text(format!("\n{}", format_tree(&snapshot, 0)))
                    }
                    Err(e) => BatchStepResult::Error(format!("failed to get tree: {e}")),
                }
            }

            BatchAction::ListWindows {} => {
                let client = match self.connected_client().await {
                    Ok(c) => c,
                    Err(e) => return BatchStepResult::Error(e),
                };
                match client.list_windows().await {
                    Ok(list) => BatchStepResult::Text(format!("\n{}", format_window_list(&list))),
                    Err(e) => BatchStepResult::Error(format!("failed to list windows: {e}")),
                }
            }

            BatchAction::SelectWindow(params) => {
                let client = match self.connected_client().await {
                    Ok(c) => c,
                    Err(e) => return BatchStepResult::Error(e),
                };
                match client.select_window(&params.window_id).await {
                    Ok(id) => BatchStepResult::Text(format!("selected window \"{id}\"")),
                    Err(e) => BatchStepResult::Error(format!(
                        "failed to select window \"{}\": {e}",
                        params.window_id
                    )),
                }
            }

            BatchAction::Sleep { ms } => {
                let capped = (*ms).min(5000);
                tokio::time::sleep(Duration::from_millis(capped)).await;
                BatchStepResult::Text(format!("slept {capped}ms"))
            }
        }
    }
}

/// The settle timeout a tool was given, or the default.
fn idle_timeout(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(timeout_ms.unwrap_or(5000))
}

impl LuminaMcpServer {
    /// Requests a window content resize in logical pixels.
    ///
    /// When `wait_for_settle` is `true`, polls until the window manager settles
    /// (at target or clamped). When `false`, dispatches the resize request and
    /// returns immediately so live-resize sweeps can drive rapid intermediate
    /// frames without 100ms polling stalls.
    async fn resize_window(
        &self,
        w: f32,
        h: f32,
        timeout_ms: Option<u64>,
        wait_for_settle: bool,
    ) -> Result<String, String> {
        if !w.is_finite()
            || !h.is_finite()
            || !(1.0..=16384.0).contains(&w)
            || !(1.0..=16384.0).contains(&h)
        {
            return Err(format!(
                "Invalid size {w}x{h}: width and height must be between 1 and 16384 logical pixels"
            ));
        }

        let client = self.connected_client().await?;

        if !wait_for_settle {
            client
                .send_command(crate::protocol::InspectorCommand::Resize {
                    width: w,
                    height: h,
                })
                .await
                .map_err(|e| format!("Failed to send resize command: {e}"))?;
            return Ok(format!("Requested resize to {w:.0}x{h:.0} logical px"));
        }

        let logical = |info: &ws_client::WindowInfo| {
            (
                info.content_width as f64 / info.scale_factor,
                info.content_height as f64 / info.scale_factor,
            )
        };
        let close = |a: f64, b: f64| (a - b).abs() <= 1.0;

        let initial = client.get_window_info().await.ok().map(|i| logical(&i));

        client
            .send_command(crate::protocol::InspectorCommand::Resize {
                width: w,
                height: h,
            })
            .await
            .map_err(|e| format!("Failed to send resize command: {e}"))?;

        let timeout = Duration::from_millis(timeout_ms.unwrap_or(3000));
        let start = tokio::time::Instant::now();
        let mut prev: Option<(f64, f64)> = None;
        let mut stable_polls = 0u32;

        let outcome = loop {
            tokio::time::sleep(Duration::from_millis(100)).await;

            let info = match client.get_window_info().await {
                Ok(info) => info,
                Err(e) => {
                    if start.elapsed() >= timeout {
                        break Err(format!(
                            "Window info unavailable while waiting for resize: {e}"
                        ));
                    }
                    continue;
                }
            };
            let (lw, lh) = logical(&info);

            match prev {
                Some((pw, ph)) if close(lw, pw) && close(lh, ph) => stable_polls += 1,
                _ => stable_polls = 0,
            }
            prev = Some((lw, lh));

            let at_target = close(lw, w as f64) && close(lh, h as f64);

            // Require consecutive matching readings even at the target: the
            // window manager can revise a granted size asynchronously (e.g.
            // macOS enforcing its minimum after initially reporting the
            // requested size), and a single reading would report that lie.
            if at_target && stable_polls >= 2 {
                break Ok((lw, lh, true));
            }

            // Only treat a repeated reading as "settled away from target"
            // once the size has moved off its initial value — otherwise the
            // pre-resize size would be mistaken for a clamped result.
            let moved = match initial {
                Some((iw, ih)) => !(close(lw, iw) && close(lh, ih)),
                None => true,
            };
            if !at_target && moved && stable_polls >= 3 {
                break Ok((lw, lh, false));
            }

            if start.elapsed() >= timeout {
                if moved || at_target {
                    break Ok((lw, lh, at_target));
                }
                break Err(format!(
                    "Window size did not change from {:.0}x{:.0} within {}ms — the request may have been \
                     clamped to the current size (e.g. by min_inner_size) or ignored",
                    lw,
                    lh,
                    timeout.as_millis()
                ));
            }
        };

        match outcome {
            Ok((lw, lh, at_target)) if at_target => {
                Ok(format!("Resized to {lw:.0}x{lh:.0} logical px"))
            }
            Ok((lw, lh, _)) => Ok(format!(
                "Requested {w:.0}x{h:.0}, settled at {lw:.0}x{lh:.0} logical px (clamped by the window manager)"
            )),
            Err(e) => Err(e),
        }
    }

    /// Polls widget snapshots until two in a row match, meaning the UI has
    /// settled, and returns how long that took.
    async fn wait_until_idle(&self, timeout: Duration) -> Result<Duration, String> {
        let client = self.connected_client().await?;
        let start = tokio::time::Instant::now();

        let mut last_json = String::new();
        while start.elapsed() < timeout {
            let snapshot = client
                .request_snapshot()
                .await
                .map_err(|e| format!("snapshot error: {e}"))?;
            let json = serde_json::to_string(&snapshot).unwrap_or_default();
            if json == last_json && !last_json.is_empty() {
                return Ok(start.elapsed());
            }
            last_json = json;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err(format!("timed out after {}ms", timeout.as_millis()))
    }

    /// Records the app's painted regions around one interaction and returns
    /// the interaction's result followed by the continuity report.
    async fn check_continuity_of(
        &self,
        interaction: &BatchAction,
        timeout: Duration,
    ) -> Result<String, String> {
        if !matches!(
            interaction,
            BatchAction::Click(_)
                | BatchAction::Drag(_)
                | BatchAction::Hover(_)
                | BatchAction::TypeText(_)
                | BatchAction::PressKey(_)
                | BatchAction::Scroll(_)
        ) {
            return Err(format!(
                "check_continuity wraps one interaction (click, drag, hover, type_text, press_key \
                 or scroll), not {}",
                batch_action_name(interaction)
            ));
        }

        self.start_continuity().await?;

        // Boxed: the interaction runs through the batch executor, which is
        // itself where a check_continuity step arrives from.
        let performed = match Box::pin(self.execute_batch_step(interaction)).await {
            BatchStepResult::Text(msg) => msg,
            BatchStepResult::Image { .. } => "ok".to_string(),
            BatchStepResult::Error(e) => {
                // Close the recording so the next check starts clean.
                let _ = self.stop_continuity().await;
                return Err(format!("{} failed: {e}", batch_action_name(interaction)));
            }
        };
        let settled = self.wait_until_idle(timeout).await;
        let report = self.stop_continuity().await?;

        let mut out = format!("{} → {performed}\n{report}", batch_action_name(interaction));
        if let Err(e) = settled {
            out.push_str(&format!(
                "\nThe UI had not settled ({e}); motion still running when the recording \
                 stopped is judged only as far as it got."
            ));
        }
        Ok(out)
    }

    async fn start_continuity(&self) -> Result<(), String> {
        let client = self.connected_client().await?;
        client.start_continuity().await.map_err(|e| e.to_string())
    }

    async fn stop_continuity(&self) -> Result<ContinuityReport, String> {
        let client = self.connected_client().await?;
        client.stop_continuity().await.map_err(|e| e.to_string())
    }

    async fn click_at(&self, params: &ClickParams) -> Result<String, String> {
        let btn = parse_mouse_button(params.button.as_deref())?;
        let (x, y) = self.resolve_point(params.target.as_ref()).await?;
        self.inject(SyntheticInput::Click { x, y, button: btn })
            .await
            .map_err(|e| format!("click failed: {e}"))?;
        Ok(format!("clicked at ({x:.0}, {y:.0})"))
    }

    async fn drag_from_to(&self, params: &DragParams) -> Result<String, String> {
        let btn = parse_mouse_button(params.button.as_deref())?;
        let (x0, y0) = self
            .resolve_point(params.start_target())
            .await
            .map_err(|e| format!("drag start: {e}"))?;
        let to = params.end_target();
        let (x1, y1) = if to.is_specified() {
            self.resolve_point(to)
                .await
                .map_err(|e| format!("drag end: {e}"))?
        } else if params.dx.is_some() || params.dy.is_some() {
            (x0 + params.dx.unwrap_or(0.0), y0 + params.dy.unwrap_or(0.0))
        } else {
            return Err(
                "drag end: specify to_element_id, to_label, to_x/to_y, or dx/dy".to_string(),
            );
        };
        let steps = params.steps.unwrap_or(10).clamp(1, 60);

        self.inject(SyntheticInput::PointerDown {
            x: x0,
            y: y0,
            button: btn,
        })
        .await
        .map_err(|e| format!("drag pointer down failed: {e}"))?;

        let mut last = (x0, y0);
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let x = x0 + (x1 - x0) * t;
            let y = y0 + (y1 - y0) * t;
            if let Err(e) = self.inject(SyntheticInput::PointerMove { x, y }).await {
                let _ = self
                    .inject(SyntheticInput::PointerUp {
                        x: last.0,
                        y: last.1,
                        button: btn,
                    })
                    .await;
                return Err(format!("drag step {step}/{steps} failed: {e}"));
            }
            last = (x, y);
        }

        self.inject(SyntheticInput::PointerUp {
            x: x1,
            y: y1,
            button: btn,
        })
        .await
        .map_err(|e| format!("drag pointer up failed: {e}"))?;

        Ok(format!(
            "dragged from ({x0:.0}, {y0:.0}) to ({x1:.0}, {y1:.0}) in {steps} steps"
        ))
    }

    async fn hover_at(&self, params: &HoverParams) -> Result<String, String> {
        let (x, y) = self.resolve_point(params.target.as_ref()).await?;
        self.inject(SyntheticInput::PointerMove { x, y })
            .await
            .map_err(|e| format!("move failed: {e}"))?;
        if let Some(id) = params.target.element_id {
            let client = self.ws_client.lock().await;
            if let Some(c) = client.as_ref() {
                let _ = c.highlight(id).await;
            }
        }
        Ok(format!("moved to ({x:.0}, {y:.0})"))
    }

    async fn type_string(&self, text: &str) -> Result<String, String> {
        self.inject(SyntheticInput::Text {
            text: text.to_string(),
        })
        .await
        .map_err(|e| format!("type failed: {e}"))?;
        Ok(format!("typed \"{text}\""))
    }

    async fn press(&self, params: &PressKeyParams) -> Result<String, String> {
        let modifiers = params.modifiers.as_deref().unwrap_or(&[]);
        self.inject(SyntheticInput::KeyPress {
            key: params.key.clone(),
            modifiers: modifiers.to_vec(),
        })
        .await
        .map_err(|e| format!("key press failed: {e}"))?;
        if modifiers.is_empty() {
            Ok(format!("pressed {}", params.key))
        } else {
            Ok(format!("pressed {}+{}", modifiers.join("+"), params.key))
        }
    }

    async fn scroll_by(&self, params: &ScrollParams) -> Result<String, String> {
        let dx = params.dx.unwrap_or(0);
        let dy = params.dy.unwrap_or(0);
        let at = self.resolve_optional_point(params.target.as_ref()).await?;
        self.inject(SyntheticInput::Scroll {
            x: at.map(|p| p.0),
            y: at.map(|p| p.1),
            lines_x: dx as f32,
            lines_y: dy as f32,
        })
        .await
        .map_err(|e| format!("scroll failed: {e}"))?;
        Ok(match at {
            Some((x, y)) => format!("scrolled dx={dx}, dy={dy} at ({x:.0}, {y:.0})"),
            None => format!("scrolled dx={dx}, dy={dy}"),
        })
    }
}

fn format_window_list(list: &ws_client::WindowList) -> String {
    use std::fmt::Write as _;

    if list.windows.is_empty() {
        return "No open windows reported.".to_string();
    }

    let selected = list.selected_window_id.as_deref().unwrap_or("none");
    let mut out = format!(
        "Windows ({} open, active target: {selected}):\n",
        list.windows.len()
    );
    for w in &list.windows {
        let _ = write!(out, "- {}", w.id);
        if w.is_primary {
            out.push_str(" [primary]");
        }
        if w.is_focused {
            out.push_str(" [focused]");
        }
        if list.selected_window_id.as_deref() == Some(w.id.as_str()) {
            out.push_str(" [selected]");
        }
        if !w.title.is_empty() {
            let _ = write!(out, " \"{}\"", w.title);
        }
        if w.width > 0 && w.height > 0 && w.scale_factor > 0.0 && w.scale_factor.is_finite() {
            let lw = f64::from(w.width) / w.scale_factor;
            let lh = f64::from(w.height) / w.scale_factor;
            let _ = writeln!(
                out,
                " {}x{} @ {:.2}x ({lw:.0}x{lh:.0} logical)",
                w.width, w.height, w.scale_factor
            );
        } else if w.scale_factor > 0.0 && w.scale_factor.is_finite() {
            let _ = writeln!(out, " {}x{} @ {:.2}x", w.width, w.height, w.scale_factor);
        } else {
            let _ = writeln!(out, " {}x{}", w.width, w.height);
        }
    }
    out
}

fn format_tree(node: &WidgetSnapshot, indent: usize) -> String {
    let prefix = "  ".repeat(indent);
    let [bx, by, bw, bh] = node.bounds;
    let type_badge = WidgetSnapshot::abbreviate_type(&node.type_name);

    // Smart display label: prefer the a11y label, fall back to dimensions
    let display_label = match &node.label {
        Some(lbl) => lbl.clone(),
        None => format_dims(bw, bh),
    };

    let mut s = format!(
        "{prefix}[{}] {} \"{}\" @ ({:.0}, {:.0}, {:.0}x{:.0})",
        node.id, type_badge, display_label, bx, by, bw, bh,
    );

    // Text content hint — quoted, truncated cleanly on a char boundary to 24 chars
    if let Some(text) = &node.text {
        if let Some((cutoff, _)) = text.char_indices().nth(24) {
            let head = text.get(..cutoff).unwrap_or(text);
            s.push_str(&format!(" \"{head}…\""));
        } else {
            s.push_str(&format!(" \"{text}\""));
        }
    }

    // Value (sliders, text fields)
    if let Some(value) = &node.value {
        s.push_str(&format!(" value={value}"));
    }

    // State flags
    if node.disabled == Some(true) {
        s.push_str(" [disabled]");
    }
    if node.selected == Some(true) {
        s.push_str(" [selected]");
    }
    if node.checked == Some(true) {
        s.push_str(" [checked]");
    }
    if node.expanded == Some(true) {
        s.push_str(" [expanded]");
    }
    if node.focused == Some(true) {
        s.push_str(" [focused]");
    }

    s.push('\n');
    for child in &node.children {
        s.push_str(&format_tree(child, indent + 1));
    }
    s
}

/// Tool replies read as sentences; the shared helpers speak in lowercase so
/// batch steps can splice them after an arrow.
fn capitalize(msg: &str) -> String {
    let mut chars = msg.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn format_dims(w: f32, h: f32) -> String {
    format!("{}x{}", fmt_int(w), fmt_int(h))
}

fn fmt_int(v: f32) -> String {
    if (v - v.round()).abs() < 0.1 {
        format!("{:.0}", v.round())
    } else {
        format!("{:.1}", v)
    }
}

fn percentile(sorted: &[f64], q: f64) -> f64 {
    let Some(last_idx) = sorted.len().checked_sub(1) else {
        return 0.0;
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let idx = (last_idx as f64 * q.clamp(0.0, 1.0)).round() as usize;
    sorted
        .get(idx)
        .or_else(|| sorted.last())
        .copied()
        .unwrap_or(0.0)
}

fn summarize_us(samples: &[f64]) -> (f64, f64, f64, f64, f64, f64) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len() as f64;
    let avg = sorted.iter().sum::<f64>() / n;
    let min = sorted.first().copied().unwrap_or(0.0);
    let max = sorted.last().copied().unwrap_or(0.0);
    let p50 = percentile(&sorted, 0.50);
    let p95 = percentile(&sorted, 0.95);
    let p99 = percentile(&sorted, 0.99);
    (p50, p95, p99, avg, min, max)
}

fn write_captures_json(
    path: &str,
    captures: &[crate::protocol::WireFrameCapture],
) -> Result<usize, String> {
    let json = serde_json::to_string(captures)
        .map_err(|e| format!("failed to serialize frame captures: {e}"))?;
    if let Some(parent) = std::path::Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory for {path}: {e}"))?;
    }
    std::fs::write(path, json.as_bytes()).map_err(|e| format!("failed to write {path}: {e}"))?;
    Ok(captures.len())
}

fn format_frame_stats(captures: &[crate::protocol::WireFrameCapture]) -> String {
    let n = captures.len() as f64;
    let avg_quads = captures.iter().map(|c| c.quad_count as f64).sum::<f64>() / n;
    let max_quads = captures.iter().map(|c| c.quad_count).max().unwrap_or(0);
    let avg_text = captures
        .iter()
        .map(|c| c.text_region_count as f64)
        .sum::<f64>()
        / n;
    let avg_rt = captures
        .iter()
        .map(|c| c.render_target_count as f64)
        .sum::<f64>()
        / n;

    let total_draws: Vec<u32> = captures
        .iter()
        .map(|c| c.phases.iter().map(|p| p.draw_calls).sum())
        .collect();
    let avg_draws = total_draws.iter().map(|&d| d as f64).sum::<f64>() / n;
    let min_draws = total_draws.iter().copied().min().unwrap_or(0);
    let max_draws = total_draws.iter().copied().max().unwrap_or(0);

    // GPU timing stats (from frames that have timing data)
    let gpu_totals: Vec<f64> = captures
        .iter()
        .filter_map(|c| c.gpu_timing.as_ref().map(|t| t.gpu_total_us))
        .collect();

    let mut s = format!(
        "Frame stats ({} frames captured):\n\
         \n  Draw calls:        avg={:.1}  min={}  max={}\
         \n  Quads:             avg={:.1}  max={}\
         \n  Text regions:      avg={:.1}\
         \n  Render targets:    avg={:.1}\n",
        captures.len(),
        avg_draws,
        min_draws,
        max_draws,
        avg_quads,
        max_quads,
        avg_text,
        avg_rt,
    );

    // CPU & profiler telemetry (present when app built with `profiler`)
    let profiles: Vec<&crate::protocol::WireFrameProfile> =
        captures.iter().filter_map(|c| c.profile.as_ref()).collect();
    if !profiles.is_empty() {
        let walls: Vec<f64> = profiles.iter().map(|p| p.wall_time_us).collect();
        let (p50, p95, p99, avg, min, max) = summarize_us(&walls);
        s.push_str(&format!(
            "\n  CPU frame time:    p50={p50:.0}us  p95={p95:.0}us  p99={p99:.0}us  avg={avg:.0}us  min={min:.0}us  max={max:.0}us\n"
        ));

        let pn = profiles.len() as f64;
        let mut dmg_fracs: Vec<f64> = profiles
            .iter()
            .map(|p| p.damage_area_fraction as f64 * 100.0)
            .collect();
        dmg_fracs.sort_by(f64::total_cmp);
        let avg_dmg = dmg_fracs.iter().sum::<f64>() / pn;
        let p95_dmg = percentile(&dmg_fracs, 0.95);
        let full_redraws = profiles
            .iter()
            .filter(|p| p.damage_area_fraction >= 0.999)
            .count();
        s.push_str(&format!(
            "  Damage area:       avg={avg_dmg:.1}%  p95={p95_dmg:.1}%  full_redraws={full_redraws}/{}\n",
            profiles.len(),
        ));

        let full_uploads = profiles
            .iter()
            .filter(|p| p.delta_upload.full_upload)
            .count();
        let avg_kb = profiles
            .iter()
            .map(|p| p.delta_upload.bytes_uploaded as f64)
            .sum::<f64>()
            / (pn * 1024.0);
        let total_inst: u64 = profiles
            .iter()
            .map(|p| p.delta_upload.total_instances as u64)
            .sum();
        let dirty_inst: u64 = profiles
            .iter()
            .map(|p| p.delta_upload.dirty_instances as u64)
            .sum();
        let dirty_pct = if total_inst > 0 {
            dirty_inst as f64 * 100.0 / total_inst as f64
        } else {
            0.0
        };
        s.push_str(&format!(
            "  Delta upload:      dirty={dirty_pct:.1}%  avg={avg_kb:.1}KB/frame  full_uploads={full_uploads}/{}\n",
            profiles.len(),
        ));

        let text_stats: Vec<&crate::protocol::WireTextCacheStats> = profiles
            .iter()
            .filter_map(|p| p.text_cache.as_ref())
            .collect();
        if !text_stats.is_empty() {
            let hits: u64 = text_stats.iter().map(|t| t.hits).sum();
            let misses: u64 = text_stats.iter().map(|t| t.misses).sum();
            let stale: u64 = text_stats.iter().map(|t| t.stale_misses).sum();
            let max_entries = text_stats.iter().map(|t| t.entries).max().unwrap_or(0);
            let total = hits + misses;
            let hit_pct = if total > 0 {
                hits as f64 * 100.0 / total as f64
            } else {
                100.0
            };
            s.push_str(&format!(
                "  Text cache:        hit_rate={hit_pct:.1}%  hits={hits}  misses={misses} (stale={stale})  max_entries={max_entries}\n"
            ));
        }

        // Aggregate per-phase CPU spans in first-seen label order.
        let mut phase_order: Vec<String> = Vec::new();
        let mut phase_samples: std::collections::HashMap<String, Vec<f64>> =
            std::collections::HashMap::new();
        for prof in &profiles {
            // Sum repeated spans with the same label within a single frame so
            // per-frame totals are compared cleanly across frames.
            let mut per_frame: std::collections::HashMap<&str, f64> =
                std::collections::HashMap::new();
            for span in &prof.cpu_phases {
                if !phase_samples.contains_key(&span.label) {
                    phase_order.push(span.label.clone());
                    phase_samples.insert(span.label.clone(), Vec::new());
                }
                *per_frame.entry(span.label.as_str()).or_insert(0.0) += span.duration_us;
            }
            for (label, total_us) in per_frame {
                if let Some(vec) = phase_samples.get_mut(label) {
                    vec.push(total_us);
                }
            }
        }
        if !phase_order.is_empty() {
            s.push_str("\nCPU phases (across captured frames):\n");
            for label in &phase_order {
                if let Some(samples) = phase_samples.get(label) {
                    let (p50, p95, _, avg, _, max) = summarize_us(samples);
                    s.push_str(&format!(
                        "  {:<28} n={:<4} p50={:>6.0}us  p95={:>6.0}us  avg={:>6.0}us  max={:>6.0}us\n",
                        label,
                        samples.len(),
                        p50,
                        p95,
                        avg,
                        max,
                    ));
                }
            }
        }
    }

    // GPU timing summary
    if !gpu_totals.is_empty() {
        let (p50, p95, p99, avg, min, max) = summarize_us(&gpu_totals);
        s.push_str(&format!(
            "\n  GPU frame time:    p50={p50:.0}us  p95={p95:.0}us  p99={p99:.0}us  avg={avg:.0}us  min={min:.0}us  max={max:.0}us\n",
        ));
    }

    // Per-phase breakdown from the last capture
    if let Some(last) = captures.last() {
        s.push_str("\nPhases (last frame):\n");
        for phase in &last.phases {
            let gpu_str = phase
                .gpu_us
                .map(|us| format!("  gpu={:.0}us", us))
                .unwrap_or_default();
            s.push_str(&format!(
                "  {} — {} draw calls, {} instances, {}x{}{}\n",
                phase.name,
                phase.draw_calls,
                phase.instances,
                phase.render_target_size.0,
                phase.render_target_size.1,
                gpu_str,
            ));
        }

        // GPU pass breakdown from last frame
        if let Some(ref timing) = last.gpu_timing {
            s.push_str(&format!(
                "\nGPU timeline (last frame, total={:.0}us):\n",
                timing.gpu_total_us,
            ));
            for pass in &timing.passes {
                s.push_str(&format!("  {:<24} {:.0}us\n", pass.label, pass.gpu_us,));
            }
        }
    }
    s
}

fn format_frame_stats_with_export(
    captures: &[crate::protocol::WireFrameCapture],
    output_json_path: Option<&str>,
) -> String {
    let mut report = format_frame_stats(captures);
    if let Some(path) = output_json_path {
        match write_captures_json(path, captures) {
            Ok(n) => report.push_str(&format!("\nWrote {n} raw captures to {path}\n")),
            Err(e) => report.push_str(&format!("\nWarning: {e}\n")),
        }
    }
    report
}

fn format_tracing_fields(fields: &std::collections::HashMap<String, serde_json::Value>) -> String {
    if fields.is_empty() {
        return String::new();
    }
    let fields_str: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!(" {{{}}}", fields_str.join(", "))
}

fn format_tracing_snapshot(messages: &[crate::protocol::ProtocolMessage]) -> String {
    use crate::protocol::ProtocolMessage;
    use std::collections::HashMap;

    let mut spans: HashMap<u64, (String, Option<u64>)> = HashMap::new();
    let mut output = String::new();
    let mut span_count = 0u32;
    let mut event_count = 0u32;

    for msg in messages {
        match msg {
            ProtocolMessage::SpanOpen {
                id,
                parent_id,
                name,
                target,
                level,
                fields,
                ..
            } => {
                spans.insert(*id, (name.clone(), *parent_id));
                span_count += 1;
                let fields_display = format_tracing_fields(fields);
                output.push_str(&format!(
                    "[{level}] SPAN {name} ({target}){fields_display}\n"
                ));
            }
            ProtocolMessage::SpanClose { id, duration_us } => {
                if let Some((name, _)) = spans.get(id) {
                    let ms = *duration_us as f64 / 1000.0;
                    output.push_str(&format!("  └─ {name} completed in {ms:.2}ms\n"));
                }
            }
            ProtocolMessage::TracingEvent {
                target,
                level,
                message,
                fields,
                ..
            } => {
                event_count += 1;
                let fields_display = format_tracing_fields(fields);
                output.push_str(&format!("[{level}] {message} ({target}){fields_display}\n"));
            }
            _ => {}
        }
    }

    format!(
        "Tracing snapshot: {} spans, {} events\n\n{}",
        span_count, event_count, output
    )
}

#[tool_router]
impl LuminaMcpServer {
    #[tool(description = "Connect to a running Lumina app's devtools WebSocket server")]
    async fn connect(&self, Parameters(params): Parameters<ConnectParams>) -> String {
        self.stop_listener().await;
        let url = params.url.unwrap_or_else(|| DEFAULT_WS_URL.to_string());
        match DevToolsClient::connect(&url).await {
            Ok(client) => {
                *self.ws_url.lock().await = url.clone();
                *self.ws_client.lock().await = Some(client);
                format!("Connected to {url}")
            }
            Err(e) => format!("Failed to connect to {url}: {e}"),
        }
    }

    #[tool(
        description = "Listen on a local WebSocket port (default 127.0.0.1:9229) for an incoming browser (WASM) Lumina app built with --features devtools. Once connected, all MCP tools (list_elements, click, drag, hover, type_text, press_key, scroll, screenshot, check_continuity, get_frame_stats, set_debug_overlay, batch) drive the browser app directly, and the listener stays bound to re-attach automatically across page reloads."
    )]
    async fn listen(&self, Parameters(params): Parameters<ListenParams>) -> String {
        self.stop_listener().await;
        {
            let mut launcher = self.launcher.lock().await;
            if launcher.is_running() {
                let _ = launcher.kill().await;
            }
        }
        *self.ws_client.lock().await = None;

        let host = params.host.unwrap_or_else(|| "127.0.0.1".to_string());
        let port = params.port.unwrap_or(9229);
        let bind_addr = format!("{host}:{port}");
        let listener = match TcpListener::bind(&bind_addr).await {
            Ok(l) => l,
            Err(e) => return format!("Failed to bind listener on {bind_addr}: {e}"),
        };
        let bound_addr = match listener.local_addr() {
            Ok(addr) => addr.to_string(),
            Err(_) => bind_addr,
        };
        let listen_url = format!("ws://{bound_addr}");
        *self.ws_url.lock().await = listen_url.clone();

        let ws_client = Arc::clone(&self.ws_client);
        let browser_connected = Arc::clone(&self.browser_connected);
        let handle = tokio::spawn(async move {
            loop {
                match DevToolsClient::accept(&listener).await {
                    Ok((client, _peer)) => {
                        let _ = client
                            .send_command(crate::protocol::InspectorCommand::RequestSnapshot)
                            .await;
                        let closed_signal = client.closed_signal();
                        let notified = closed_signal.notified();
                        {
                            *ws_client.lock().await = Some(client);
                        }
                        browser_connected.notify_waiters();
                        let already_closed = {
                            let guard = ws_client.lock().await;
                            guard.as_ref().is_none_or(DevToolsClient::is_closed)
                        };
                        if !already_closed {
                            notified.await;
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            }
        });
        *self.listener_task.lock().await = Some(handle);

        if !params.wait.unwrap_or(true) {
            return format!(
                "Listening on {listen_url} — open or reload your browser WASM app built with --features devtools"
            );
        }

        let timeout = Duration::from_secs(params.timeout_secs.unwrap_or(30));
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.browser_connected.notified();
            if self
                .ws_client
                .lock()
                .await
                .as_ref()
                .is_some_and(|c| !c.is_closed())
            {
                return format!("Listening on {listen_url} — browser app connected");
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return format!(
                    "Listening on {listen_url} (timed out after {}s waiting for browser; listener remains active)",
                    timeout.as_secs()
                );
            }
            let _ = tokio::time::timeout(remaining, notified).await;
        }
    }

    #[tool(
        description = "Launch a Lumina app that hosts DevToolsServer (e.g., a lumina-ui example or lumina-builder; raw lumina examples do not) and connect to its devtools server. Specify `example` to run a cargo example, `bin` to run a binary target, or neither to run the crate's default binary. Set `project_dir` to target a different crate (defaults to LUMINA_PROJECT_DIR or ../lumina-ui)."
    )]
    async fn launch(&self, Parameters(params): Parameters<LaunchParams>) -> String {
        if params.example.is_some() && params.bin.is_some() {
            return "Cannot specify both `example` and `bin` — pick one.".to_string();
        }

        let target_name = params
            .example
            .as_deref()
            .or(params.bin.as_deref())
            .unwrap_or("default binary");

        let timeout = Duration::from_secs(params.timeout_secs.unwrap_or(30));
        let url = match params.port {
            Some(port) => format!("ws://127.0.0.1:{port}"),
            None => self.ws_url.lock().await.clone(),
        };

        self.stop_listener().await;
        let mut launcher = self.launcher.lock().await;
        if launcher.is_running() {
            let _ = launcher.kill().await;
            *self.ws_client.lock().await = None;
        }
        if let Err(e) = launcher
            .launch(
                params.example.as_deref(),
                params.bin.as_deref(),
                params.features.as_deref(),
                params.project_dir.as_deref(),
                params.port,
            )
            .await
        {
            return format!("Failed to launch {target_name}: {e}");
        }

        if let Err(e) = launcher.wait_for_devtools(&url, timeout).await {
            let _ = launcher.kill().await;
            return format!("App launched but devtools not available: {e}");
        }

        drop(launcher);
        match DevToolsClient::connect(&url).await {
            Ok(client) => {
                *self.ws_url.lock().await = url.clone();
                *self.ws_client.lock().await = Some(client);
                format!("Launched {target_name} and connected at {url}")
            }
            Err(e) => format!("App running but connection failed: {e}"),
        }
    }

    #[tool(
        description = "List all open application windows with their stable IDs, titles, physical/logical dimensions, scale factors, primary/focus flags, and which window is currently targeted by devtools inspection, input, and screenshots."
    )]
    async fn list_windows(&self) -> String {
        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };
        match client.list_windows().await {
            Ok(list) => format_window_list(&list),
            Err(e) => format!("Failed to list windows: {e}"),
        }
    }

    #[tool(
        description = "Switch the active devtools inspection, input, and screenshot target to another open window by its stable window_id (from list_windows). Subsequent list_elements, click, drag, hover, type_text, press_key, scroll, resize, and screenshot calls target this window."
    )]
    async fn select_window(&self, Parameters(params): Parameters<SelectWindowParams>) -> String {
        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };
        match client.select_window(&params.window_id).await {
            Ok(id) => format!("Selected window \"{id}\""),
            Err(e) => format!("Failed to select window \"{}\": {e}", params.window_id),
        }
    }

    #[tool(
        description = "Get the widget tree showing all elements with IDs, type badges, accessibility labels, text content, state flags (disabled/selected/checked/expanded/focused), and bounds. Pass optional `window_id` to switch to and inspect a specific open window."
    )]
    async fn list_elements(&self, Parameters(params): Parameters<ListElementsParams>) -> String {
        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };
        if let Some(id) = params.window_id.as_deref()
            && let Err(e) = client.select_window(id).await
        {
            return format!("Failed to select window \"{id}\": {e}");
        }
        match client.get_snapshot().await {
            Ok(snapshot) => format_tree(&snapshot, 0),
            Err(e) => format!("Failed to get tree: {e}"),
        }
    }

    #[tool(
        description = "Click on a UI element by element_id, label, or x/y (logical pixels in the window content area, as reported by list_elements). Optional button: \"left\" (default), \"right\", or \"middle\". Returns after the app has dispatched the click and rendered a frame."
    )]
    async fn click(&self, Parameters(params): Parameters<ClickParams>) -> String {
        match self.click_at(&params).await {
            Ok(msg) | Err(msg) => capitalize(&msg),
        }
    }

    #[tool(
        description = "Drag the pointer from a start point (from_element_id, from_label, or from_x/from_y) to an end point (to_element_id, to_label, to_x/to_y, or relative dx/dy) across rendered intermediate frames. Optional button (\"left\" default, \"right\", \"middle\") and steps (default 10)."
    )]
    async fn drag(&self, Parameters(params): Parameters<DragParams>) -> String {
        match self.drag_from_to(&params).await {
            Ok(msg) | Err(msg) => capitalize(&msg),
        }
    }

    #[tool(
        description = "Move the pointer over a UI element by element_id, label, or x/y (logical pixels in the window content area)"
    )]
    async fn hover(&self, Parameters(params): Parameters<HoverParams>) -> String {
        match self.hover_at(&params).await {
            Ok(msg) | Err(msg) => capitalize(&msg),
        }
    }

    #[tool(description = "Type a text string into the focused element")]
    async fn type_text(&self, Parameters(params): Parameters<TypeTextParams>) -> String {
        match self.type_string(&params.text).await {
            Ok(msg) | Err(msg) => capitalize(&msg),
        }
    }

    #[tool(
        description = "Press a key: enter, tab, escape, space, backspace, delete, arrows, home/end/pageup/pagedown, f1-f12, or a single character. Pass optional `modifiers` ([\"shift\", \"ctrl\", \"alt\", \"cmd\"/\"meta\"/\"super\", \"primary\"]) for shortcut chords like Cmd+Z or Cmd+Shift+Z."
    )]
    async fn press_key(&self, Parameters(params): Parameters<PressKeyParams>) -> String {
        match self.press(&params).await {
            Ok(msg) | Err(msg) => capitalize(&msg),
        }
    }

    #[tool(
        description = "Turn the mouse wheel by whole lines. Positive dy = up, positive dx = left. Give element_id, label, or x/y to scroll over a specific spot; otherwise the wheel turns wherever the pointer last was."
    )]
    async fn scroll(&self, Parameters(params): Parameters<ScrollParams>) -> String {
        match self.scroll_by(&params).await {
            Ok(msg) | Err(msg) => capitalize(&msg),
        }
    }

    #[tool(
        description = "Capture a screenshot and return it as an image. By default captures the active app window (read back from the app's own swapchain frame, so it works on any display server), downscaled to 800px wide, as JPEG quality 75. Pass `window_id` (from list_windows) to target a specific open window before capturing its swapchain frame. Use full_screen=true to capture the entire OS display showing all open windows side by side. Set max_width=0 to disable downscaling. Set format=\"png\" for lossless output."
    )]
    async fn screenshot(
        &self,
        Parameters(params): Parameters<ScreenshotParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let png = if params.full_screen.unwrap_or(false) {
            screenshot::capture_screen()
                .await
                .map_err(|e| e.to_string())
        } else {
            self.capture_window_png(params.window_id.as_deref()).await
        };

        let result = png.and_then(|png| {
            Self::encode_for_agent(
                png,
                params.max_width,
                params.quality,
                params.format.as_deref(),
            )
        });
        Ok(match result {
            Ok((base64, mime)) => CallToolResult::success(vec![ContentBlock::image(base64, mime)]),
            Err(e) => {
                CallToolResult::error(vec![ContentBlock::text(format!("Screenshot failed: {e}"))])
            }
        })
    }

    #[tool(
        description = "Capture render frame statistics. Returns draw calls, quad counts, CPU/GPU p50/p95/p99 timings, CPU phase breakdowns, damage area, and cache stats (when the app is built with `profiler`)."
    )]
    async fn get_frame_stats(&self, Parameters(params): Parameters<FrameStatsParams>) -> String {
        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };

        let count = params.frame_count.unwrap_or(60);
        let timeout = Duration::from_secs(10);

        match client.collect_frame_captures(count, timeout).await {
            Ok(captures) if captures.is_empty() => {
                "No frame captures received (is the app sending them?)".to_string()
            }
            Ok(captures) => {
                format_frame_stats_with_export(&captures, params.output_json_path.as_deref())
            }
            Err(e) => format!("Frame capture error: {e}"),
        }
    }

    #[tool(
        description = "Set the GPU debug overlay mode: none, z_index, render_layer, material_id, wireframe"
    )]
    async fn set_debug_overlay(
        &self,
        Parameters(params): Parameters<SetDebugOverlayParams>,
    ) -> String {
        let mode: crate::protocol::WireDebugOverlayMode = match params.mode.parse() {
            Ok(mode) => mode,
            Err(_) => {
                return format!(
                    "Invalid mode \"{}\". Valid: none, z_index, render_layer, material_id, wireframe",
                    params.mode
                );
            }
        };

        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };

        match client
            .send_command(crate::protocol::InspectorCommand::SetDebugOverlay { mode })
            .await
        {
            Ok(()) => format!("Debug overlay set to \"{mode}\""),
            Err(e) => format!("Failed: {e}"),
        }
    }

    #[tool(
        description = "Capture a burst of tracing data (spans and events) for performance analysis"
    )]
    async fn get_tracing_snapshot(
        &self,
        Parameters(params): Parameters<TracingSnapshotParams>,
    ) -> String {
        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };

        let duration = Duration::from_millis(params.duration_ms.unwrap_or(1000));
        let level = params.level.as_deref().unwrap_or("debug");
        let target = params.target.as_deref().unwrap_or("lumina");

        match client
            .collect_tracing_data(duration, level, Some(target))
            .await
        {
            Ok(messages) if messages.is_empty() => {
                "No tracing data received (is the app emitting tracing spans?)".to_string()
            }
            Ok(messages) => format_tracing_snapshot(&messages),
            Err(e) => format!("Tracing capture error: {e}"),
        }
    }

    #[tool(
        description = "Capture a structured binary flight-recorder trace (.lumina-trace) from the connected Lumina app without firehose text spam. Use mode='dump' (default) to snapshot the live ring buffer immediately, or mode='record' with duration_ms to record a fresh window. Returns p50/p95/worst frame timings, top span hotspots, layout reuse, batch counts, and anomalies, and caches the session for summarize_trace / inspect_trace_frame."
    )]
    async fn capture_trace(&self, Parameters(params): Parameters<CaptureTraceParams>) -> String {
        let client = match self.connected_client().await {
            Ok(c) => c,
            Err(e) => return format!("Error: {e}"),
        };
        let mode = params.mode.as_deref().unwrap_or("dump");
        let bytes = match mode {
            "record" => {
                if let Err(e) = client.start_trace_capture().await {
                    return format!("Failed to start trace capture: {e}");
                }
                let ms = params.duration_ms.unwrap_or(1000).clamp(50, 30_000);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                match client.stop_trace_capture().await {
                    Ok(b) => b,
                    Err(e) => return format!("Failed to stop/pull trace capture: {e}"),
                }
            }
            "dump" => match client.dump_trace_ring().await {
                Ok(b) => b,
                Err(e) => return format!("Failed to dump trace ring: {e}"),
            },
            other => {
                return format!(
                    "Error: unknown capture_trace mode \"{other}\" (expected \"dump\" or \"record\")"
                );
            }
        };

        let capture = match crate::trace::TraceCapture::decode_bytes(&bytes) {
            Ok(c) => c,
            Err(e) => return format!("Failed to decode .lumina-trace payload: {e}"),
        };

        let mut save_note = String::new();
        if let Some(ref path) = params.save_path {
            let to_write = if params.redact.unwrap_or(false) {
                capture.redact_strings()
            } else {
                capture.clone()
            };
            match to_write.write_to_file(path) {
                Ok(n) => {
                    let red_tag = if params.redact.unwrap_or(false) {
                        " (redacted)"
                    } else {
                        ""
                    };
                    save_note = format!("\nSaved{red_tag}: {path} ({n} bytes)");
                }
                Err(e) => {
                    save_note = format!("\nWarning: failed to save {path}: {e}");
                }
            }
        }

        let session = capture.into_session();
        let top_n = params.top_spans.unwrap_or(10).clamp(1, 50);
        let summary = format_trace_session_summary(&session, None, top_n);
        *self.last_trace_session.lock().await = Some(session);
        format!("{summary}{save_note}")
    }

    #[tool(
        description = "Summarize a .lumina-trace file (or the last capture from capture_trace), optionally diffing against a baseline .lumina-trace file for before/after A/B regression analysis."
    )]
    async fn summarize_trace(
        &self,
        Parameters(params): Parameters<SummarizeTraceParams>,
    ) -> String {
        let session = match self.resolve_trace_session(params.path.as_deref()).await {
            Ok(s) => s,
            Err(e) => return e,
        };
        let baseline = match params.baseline_path.as_deref() {
            Some(bp) => match load_trace_session_file(bp) {
                Ok(b) => Some(b),
                Err(e) => return format!("Failed to load baseline {bp}: {e}"),
            },
            None => None,
        };
        let top_n = params.top_spans.unwrap_or(10).clamp(1, 50);
        format_trace_session_summary(&session, baseline.as_ref(), top_n)
    }

    #[tool(
        description = "Inspect one frame from the last capture_trace (or a .lumina-trace file): hierarchical CPU spans with self/total time vs quiet median, GPU passes, layout diff counters, quad/text uploads, damage rects, anomalies, and pinned events. Defaults to the slowest frame when frame_index is omitted."
    )]
    async fn inspect_trace_frame(
        &self,
        Parameters(params): Parameters<InspectTraceFrameParams>,
    ) -> String {
        let session = match self.resolve_trace_session(params.path.as_deref()).await {
            Ok(s) => s,
            Err(e) => return e,
        };
        let frame = match params.frame_index {
            Some(idx) => session.frame(idx),
            None => session.worst_frame(),
        };
        let Some(frame) = frame else {
            return "Trace session contains no frames.".to_string();
        };
        format_trace_frame_detail(&session, frame, params.span_filter.as_deref())
    }

    #[tool(
        description = "Resize the app window to a target content size in logical pixels (desktop only — the devtools server does not run on wasm). This is a request to the windowing system: the window manager may clamp it (minimum window size, display bounds), so the reported size is the actual resulting content size, which can differ from the target. A clamped resize is a normal outcome, not an error."
    )]
    async fn resize(&self, Parameters(params): Parameters<ResizeParams>) -> String {
        match self
            .resize_window(params.width, params.height, params.timeout_ms, true)
            .await
        {
            Ok(msg) | Err(msg) => msg,
        }
    }

    #[tool(description = "Wait for the UI to become idle (animations settled)")]
    async fn wait_for_idle(&self, Parameters(params): Parameters<WaitForIdleParams>) -> String {
        match self.wait_until_idle(idle_timeout(params.timeout_ms)).await {
            Ok(_) => "UI is idle".to_string(),
            Err(e) => format!("Error: {e}"),
        }
    }

    #[tool(
        description = "Check that one interaction moves the UI as one thing. Records where every view is painted, frame by frame, performs the interaction (a click, hover, type_text, press_key or scroll step, as in batch), waits for the UI to settle, and reports each region whose position, size, zoom, scroll or opacity jumped instead of moving. Jumps while something else moved continuously are listed first as 'snap beside motion': a part that snaps beside a part that glides. A wholly instant change is listed as 'instant', to confirm it was decided. Regions a shared-element morph, exit animation or screen transition carries are trusted."
    )]
    async fn check_continuity(
        &self,
        Parameters(params): Parameters<CheckContinuityParams>,
    ) -> String {
        match self
            .check_continuity_of(&params.interaction, idle_timeout(params.timeout_ms))
            .await
        {
            Ok(report) => report,
            Err(e) => format!("Error: {e}"),
        }
    }

    #[tool(
        description = "Execute a sequence of actions without round-tripping to the agent between steps. Actions run in order. Returns results for each action. Stops on first error unless continue_on_error is true. Set `capture_frames: true` (or `output_json_path`) to record every rendered frame's CPU/GPU profiling metrics during the batch."
    )]
    async fn batch(
        &self,
        Parameters(params): Parameters<BatchParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let total = params.actions.len();
        if total == 0 {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "No actions provided",
            )]));
        }

        let want_capture =
            params.capture_frames.unwrap_or(false) || params.output_json_path.is_some();
        let mut capture_rx = if want_capture {
            let client = match self.connected_client().await {
                Ok(c) => c,
                Err(e) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                        "Failed to connect before frame capture: {e}"
                    ))]));
                }
            };
            match client.start_frame_capture().await {
                Ok(rx) => Some(rx),
                Err(e) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                        "Failed to start frame capture: {e}"
                    ))]));
                }
            }
        } else {
            None
        };

        let continue_on_err = params.continue_on_error.unwrap_or(false);
        let mut contents: Vec<ContentBlock> = Vec::new();
        let mut had_error = false;

        for (i, action) in params.actions.iter().enumerate() {
            let step = format!("[{}/{}]", i + 1, total);
            let name = batch_action_name(action);

            match self.execute_batch_step(action).await {
                BatchStepResult::Text(msg) => {
                    contents.push(ContentBlock::text(format!("{step} {name} → {msg}")));
                }
                BatchStepResult::Image { base64, mime } => {
                    contents.push(ContentBlock::text(format!("{step} {name} → ok")));
                    contents.push(ContentBlock::image(base64, mime));
                }
                BatchStepResult::Error(msg) => {
                    contents.push(ContentBlock::text(format!("{step} {name} → ERROR: {msg}")));
                    had_error = true;
                    if !continue_on_err {
                        break;
                    }
                }
            }
        }

        if let Some(ref mut rx) = capture_rx {
            {
                let client = self.ws_client.lock().await;
                if let Some(client) = client.as_ref() {
                    let _ = client.stop_frame_capture().await;
                }
            }
            let mut captures = Vec::new();
            while let Ok(fc) = rx.try_recv() {
                captures.push(fc);
            }
            if captures.is_empty() {
                contents.push(ContentBlock::text(
                    "Frame capture: no frames received during batch".to_string(),
                ));
            } else {
                let report =
                    format_frame_stats_with_export(&captures, params.output_json_path.as_deref());
                contents.push(ContentBlock::text(report));
            }
        }

        if had_error {
            Ok(CallToolResult::error(contents))
        } else {
            Ok(CallToolResult::success(contents))
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LuminaMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "MCP server for Lumina UI apps. Tools: launch, connect, listen, list_windows, \
                 select_window, list_elements, click, drag, hover, type_text, press_key, scroll, \
                 resize, screenshot, wait_for_idle, check_continuity, get_frame_stats, \
                 set_debug_overlay, get_tracing_snapshot, capture_trace, summarize_trace, \
                 inspect_trace_frame, batch.",
        )
    }
}

impl LuminaMcpServer {
    async fn resolve_trace_session(
        &self,
        path: Option<&str>,
    ) -> Result<crate::trace::TraceSession, String> {
        if let Some(p) = path {
            load_trace_session_file(p)
        } else {
            self.last_trace_session
                .lock()
                .await
                .clone()
                .ok_or_else(|| {
                    "No trace session cached yet. Call capture_trace first or pass a .lumina-trace path."
                        .to_string()
                })
        }
    }
}

fn load_trace_session_file(path: &str) -> Result<crate::trace::TraceSession, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read {path}: {e}"))?;
    let capture = crate::trace::TraceCapture::decode_bytes(&bytes)
        .map_err(|e| format!("Failed to decode {path}: {e}"))?;
    Ok(capture.into_session())
}

fn format_us_compact(us: u64) -> String {
    if us >= 1000 {
        format!("{:.2} ms", us as f64 / 1000.0)
    } else {
        format!("{us} µs")
    }
}

fn format_signed_us(delta_us: i64) -> String {
    let sign = if delta_us > 0 { "+" } else { "" };
    if delta_us.abs() >= 1000 {
        format!("{sign}{:.2} ms", delta_us as f64 / 1000.0)
    } else {
        format!("{sign}{delta_us} µs")
    }
}

fn format_trace_session_summary(
    session: &crate::trace::TraceSession,
    baseline: Option<&crate::trace::TraceSession>,
    top_spans: usize,
) -> String {
    use std::fmt::Write as _;

    let meta = &session.capture().metadata;
    let frames = session.frames();
    let base = session.baseline();
    let budget_us = session.budget_us();
    let over_budget = frames.iter().filter(|f| f.duration_us > budget_us).count();

    let mut out = String::new();
    let _ = writeln!(
        out,
        "Trace Summary: {} ({}, {} frames, target {:.0} fps / {} budget)",
        meta.app_name,
        meta.platform,
        frames.len(),
        meta.target_fps,
        format_us_compact(budget_us),
    );
    let _ = writeln!(
        out,
        "Frame times: median {} · p95 {} · over budget: {}/{}",
        format_us_compact(base.median_frame_us),
        format_us_compact(base.p95_frame_us),
        over_budget,
        frames.len(),
    );
    if let Some(worst) = session.worst_frame() {
        let _ = writeln!(
            out,
            "Worst frame: index={} (frame #{}) · {} · dominant={}",
            worst.frame_index,
            worst.frame_number,
            format_us_compact(worst.duration_us),
            worst.dominant_phase.label(),
        );
    }
    if meta.dropped_records > 0 || meta.dropped_frames > 0 {
        let _ = writeln!(
            out,
            "Ring drops: {} frames / {} records",
            meta.dropped_frames, meta.dropped_records
        );
    }

    // Aggregate anomalies
    let kinds = [
        (crate::trace::AnomalyKind::FrameSpike, "frame_spike"),
        (crate::trace::AnomalyKind::WarningOrError, "warn_or_error"),
        (crate::trace::AnomalyKind::LayoutChurn, "layout_churn"),
        (crate::trace::AnomalyKind::CacheChurn, "cache_churn"),
        (crate::trace::AnomalyKind::Fallback, "fallback"),
        (crate::trace::AnomalyKind::Marker, "marker"),
        (crate::trace::AnomalyKind::UserAnomaly, "user_anomaly"),
    ];
    let anom_parts: Vec<String> = kinds
        .iter()
        .filter_map(|(k, name)| {
            let c = session.anomaly_count(*k);
            (c > 0).then(|| format!("{name}={c}"))
        })
        .collect();
    if !anom_parts.is_empty() {
        let _ = writeln!(out, "Anomalies: {}", anom_parts.join(", "));
    }

    // Swimlane tracks
    let custom_tracks = session.custom_swimlane_tracks();
    if !session.swimlanes().is_empty() {
        let custom_suffix = if custom_tracks.is_empty() {
            String::new()
        } else {
            format!(" (custom: {})", custom_tracks.join(", "))
        };
        let _ = writeln!(
            out,
            "Swimlanes: {} events{custom_suffix}",
            session.swimlanes().len()
        );
    }

    // Optional A/B baseline diff
    if let Some(base_sess) = baseline {
        let diff = session.diff_against(base_sess);
        let _ = writeln!(
            out,
            "\nA/B Diff vs baseline ({}):",
            base_sess.capture().metadata.app_name
        );
        let _ = writeln!(
            out,
            "  median: {} → {} ({}) · p95: {} → {} ({})",
            format_us_compact(diff.baseline_median_frame_us),
            format_us_compact(diff.candidate_median_frame_us),
            format_signed_us(diff.median_frame_delta_us),
            format_us_compact(diff.baseline_p95_frame_us),
            format_us_compact(diff.candidate_p95_frame_us),
            format_signed_us(diff.p95_frame_delta_us),
        );
        let _ = writeln!(
            out,
            "  layout reuse: {:.1}% → {:.1}% · avg quad batches: {:.1} → {:.1}",
            diff.baseline_reuse_ratio * 100.0,
            diff.candidate_reuse_ratio * 100.0,
            diff.baseline_avg_batches,
            diff.candidate_avg_batches,
        );
        for d in diff.span_deltas.iter().take(top_spans) {
            if d.delta_us == 0 {
                continue;
            }
            let _ = writeln!(
                out,
                "  span {}: {} → {} ({})",
                d.name,
                format_us_compact(d.baseline_median_us),
                format_us_compact(d.candidate_median_us),
                format_signed_us(d.delta_us),
            );
        }
    }

    // Top hotspots across all frames
    let hotspots = session.hotspots();
    if !hotspots.is_empty() {
        let _ = writeln!(out, "\nTop span hotspots (by self time):");
        for h in hotspots.iter().take(top_spans) {
            let _ = writeln!(
                out,
                "  {} [{}] · self={} · total={} · calls={} · med={} · p95={} · max={}",
                h.name,
                h.phase.label(),
                format_us_compact(h.self_us),
                format_us_compact(h.total_us),
                h.calls,
                format_us_compact(h.median_us),
                format_us_compact(h.p95_us),
                format_us_compact(h.max_us),
            );
        }
    }

    out
}

fn format_trace_frame_detail(
    session: &crate::trace::TraceSession,
    frame: &crate::trace::FrameSummary,
    span_filter: Option<&str>,
) -> String {
    use std::fmt::Write as _;

    let filter_lower = span_filter.map(str::to_lowercase);
    let baseline = session.baseline();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Frame index={} (frame #{}) · duration={} · viewport={}×{} · dominant={}",
        frame.frame_index,
        frame.frame_number,
        format_us_compact(frame.duration_us),
        frame.viewport.0,
        frame.viewport.1,
        frame.dominant_phase.label(),
    );

    if let Some(diff) = frame.diff_stats {
        let _ = writeln!(
            out,
            "Layout diff: reuse={:.1}% (+{} created, {} style, {} children, {} reused)",
            diff.reuse_ratio() * 100.0,
            diff.created,
            diff.style_updated,
            diff.children_updated,
            diff.fully_reused,
        );
    }
    if !frame.quad_uploads.is_empty() {
        let instances: u32 = frame
            .quad_uploads
            .iter()
            .fold(0, |acc, q| acc.saturating_add(q.instances));
        let batches: u32 = frame
            .quad_uploads
            .iter()
            .fold(0, |acc, q| acc.saturating_add(q.batches));
        let _ = writeln!(
            out,
            "Quad uploads: {instances} instances across {batches} batches ({} buffers)",
            frame.quad_uploads.len(),
        );
    }
    if !frame.text_uploads.is_empty() || frame.text_cache_misses > 0 || frame.shelf_evictions > 0 {
        let glyphs: u32 = frame
            .text_uploads
            .iter()
            .fold(0, |acc, t| acc.saturating_add(t.glyphs));
        let _ = writeln!(
            out,
            "Text: {glyphs} glyphs · {} cache misses · {} shelf evictions",
            frame.text_cache_misses, frame.shelf_evictions,
        );
    }
    if !frame.custom_counters.is_empty() {
        let parts: Vec<String> = frame
            .custom_counters
            .iter()
            .map(|c| match &c.unit {
                Some(u) => format!("{}={:.2} {u}", c.name, c.value),
                None => format!("{}={:.2}", c.name, c.value),
            })
            .collect();
        let _ = writeln!(out, "Custom counters: {}", parts.join(", "));
    }
    if !frame.damage_rects.is_empty() {
        let rects: Vec<String> = frame
            .damage_rects
            .iter()
            .take(8)
            .map(|[x, y, w, h]| format!("[{x:.0},{y:.0} {w:.0}×{h:.0}]"))
            .collect();
        let _ = writeln!(
            out,
            "Damage rects ({}): {}",
            frame.damage_rects.len(),
            rects.join(" ")
        );
    }
    if !frame.gpu_passes.is_empty() {
        let passes: Vec<String> = frame
            .gpu_passes
            .iter()
            .map(|p| format!("{}={:.0}µs", p.label, p.gpu_us))
            .collect();
        let _ = writeln!(out, "GPU passes: {}", passes.join(", "));
    }
    if !frame.anomalies.is_empty() {
        let _ = writeln!(out, "Anomalies ({}):", frame.anomalies.len());
        for a in frame.anomalies.iter().take(12) {
            let vid = a.view_id.map_or(String::new(), |v| format!(" (view #{v})"));
            let _ = writeln!(out, "  - [{:?}] {}{vid}", a.kind, a.label);
        }
    }

    let _ = writeln!(out, "\nSpans:");
    for span in &frame.spans {
        if let Some(ref f) = filter_lower
            && !span.name.to_lowercase().contains(f)
            && !span.target.to_lowercase().contains(f)
        {
            continue;
        }
        let indent = "  ".repeat(usize::from(span.depth.min(8)));
        let vs_med = baseline
            .median_span_us
            .get(&span.name)
            .copied()
            .filter(|&m| m > 0)
            .map(|m| {
                let d = i64::try_from(span.duration_us)
                    .unwrap_or(i64::MAX)
                    .saturating_sub(i64::try_from(m).unwrap_or(i64::MAX));
                format!(" (vs med {})", format_signed_us(d))
            })
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  {indent}{} — {} (self {}){vs_med}",
            span.name,
            format_us_compact(span.duration_us),
            format_us_compact(span.self_us),
        );
        for ev in span.pinned_events.iter().take(4) {
            let _ = writeln!(
                out,
                "    {indent}· +{} [{}] {}",
                format_us_compact(ev.offset_us),
                ev.level.as_str(),
                ev.message,
            );
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_trace_summary_and_frame_detail_format_cleanly() {
        use tracing_subscriber::layer::SubscriberExt;

        let (layer, handle) = crate::trace::TraceRingLayer::new(
            crate::trace::TraceRingConfig::default().with_app_name("mcp-test"),
        );
        let sub = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(sub, || {
            let _f = tracing::trace_span!(
                crate::trace::FRAME_SPAN_NAME,
                frame = 1_u64,
                width = 1280_u32,
                height = 720_u32
            )
            .entered();
            handle.mark("click submit");
            let _s = tracing::info_span!("submit_form").entered();
            tracing::info!(
                lumina.counter = "pending_jobs",
                value = 3_u64,
                unit = "jobs"
            );
        });
        let session = handle.freeze_capture().into_session();
        let summary = format_trace_session_summary(&session, None, 5);
        assert!(summary.contains("mcp-test"));
        assert!(summary.contains("submit_form"));
        assert!(summary.contains("Markers"));

        let detail = format_trace_frame_detail(&session, session.frame(0).unwrap(), None);
        assert!(detail.contains("submit_form"));
        assert!(detail.contains("pending_jobs=3.00 jobs"));
    }

    // -- BatchAction deserialization -------------------------------------------

    #[test]
    fn deserialize_click_with_label() {
        let json = r#"{"action": "click", "label": "Submit"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Click(ClickParams {
                target: ElementTarget {
                    label: Some(ref l),
                    ..
                },
                ..
            }) if l == "Submit"
        ));
    }

    #[test]
    fn deserialize_click_with_element_id() {
        let json = r#"{"action": "click", "element_id": 42}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Click(ClickParams {
                target: ElementTarget {
                    element_id: Some(42),
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn deserialize_click_with_coordinates() {
        let json = r#"{"action": "click", "x": 100.0, "y": 200.0, "button": "right"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Click(params) => {
                assert_eq!(params.target.x, Some(100.0));
                assert_eq!(params.target.y, Some(200.0));
                assert_eq!(params.button.as_deref(), Some("right"));
            }
            _ => panic!("expected Click"),
        }
    }

    #[test]
    fn deserialize_hover() {
        let json = r#"{"action": "hover", "element_id": 7}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Hover(HoverParams {
                target: ElementTarget {
                    element_id: Some(7),
                    ..
                }
            })
        ));
    }

    #[test]
    fn deserialize_type_text() {
        let json = r#"{"action": "type_text", "text": "hello world"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::TypeText(TypeTextParams { ref text }) if text == "hello world"
        ));
    }

    #[test]
    fn deserialize_press_key() {
        let json = r#"{"action": "press_key", "key": "enter"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::PressKey(PressKeyParams {
                ref key,
                modifiers: None
            }) if key == "enter"
        ));
    }

    #[test]
    fn deserialize_press_key_with_modifiers() {
        let json = r#"{"action": "press_key", "key": "z", "modifiers": ["cmd", "shift"]}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::PressKey(PressKeyParams {
                ref key,
                modifiers: Some(ref m)
            }) if key == "z" && m == &["cmd", "shift"]
        ));
    }

    #[test]
    fn deserialize_drag_with_delta() {
        let json =
            r#"{"action": "drag", "from_label": "Slider", "dx": 80.0, "dy": 0.0, "steps": 5}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Drag(DragParams {
                from_label: Some(ref l),
                dx: Some(80.0),
                dy: Some(0.0),
                steps: Some(5),
                ..
            }) if l == "Slider"
        ));
    }

    #[test]
    fn format_tree_shows_focused_flag() {
        let mut node = WidgetSnapshot::default();
        node.id = 7;
        node.type_name = "TextField".into();
        node.label = Some("Name".into());
        node.bounds = [10.0, 20.0, 200.0, 32.0];
        node.focused = Some(true);
        let rendered = format_tree(&node, 0);
        assert!(rendered.contains("Input"), "{rendered}");
        assert!(rendered.contains("[focused]"), "{rendered}");
    }

    #[test]
    fn parse_mouse_button_variants() {
        assert_eq!(parse_mouse_button(None).unwrap(), 0);
        assert_eq!(parse_mouse_button(Some("LEFT")).unwrap(), 0);
        assert_eq!(parse_mouse_button(Some("right")).unwrap(), 1);
        assert_eq!(parse_mouse_button(Some("middle")).unwrap(), 2);
        assert!(parse_mouse_button(Some("extra")).is_err());
    }

    #[test]
    fn deserialize_scroll() {
        let json = r#"{"action": "scroll", "dy": -3}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Scroll(ScrollParams { dx, dy, target }) => {
                assert_eq!(dx, None);
                assert_eq!(dy, Some(-3));
                assert_eq!(target, ElementTarget::default());
            }
            _ => panic!("expected Scroll"),
        }
    }

    #[test]
    fn deserialize_scroll_over_element() {
        let json = r#"{"action": "scroll", "dy": 2, "label": "List"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Scroll(ScrollParams {
                dy: Some(2),
                target: ElementTarget {
                    label: Some(ref l),
                    ..
                },
                ..
            }) if l == "List"
        ));
    }

    #[test]
    fn deserialize_scroll_params_accept_a_position() {
        let json = r#"{"dy": 1, "x": 10.0, "y": 20.0}"#;
        let params: ScrollParams = serde_json::from_str(json).unwrap();
        assert_eq!((params.target.x, params.target.y), (Some(10.0), Some(20.0)));
    }

    #[test]
    fn capitalize_first_character_only() {
        assert_eq!(capitalize("clicked at (1, 2)"), "Clicked at (1, 2)");
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("Élan"), "Élan");
    }

    #[test]
    fn deserialize_screenshot_defaults() {
        let json = r#"{"action": "screenshot"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Screenshot {
                max_width,
                quality,
                format,
                window_id,
            } => {
                assert_eq!(max_width, None);
                assert_eq!(quality, None);
                assert_eq!(format, None);
                assert_eq!(window_id, None);
            }
            _ => panic!("expected Screenshot"),
        }
    }

    #[test]
    fn deserialize_screenshot_with_options() {
        let json = r#"{"action": "screenshot", "max_width": 1200, "quality": 90, "format": "png", "window_id": "window-2"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Screenshot {
                max_width,
                quality,
                format,
                window_id,
            } => {
                assert_eq!(max_width, Some(1200));
                assert_eq!(quality, Some(90));
                assert_eq!(format.as_deref(), Some("png"));
                assert_eq!(window_id.as_deref(), Some("window-2"));
            }
            _ => panic!("expected Screenshot"),
        }
    }

    #[test]
    fn deserialize_wait_for_idle() {
        let json = r#"{"action": "wait_for_idle", "timeout_ms": 3000}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::WaitForIdle(WaitForIdleParams {
                timeout_ms: Some(3000)
            })
        ));
    }

    #[test]
    fn deserialize_wait_for_idle_default_timeout() {
        let json = r#"{"action": "wait_for_idle"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::WaitForIdle(WaitForIdleParams { timeout_ms: None })
        ));
    }

    #[test]
    fn deserialize_check_continuity_step() {
        let json = r#"{"action": "check_continuity", "interaction": {"action": "click", "label": "Minify inspector"}}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::CheckContinuity {
                interaction,
                timeout_ms,
            } => {
                assert!(matches!(
                    *interaction,
                    BatchAction::Click(ClickParams {
                        target: ElementTarget {
                            label: Some(ref l),
                            ..
                        },
                        ..
                    }) if l == "Minify inspector"
                ));
                assert_eq!(timeout_ms, None);
            }
            other => panic!("expected CheckContinuity, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn check_continuity_wraps_only_an_interaction() {
        let server = LuminaMcpServer::new();
        for not_an_interaction in [
            BatchAction::ListElements { window_id: None },
            BatchAction::ListWindows {},
            BatchAction::WaitForIdle(WaitForIdleParams { timeout_ms: None }),
            BatchAction::CheckContinuity {
                interaction: Box::new(BatchAction::PressKey(PressKeyParams {
                    key: "Tab".into(),
                    modifiers: None,
                })),
                timeout_ms: None,
            },
        ] {
            let err = server
                .check_continuity_of(&not_an_interaction, Duration::from_millis(10))
                .await
                .expect_err("rejected before connecting");
            assert!(err.contains("wraps one interaction"), "{err}");
        }
    }

    #[test]
    fn deserialize_list_elements() {
        let json = r#"{"action": "list_elements"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::ListElements { window_id: None }
        ));

        let targeted = r#"{"action": "list_elements", "window_id": "window-2"}"#;
        let action: BatchAction = serde_json::from_str(targeted).unwrap();
        assert!(matches!(
            action,
            BatchAction::ListElements {
                window_id: Some(ref id)
            } if id == "window-2"
        ));
    }

    #[test]
    fn deserialize_sleep() {
        let json = r#"{"action": "sleep", "ms": 500}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(action, BatchAction::Sleep { ms: 500 }));
    }

    #[test]
    fn deserialize_unknown_action_fails() {
        let json = r#"{"action": "explode"}"#;
        assert!(serde_json::from_str::<BatchAction>(json).is_err());
    }

    #[test]
    fn deserialize_type_text_missing_text_fails() {
        let json = r#"{"action": "type_text"}"#;
        assert!(serde_json::from_str::<BatchAction>(json).is_err());
    }

    #[test]
    fn deserialize_sleep_missing_ms_fails() {
        let json = r#"{"action": "sleep"}"#;
        assert!(serde_json::from_str::<BatchAction>(json).is_err());
    }

    // -- ResizeParams deserialization -----------------------------------------

    #[test]
    fn deserialize_resize_params() {
        let json = r#"{"width": 600.0, "height": 400.0}"#;
        let params: ResizeParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.width, 600.0);
        assert_eq!(params.height, 400.0);
        assert_eq!(params.timeout_ms, None);
    }

    #[test]
    fn deserialize_resize_params_with_timeout() {
        let json = r#"{"width": 1024, "height": 768, "timeout_ms": 5000}"#;
        let params: ResizeParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.width, 1024.0);
        assert_eq!(params.timeout_ms, Some(5000));
    }

    #[test]
    fn deserialize_resize_params_missing_height_fails() {
        let json = r#"{"width": 600.0}"#;
        assert!(serde_json::from_str::<ResizeParams>(json).is_err());
    }

    // -- BatchParams deserialization ------------------------------------------

    #[test]
    fn deserialize_batch_params_full_sequence() {
        let json = r#"{
            "actions": [
                {"action": "click", "label": "Submit"},
                {"action": "wait_for_idle"},
                {"action": "screenshot"}
            ]
        }"#;
        let params: BatchParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.actions.len(), 3);
        assert_eq!(params.continue_on_error, None);
    }

    #[test]
    fn deserialize_batch_params_with_continue_on_error() {
        let json = r#"{
            "actions": [{"action": "click", "label": "OK"}],
            "continue_on_error": true
        }"#;
        let params: BatchParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.continue_on_error, Some(true));
    }

    #[test]
    fn deserialize_batch_params_empty_actions() {
        let json = r#"{"actions": []}"#;
        let params: BatchParams = serde_json::from_str(json).unwrap();
        assert!(params.actions.is_empty());
    }

    #[test]
    fn deserialize_form_fill_sequence() {
        let json = r#"{
            "actions": [
                {"action": "click", "label": "Name"},
                {"action": "type_text", "text": "Alice"},
                {"action": "press_key", "key": "tab"},
                {"action": "type_text", "text": "alice@example.com"},
                {"action": "click", "label": "Submit"},
                {"action": "wait_for_idle"},
                {"action": "screenshot"}
            ]
        }"#;
        let params: BatchParams = serde_json::from_str(json).unwrap();
        assert_eq!(params.actions.len(), 7);
        assert!(matches!(params.actions[0], BatchAction::Click(_)));
        assert!(matches!(params.actions[1], BatchAction::TypeText(_)));
        assert!(matches!(params.actions[2], BatchAction::PressKey(_)));
        assert!(matches!(params.actions[3], BatchAction::TypeText(_)));
        assert!(matches!(params.actions[4], BatchAction::Click(_)));
        assert!(matches!(params.actions[5], BatchAction::WaitForIdle(_)));
        assert!(matches!(params.actions[6], BatchAction::Screenshot { .. }));
    }

    // -- batch_action_name ----------------------------------------------------

    #[test]
    fn action_names_match_serde_tags() {
        let cases: Vec<(BatchAction, &str)> = vec![
            (BatchAction::Click(ClickParams::default()), "click"),
            (
                BatchAction::Drag(DragParams {
                    dx: Some(10.0),
                    dy: Some(0.0),
                    ..Default::default()
                }),
                "drag",
            ),
            (BatchAction::Hover(HoverParams::default()), "hover"),
            (
                BatchAction::TypeText(TypeTextParams {
                    text: String::new(),
                }),
                "type_text",
            ),
            (
                BatchAction::PressKey(PressKeyParams {
                    key: String::new(),
                    modifiers: None,
                }),
                "press_key",
            ),
            (BatchAction::Scroll(ScrollParams::default()), "scroll"),
            (
                BatchAction::Resize {
                    params: ResizeParams {
                        width: 1280.0,
                        height: 800.0,
                        timeout_ms: None,
                    },
                    wait_for_settle: None,
                },
                "resize",
            ),
            (
                BatchAction::Screenshot {
                    max_width: None,
                    quality: None,
                    format: None,
                    window_id: None,
                },
                "screenshot",
            ),
            (
                BatchAction::WaitForIdle(WaitForIdleParams::default()),
                "wait_for_idle",
            ),
            (
                BatchAction::ListElements { window_id: None },
                "list_elements",
            ),
            (BatchAction::ListWindows {}, "list_windows"),
            (
                BatchAction::SelectWindow(SelectWindowParams {
                    window_id: "primary".into(),
                }),
                "select_window",
            ),
            (BatchAction::Sleep { ms: 100 }, "sleep"),
        ];

        for (action, expected_name) in &cases {
            assert_eq!(
                batch_action_name(action),
                *expected_name,
                "batch_action_name mismatch for {expected_name}"
            );

            // Verify the name matches the serde tag so output labels are consistent
            let json = serde_json::to_string(action).unwrap();
            assert!(
                json.contains(&format!("\"action\":\"{expected_name}\"")),
                "serde tag mismatch for {expected_name}: {json}"
            );
        }
    }

    #[test]
    fn deserialize_resize_action_variants() {
        let json =
            r#"{"action": "resize", "width": 1024, "height": 768, "wait_for_settle": false}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Resize {
                params: ResizeParams {
                    width,
                    height,
                    timeout_ms: None,
                },
                wait_for_settle: Some(false),
            } if (width - 1024.0).abs() < 1e-3 && (height - 768.0).abs() < 1e-3
        ));
    }

    #[test]
    fn mcp_param_schemas_flatten_element_target_and_preserve_drag_fields() {
        let click_schema = serde_json::to_value(schemars::schema_for!(ClickParams)).unwrap();
        let click_props = click_schema["properties"]
            .as_object()
            .expect("ClickParams should have top-level properties");
        for key in ["element_id", "label", "x", "y", "button"] {
            assert!(
                click_props.contains_key(key),
                "ClickParams schema missing `{key}`: {click_schema}"
            );
        }
        assert!(!click_props.contains_key("target"));

        let hover_schema = serde_json::to_value(schemars::schema_for!(HoverParams)).unwrap();
        let hover_props = hover_schema["properties"]
            .as_object()
            .expect("HoverParams should have top-level properties");
        for key in ["element_id", "label", "x", "y"] {
            assert!(
                hover_props.contains_key(key),
                "HoverParams schema missing `{key}`: {hover_schema}"
            );
        }

        let scroll_schema = serde_json::to_value(schemars::schema_for!(ScrollParams)).unwrap();
        let scroll_props = scroll_schema["properties"]
            .as_object()
            .expect("ScrollParams should have top-level properties");
        for key in ["dx", "dy", "element_id", "label", "x", "y"] {
            assert!(
                scroll_props.contains_key(key),
                "ScrollParams schema missing `{key}`: {scroll_schema}"
            );
        }

        let drag_schema = serde_json::to_value(schemars::schema_for!(DragParams)).unwrap();
        let drag_props = drag_schema["properties"]
            .as_object()
            .expect("DragParams should have top-level properties");
        for key in [
            "from_element_id",
            "from_label",
            "from_x",
            "from_y",
            "to_element_id",
            "to_label",
            "to_x",
            "to_y",
            "dx",
            "dy",
            "button",
            "steps",
        ] {
            assert!(
                drag_props.contains_key(key),
                "DragParams schema missing `{key}`: {drag_schema}"
            );
        }

        // BatchAction schema also generates cleanly with flattened/referenced fields on variants.
        let batch_schema = serde_json::to_value(schemars::schema_for!(BatchParams)).unwrap();
        assert!(batch_schema["properties"]["actions"].is_object());
        let batch_action_schema = serde_json::to_value(schemars::schema_for!(BatchAction)).unwrap();
        let variants = batch_action_schema["oneOf"]
            .as_array()
            .expect("BatchAction schema should have oneOf variants");
        assert!(
            variants.iter().any(|v| {
                v["properties"]["action"]["const"] == "click" && v["$ref"] == "#/$defs/ClickParams"
            }),
            "BatchAction Click schema missing ClickParams ref: {batch_action_schema}"
        );
        let defs_click = batch_action_schema["$defs"]["ClickParams"]["properties"]
            .as_object()
            .expect("ClickParams def should have properties");
        for key in ["element_id", "label", "x", "y", "button"] {
            assert!(
                defs_click.contains_key(key),
                "BatchAction ClickParams def missing `{key}`: {batch_action_schema}"
            );
        }
        assert!(
            variants.iter().any(|v| {
                v["properties"]["action"]["const"] == "resize"
                    && v["properties"]["width"].is_object()
                    && v["properties"]["height"].is_object()
                    && v["properties"]["wait_for_settle"].is_object()
            }),
            "BatchAction Resize schema missing flattened fields: {batch_action_schema}"
        );
    }

    #[test]
    fn format_tracing_snapshot_formats_span_and_event_fields() {
        use crate::protocol::ProtocolMessage;
        use std::collections::HashMap;

        let mut fields = HashMap::new();
        fields.insert("quads".into(), serde_json::json!(42));
        let messages = vec![
            ProtocolMessage::SpanOpen {
                id: 1,
                parent_id: None,
                name: "render".into(),
                target: "lumina::compositor".into(),
                level: "INFO".into(),
                fields: fields.clone(),
                timestamp_us: 100,
            },
            ProtocolMessage::TracingEvent {
                span_id: Some(1),
                target: "lumina::compositor".into(),
                level: "DEBUG".into(),
                message: "drawn".into(),
                fields,
                timestamp_us: 200,
            },
            ProtocolMessage::SpanClose {
                id: 1,
                duration_us: 1500,
            },
        ];
        let rendered = format_tracing_snapshot(&messages);
        assert!(rendered.contains("SPAN render (lumina::compositor) {quads=42}"));
        assert!(rendered.contains("drawn (lumina::compositor) {quads=42}"));
        assert!(rendered.contains("render completed in 1.50ms"));
    }

    #[test]
    fn format_frame_stats_includes_profile_percentiles_and_phases() {
        use crate::protocol::{
            WireCapturePhase, WireCpuSpan, WireDeltaUploadStats, WireFrameCapture,
            WireFrameProfile, WireTextCacheStats,
        };

        let make = |n: u64, wall_us: f64, layout_us: f64, dmg: f32| WireFrameCapture {
            frame_number: n,
            phases: vec![WireCapturePhase {
                name: "scene".into(),
                draw_calls: 4,
                instances: 200,
                render_target_size: (1280, 800),
                gpu_us: None,
            }],
            quad_count: 200,
            text_region_count: 24,
            render_target_count: 1,
            gpu_timing: None,
            profile: Some(WireFrameProfile {
                wall_time_us: wall_us,
                cpu_phases: vec![
                    WireCpuSpan {
                        label: "app:rebuild".into(),
                        duration_us: 100.0,
                    },
                    WireCpuSpan {
                        label: "app:layout".into(),
                        duration_us: layout_us,
                    },
                ],
                damage_region_count: 1,
                damage_area_fraction: dmg,
                delta_upload: WireDeltaUploadStats {
                    total_instances: 200,
                    dirty_instances: 20,
                    bytes_uploaded: 2048,
                    full_upload: false,
                },
                text_cache: Some(WireTextCacheStats {
                    hits: 90,
                    misses: 10,
                    stale_misses: 0,
                    entries: 100,
                }),
            }),
        };

        let captures = vec![
            make(1, 1000.0, 200.0, 0.1),
            make(2, 2000.0, 400.0, 0.2),
            make(3, 8000.0, 1500.0, 1.0),
        ];
        let report = format_frame_stats(&captures);
        assert!(report.contains("CPU frame time:"));
        assert!(report.contains("p50=2000us"));
        assert!(report.contains("p95=8000us"));
        assert!(report.contains("Damage area:"));
        assert!(report.contains("full_redraws=1/3"));
        assert!(report.contains("Text cache:"));
        assert!(report.contains("hit_rate=90.0%"));
        assert!(report.contains("app:layout"));
    }

    #[test]
    fn format_tree_truncates_multibyte_utf8_on_char_boundary() {
        let mut node = WidgetSnapshot::default();
        node.id = 7;
        node.type_name = "Label".into();
        // 23 ASCII bytes + 3-byte em-dash at byte 23..26 + trailing text:
        // slicing `&text[..24]` previously panicked on a non-char boundary.
        node.text = Some(format!("{}—trailing", "a".repeat(23)));
        let rendered = format_tree(&node, 0);
        assert!(rendered.contains(&format!("\"{}—…\"", "a".repeat(23))));
    }

    #[tokio::test]
    async fn listen_accepts_browser_app_drives_input_screenshot_and_reattaches_after_reload() {
        use base64::Engine;
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let server = LuminaMcpServer::new();
        let listen_msg = server
            .listen(Parameters(ListenParams {
                port: Some(0),
                host: Some("127.0.0.1".into()),
                wait: Some(false),
                timeout_secs: None,
            }))
            .await;
        assert!(
            listen_msg.starts_with("Listening on ws://127.0.0.1:"),
            "unexpected listen response: {listen_msg}"
        );
        let url = server.ws_url.lock().await.clone();

        // Spawn simulated browser tab #1 (connects out to lumina-mcp).
        let url1 = url.clone();
        let tab1 = tokio::spawn(async move {
            let (mut ws, _) = tokio_tungstenite::connect_async(&url1)
                .await
                .expect("tab1 connect");

            let mut root = WidgetSnapshot::default();
            root.id = 1;
            root.type_name = "Button".into();
            root.display_label = "Submit".into();
            root.label = Some("Submit".into());
            root.bounds = [10.0, 20.0, 100.0, 40.0];

            // Minimal valid 1x1 RGBA PNG encoded in base64.
            let mut png_bytes = std::io::Cursor::new(Vec::new());
            image::write_buffer_with_format(
                &mut png_bytes,
                &[255, 0, 0, 255],
                1,
                1,
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            )
            .expect("encode 1x1 png");
            let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes.into_inner());

            let mut saw_click = false;
            let mut saw_screenshot = false;
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let msg: crate::protocol::ProtocolMessage =
                    serde_json::from_str(&text).expect("parse command");
                match msg {
                    crate::protocol::ProtocolMessage::Command(
                        crate::protocol::InspectorCommand::RequestSnapshot,
                    ) => {
                        let json =
                            serde_json::to_string(&crate::protocol::ProtocolMessage::Snapshot {
                                root: root.clone(),
                            })
                            .expect("serialize snapshot");
                        ws.send(Message::Text(json.into()))
                            .await
                            .expect("send snap");
                    }
                    crate::protocol::ProtocolMessage::Command(
                        crate::protocol::InspectorCommand::InjectInput { seq, .. },
                    ) => {
                        saw_click = true;
                        let ack =
                            serde_json::to_string(&crate::protocol::ProtocolMessage::InputAck {
                                seq,
                                error: None,
                            })
                            .expect("serialize ack");
                        ws.send(Message::Text(ack.into())).await.expect("send ack");
                    }
                    crate::protocol::ProtocolMessage::Command(
                        crate::protocol::InspectorCommand::CaptureScreenshot,
                    ) => {
                        saw_screenshot = true;
                        let shot =
                            serde_json::to_string(&crate::protocol::ProtocolMessage::Screenshot {
                                width: 1,
                                height: 1,
                                png_base64: png_b64.clone(),
                            })
                            .expect("serialize shot");
                        ws.send(Message::Text(shot.into()))
                            .await
                            .expect("send shot");
                        break;
                    }
                    _ => {}
                }
            }
            let _ = ws.close(None).await;
            (saw_click, saw_screenshot)
        });

        // Drive tab #1 via MCP tools.
        let tree_text = server
            .list_elements(Parameters(ListElementsParams::default()))
            .await;
        assert!(tree_text.contains("Submit"), "tree: {tree_text}");

        let click_text = server
            .click(Parameters(ClickParams {
                target: ElementTarget {
                    label: Some("Submit".into()),
                    ..Default::default()
                },
                button: None,
            }))
            .await;
        assert!(click_text.contains("Clicked"), "click: {click_text}");

        let shot_res = server
            .screenshot(Parameters(ScreenshotParams {
                full_screen: Some(false),
                max_width: Some(0),
                quality: None,
                format: Some("png".into()),
                window_id: None,
            }))
            .await
            .expect("screenshot call");
        assert_ne!(
            shot_res.is_error,
            Some(true),
            "screenshot error: {shot_res:?}"
        );

        let (saw_click, saw_screenshot) = tab1.await.expect("tab1 join");
        assert!(saw_click);
        assert!(saw_screenshot);

        // Simulated reload: tab #2 connects on the same port and answers RequestSnapshot.
        let url2 = url.clone();
        let tab2 = tokio::spawn(async move {
            let (mut ws, _) = tokio_tungstenite::connect_async(&url2)
                .await
                .expect("tab2 connect");
            let mut root = WidgetSnapshot::default();
            root.id = 2;
            root.type_name = "Label".into();
            root.display_label = "Reloaded".into();
            root.label = Some("Reloaded".into());
            root.bounds = [0.0, 0.0, 200.0, 40.0];

            while let Some(Ok(Message::Text(text))) = ws.next().await {
                if let Ok(crate::protocol::ProtocolMessage::Command(
                    crate::protocol::InspectorCommand::RequestSnapshot,
                )) = serde_json::from_str(&text)
                {
                    let json = serde_json::to_string(&crate::protocol::ProtocolMessage::Snapshot {
                        root: root.clone(),
                    })
                    .expect("serialize reloaded snapshot");
                    ws.send(Message::Text(json.into()))
                        .await
                        .expect("send snap");
                    break;
                }
            }
        });

        let reloaded_text = server
            .list_elements(Parameters(ListElementsParams::default()))
            .await;
        assert!(
            reloaded_text.contains("Reloaded"),
            "reloaded tree: {reloaded_text}"
        );
        let _ = tab2.await;
        server.stop_listener().await;
    }

    #[test]
    fn screenshot_params_accept_optional_window_id() {
        let default_params: ScreenshotParams = serde_json::from_str("{}").unwrap();
        assert_eq!(default_params.window_id, None);
        assert_eq!(default_params.full_screen, None);

        let targeted: ScreenshotParams =
            serde_json::from_str(r#"{"window_id": "window-2", "format": "png"}"#).unwrap();
        assert_eq!(targeted.window_id.as_deref(), Some("window-2"));
        assert_eq!(targeted.format.as_deref(), Some("png"));

        let schema = serde_json::to_value(schemars::schema_for!(ScreenshotParams)).unwrap();
        let props = schema["properties"]
            .as_object()
            .expect("ScreenshotParams properties");
        assert!(props.contains_key("window_id"), "{schema}");
        assert!(props.contains_key("full_screen"), "{schema}");
    }

    #[test]
    fn format_window_list_shows_flags_titles_and_dimensions() {
        use crate::protocol::WindowSummary;

        let list = ws_client::WindowList {
            windows: vec![
                WindowSummary::new("primary", "Main", 1600, 1200, 2.0, true, true),
                WindowSummary::new("window-2", "Inspector", 800, 1000, 2.0, false, false),
            ],
            selected_window_id: Some("window-2".into()),
        };
        let rendered = format_window_list(&list);
        assert!(rendered.contains("Windows (2 open, active target: window-2):"));
        assert!(rendered.contains(
            "- primary [primary] [focused] \"Main\" 1600x1200 @ 2.00x (800x600 logical)"
        ));
        assert!(
            rendered
                .contains("- window-2 [selected] \"Inspector\" 800x1000 @ 2.00x (400x500 logical)")
        );
    }

    #[tokio::test]
    async fn multi_window_mcp_tools_list_select_inspect_and_screenshot_target_window() {
        use crate::protocol::{InspectorCommand, ProtocolMessage, WindowSummary};
        use base64::Engine;
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let server = LuminaMcpServer::new();
        let listen_msg = server
            .listen(Parameters(ListenParams {
                port: Some(0),
                host: Some("127.0.0.1".into()),
                wait: Some(false),
                timeout_secs: None,
            }))
            .await;
        assert!(listen_msg.starts_with("Listening on ws://127.0.0.1:"));
        let url = server.ws_url.lock().await.clone();

        let app_task = tokio::spawn(async move {
            let (mut ws, _) = tokio_tungstenite::connect_async(&url)
                .await
                .expect("app connect");

            let windows = vec![
                WindowSummary::new("primary", "Editor", 1600, 1200, 2.0, true, true),
                WindowSummary::new("palette", "Colors", 600, 800, 2.0, false, false),
            ];
            let mut active = "primary".to_string();

            let make_tree = |label: &str| {
                let mut root = WidgetSnapshot::default();
                root.id = 1;
                root.type_name = "Label".into();
                root.display_label = label.into();
                root.label = Some(label.into());
                root.bounds = [0.0, 0.0, 200.0, 40.0];
                root
            };

            let mut png_bytes = std::io::Cursor::new(Vec::new());
            image::write_buffer_with_format(
                &mut png_bytes,
                &[0, 128, 255, 255],
                1,
                1,
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            )
            .expect("encode 1x1 png");
            let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes.into_inner());
            let mut screenshot_targets = Vec::new();

            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let msg: ProtocolMessage = serde_json::from_str(&text).expect("parse cmd");
                let reply = match msg {
                    ProtocolMessage::Command(InspectorCommand::ListWindows) => {
                        Some(ProtocolMessage::WindowList {
                            windows: windows.clone(),
                            selected_window_id: Some(active.clone()),
                        })
                    }
                    ProtocolMessage::Command(InspectorCommand::SelectWindow { window_id }) => {
                        if windows.iter().any(|w| w.id == window_id) {
                            active = window_id.clone();
                            Some(ProtocolMessage::WindowSelected { window_id })
                        } else {
                            Some(ProtocolMessage::WindowSelectFailed {
                                window_id,
                                reason: "window not found".into(),
                            })
                        }
                    }
                    ProtocolMessage::Command(InspectorCommand::RequestSnapshot) => {
                        let label = if active == "palette" {
                            "Color Swatch"
                        } else {
                            "Editor Canvas"
                        };
                        Some(ProtocolMessage::Snapshot {
                            root: make_tree(label),
                        })
                    }
                    ProtocolMessage::Command(InspectorCommand::CaptureScreenshot) => {
                        screenshot_targets.push(active.clone());
                        Some(ProtocolMessage::Screenshot {
                            width: 1,
                            height: 1,
                            png_base64: png_b64.clone(),
                        })
                    }
                    _ => None,
                };
                if let Some(reply) = reply {
                    let json = serde_json::to_string(&reply).expect("serialize reply");
                    ws.send(Message::Text(json.into()))
                        .await
                        .expect("send reply");
                }
            }
            screenshot_targets
        });

        let list_text = server.list_windows().await;
        assert!(
            list_text.contains("Windows (2 open, active target: primary):"),
            "{list_text}"
        );
        assert!(list_text.contains("palette"), "{list_text}");

        // Initial tree comes from primary.
        let primary_tree = server
            .list_elements(Parameters(ListElementsParams::default()))
            .await;
        assert!(primary_tree.contains("Editor Canvas"), "{primary_tree}");

        // Unknown window returns a clear error.
        let bad_select = server
            .select_window(Parameters(SelectWindowParams {
                window_id: "nonexistent".into(),
            }))
            .await;
        assert!(
            bad_select.contains("Failed to select window"),
            "{bad_select}"
        );
        assert!(bad_select.contains("window not found"), "{bad_select}");

        // Selecting palette invalidates cached primary snapshot so list_elements reads palette.
        let ok_select = server
            .select_window(Parameters(SelectWindowParams {
                window_id: "palette".into(),
            }))
            .await;
        assert_eq!(ok_select, "Selected window \"palette\"");

        let palette_tree = server
            .list_elements(Parameters(ListElementsParams::default()))
            .await;
        assert!(palette_tree.contains("Color Swatch"), "{palette_tree}");

        // Screenshot with explicit window_id switches back to primary before capturing.
        let shot = server
            .screenshot(Parameters(ScreenshotParams {
                window_id: Some("primary".into()),
                format: Some("png".into()),
                max_width: Some(0),
                ..Default::default()
            }))
            .await
            .expect("screenshot primary");
        assert_ne!(shot.is_error, Some(true), "shot error: {shot:?}");

        // Screenshot with unknown window_id returns an error immediately (no OS fallback).
        let bad_shot = server
            .screenshot(Parameters(ScreenshotParams {
                window_id: Some("missing".into()),
                ..Default::default()
            }))
            .await
            .expect("screenshot missing");
        assert_eq!(
            bad_shot.is_error,
            Some(true),
            "expected error: {bad_shot:?}"
        );

        // Disconnect cleanly so app_task finishes and returns captured targets.
        server.stop_listener().await;
        *server.ws_client.lock().await = None;
        let targets = app_task.await.expect("app task join");
        assert_eq!(targets, vec!["primary".to_string()]);
    }
}
