//! MCP server exposing Lumina inspection and interaction tools.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Content, ServerCapabilities, ServerInfo};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::app_launcher::AppLauncher;
use super::input::InputDriver;
use super::screenshot;
use super::ws_client::{self, DevToolsClient};

const DEFAULT_WS_URL: &str = "ws://127.0.0.1:9229";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConnectParams {
    /// WebSocket URL (default: ws://127.0.0.1:9229).
    pub url: Option<String>,
}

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
    /// Cargo features to enable (e.g., "devtools" or "devtools-server").
    pub features: Option<String>,
    /// Project directory override. Useful when targeting a different project
    /// (lumina vs lumina-ui vs lumina-builder) or a git worktree. If omitted,
    /// uses LUMINA_PROJECT_DIR or the default.
    pub project_dir: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClickParams {
    /// Element ID to click.
    pub element_id: Option<u64>,
    /// Element label to search for.
    pub label: Option<String>,
    /// Screen X coordinate.
    pub x: Option<f32>,
    /// Screen Y coordinate.
    pub y: Option<f32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HoverParams {
    /// Element ID to hover over.
    pub element_id: Option<u64>,
    /// Element label to search for.
    pub label: Option<String>,
    /// Screen X coordinate.
    pub x: Option<f32>,
    /// Screen Y coordinate.
    pub y: Option<f32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeTextParams {
    /// The text string to type.
    pub text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PressKeyParams {
    /// Key name: enter, tab, escape, space, up, down, left, right, f1-f12, or a single character.
    pub key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScrollParams {
    /// Horizontal scroll amount (positive = right).
    pub dx: Option<i32>,
    /// Vertical scroll amount (positive = up).
    pub dy: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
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
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResizeParams {
    /// Target window content width in logical pixels.
    pub width: f32,
    /// Target window content height in logical pixels.
    pub height: f32,
    /// Maximum milliseconds to wait for the size to settle (default: 3000).
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WaitForIdleParams {
    /// Maximum wait time in milliseconds (default: 5000).
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FrameStatsParams {
    /// Number of frames to capture (default: 60).
    pub frame_count: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetDebugOverlayParams {
    /// Mode: "none", "z_index", "render_layer", "material_id", "wireframe".
    pub mode: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TracingSnapshotParams {
    /// Duration to capture in milliseconds (default: 1000).
    pub duration_ms: Option<u64>,
    /// Minimum tracing level: "trace", "debug", "info" (default: "debug").
    pub level: Option<String>,
    /// Target filter prefix (default: "lumina").
    pub target: Option<String>,
}

#[derive(Debug, Deserialize, serde::Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BatchAction {
    /// Click on an element by ID, label, or coordinates.
    Click {
        element_id: Option<u64>,
        label: Option<String>,
        x: Option<f32>,
        y: Option<f32>,
    },
    /// Hover over an element by ID, label, or coordinates.
    Hover {
        element_id: Option<u64>,
        label: Option<String>,
        x: Option<f32>,
        y: Option<f32>,
    },
    /// Type a text string.
    TypeText { text: String },
    /// Press a key.
    PressKey { key: String },
    /// Scroll the mouse wheel.
    Scroll { dx: Option<i32>, dy: Option<i32> },
    /// Take a screenshot (window only, no full_screen option).
    Screenshot {
        max_width: Option<u32>,
        quality: Option<u8>,
        format: Option<String>,
    },
    /// Wait for UI to settle.
    WaitForIdle { timeout_ms: Option<u64> },
    /// Get the element tree.
    ListElements {},
    /// Pause execution (capped at 5000ms).
    Sleep { ms: u64 },
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Sequence of actions to execute in order.
    pub actions: Vec<BatchAction>,
    /// If true, continue executing remaining actions after an error (default: false).
    pub continue_on_error: Option<bool>,
}

enum BatchStepResult {
    Text(String),
    Image { base64: String, mime: &'static str },
    Error(String),
}

fn batch_action_name(action: &BatchAction) -> &'static str {
    match action {
        BatchAction::Click { .. } => "click",
        BatchAction::Hover { .. } => "hover",
        BatchAction::TypeText { .. } => "type_text",
        BatchAction::PressKey { .. } => "press_key",
        BatchAction::Scroll { .. } => "scroll",
        BatchAction::Screenshot { .. } => "screenshot",
        BatchAction::WaitForIdle { .. } => "wait_for_idle",
        BatchAction::ListElements {} => "list_elements",
        BatchAction::Sleep { .. } => "sleep",
    }
}

#[derive(Clone)]
pub struct LuminaMcpServer {
    ws_client: Arc<Mutex<Option<DevToolsClient>>>,
    input: Arc<InputDriver>,
    launcher: Arc<Mutex<AppLauncher>>,
    ws_url: Arc<Mutex<String>>,
    /// Cached window content origin (screen coords). Cleared on each launch.
    window_origin: Arc<Mutex<Option<(i32, i32)>>>,
    tool_router: ToolRouter<Self>,
}

impl LuminaMcpServer {
    pub fn new() -> Result<Self, anyhow::Error> {
        let input = InputDriver::new()
            .map_err(|e| anyhow::anyhow!("failed to create input driver: {e}"))?;

        Ok(Self {
            ws_client: Arc::new(Mutex::new(None)),
            input: Arc::new(input),
            launcher: Arc::new(Mutex::new(AppLauncher::new())),
            ws_url: Arc::new(Mutex::new(DEFAULT_WS_URL.to_string())),
            window_origin: Arc::new(Mutex::new(None)),
            tool_router: Self::tool_router(),
        })
    }

    async fn ensure_connected(&self) -> Result<(), String> {
        let mut client = self.ws_client.lock().await;
        if client.is_none() {
            let url = self.ws_url.lock().await.clone();
            let c = DevToolsClient::connect(&url)
                .await
                .map_err(|e| format!("Failed to connect to {url}: {e}"))?;
            *client = Some(c);
        }
        Ok(())
    }

    /// Resolves element/label/raw coordinates to absolute screen coordinates.
    ///
    /// Widget bounds from the snapshot are content-relative (0,0 = top-left of
    /// the Lumina content area). We add the window's content origin on screen
    /// so click/hover land in the right place.
    async fn resolve_coords(
        &self,
        element_id: Option<u64>,
        label: Option<&str>,
        x: Option<f32>,
        y: Option<f32>,
    ) -> Result<(i32, i32), String> {
        // Get the content origin first (needs ws_client lock internally),
        // so we don't deadlock when we later lock ws_client for the snapshot.
        let (ox, oy) = self.content_origin().await;

        if let Some(id) = element_id {
            self.ensure_connected().await?;
            let client = self.ws_client.lock().await;
            let client = client.as_ref().ok_or("not connected")?;
            let snapshot = client.get_snapshot().await.map_err(|e| e.to_string())?;
            let el = ws_client::find_element(&snapshot, id)
                .ok_or_else(|| format!("Element {id} not found"))?;
            let (cx, cy) = ws_client::element_center(&el.bounds);
            return Ok((cx as i32 + ox, cy as i32 + oy));
        }

        if let Some(lbl) = label {
            self.ensure_connected().await?;
            let client = self.ws_client.lock().await;
            let client = client.as_ref().ok_or("not connected")?;
            let snapshot = client.get_snapshot().await.map_err(|e| e.to_string())?;
            let el = ws_client::find_element_by_label(&snapshot, lbl)
                .ok_or_else(|| format!("No element matching \"{lbl}\""))?;
            let (cx, cy) = ws_client::element_center(&el.bounds);
            return Ok((cx as i32 + ox, cy as i32 + oy));
        }

        match (x, y) {
            (Some(x), Some(y)) => Ok((x as i32 + ox, y as i32 + oy)),
            _ => Err("Provide element_id, label, or x/y coordinates".into()),
        }
    }

    /// Returns the screen coordinates of the app window's content origin
    /// (top-left of the content area, below the title bar).
    ///
    /// Queries the running app via the devtools protocol. The app uses
    /// `winit::Window::inner_position()` which returns exact screen
    /// coordinates — no title bar guessing, fully cross-platform.
    async fn content_origin(&self) -> (i32, i32) {
        let cached = self.window_origin.lock().await;
        if let Some(origin) = *cached {
            return origin;
        }
        drop(cached);

        let client = self.ws_client.lock().await;
        let origin = if let Some(client) = client.as_ref() {
            match client.get_window_info().await {
                Ok(info) => {
                    // inner_position() returns physical pixels; enigo and
                    // Lumina layout use logical points. Convert by dividing
                    // by the scale factor.
                    let scale = info.scale_factor;
                    (
                        (info.content_x as f64 / scale).round() as i32,
                        (info.content_y as f64 / scale).round() as i32,
                    )
                }
                Err(_) => (0, 0),
            }
        } else {
            (0, 0)
        };

        *self.window_origin.lock().await = Some(origin);
        origin
    }

    async fn execute_batch_step(&self, action: &BatchAction) -> BatchStepResult {
        match action {
            BatchAction::Click {
                element_id,
                label,
                x,
                y,
            } => match self
                .resolve_coords(*element_id, label.as_deref(), *x, *y)
                .await
            {
                Ok((sx, sy)) => match self.input.click(sx, sy) {
                    Ok(()) => BatchStepResult::Text(format!("clicked at ({sx}, {sy})")),
                    Err(e) => BatchStepResult::Error(format!("click failed: {e}")),
                },
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::Hover {
                element_id,
                label,
                x,
                y,
            } => match self
                .resolve_coords(*element_id, label.as_deref(), *x, *y)
                .await
            {
                Ok((sx, sy)) => {
                    if let Err(e) = self.input.move_to(sx, sy) {
                        return BatchStepResult::Error(format!("move failed: {e}"));
                    }
                    if let Some(id) = element_id {
                        let client = self.ws_client.lock().await;
                        if let Some(c) = client.as_ref() {
                            let _ = c.highlight(*id).await;
                        }
                    }
                    BatchStepResult::Text(format!("moved to ({sx}, {sy})"))
                }
                Err(e) => BatchStepResult::Error(e),
            },

            BatchAction::TypeText { text } => match self.input.type_text(text) {
                Ok(()) => BatchStepResult::Text(format!("typed \"{text}\"")),
                Err(e) => BatchStepResult::Error(format!("type failed: {e}")),
            },

            BatchAction::PressKey { key } => match self.input.press_key(key) {
                Ok(()) => BatchStepResult::Text(format!("pressed {key}")),
                Err(e) => BatchStepResult::Error(format!("key press failed: {e}")),
            },

            BatchAction::Scroll { dx, dy } => {
                let dx = (*dx).unwrap_or(0);
                let dy = (*dy).unwrap_or(0);
                match self.input.scroll(dx, dy) {
                    Ok(()) => BatchStepResult::Text(format!("scrolled dx={dx}, dy={dy}")),
                    Err(e) => BatchStepResult::Error(format!("scroll failed: {e}")),
                }
            }

            BatchAction::Screenshot {
                max_width,
                quality,
                format,
            } => {
                let max_width = *max_width;
                let quality = *quality;

                // Always capture window region (no full_screen in batch).
                let region = {
                    let guard = self.ws_client.lock().await;
                    let info = match guard.as_ref() {
                        Some(c) => c.get_window_info().await.ok(),
                        None => None,
                    };
                    drop(guard);
                    info.map(|info| {
                        let scale = info.scale_factor;
                        (
                            (info.content_x as f64 / scale).round() as i32,
                            (info.content_y as f64 / scale).round() as i32,
                            (info.content_width as f64 / scale).round() as i32,
                            (info.content_height as f64 / scale).round() as i32,
                        )
                    })
                };

                let png_bytes = match region {
                    Some((x, y, w, h)) => screenshot::capture_region(x, y, w, h).await,
                    None => screenshot::capture_screenshot().await,
                };

                match png_bytes {
                    Ok(raw_png) => {
                        let mw = match max_width {
                            Some(0) => None,
                            Some(w) => Some(w),
                            None => Some(800),
                        };
                        let q = match format.as_deref() {
                            Some("png") => None,
                            _ => Some(quality.unwrap_or(75)),
                        };
                        match screenshot::process_image(raw_png, mw, q) {
                            Ok(processed) => {
                                let b64 = base64::engine::general_purpose::STANDARD
                                    .encode(&processed.bytes);
                                BatchStepResult::Image {
                                    base64: b64,
                                    mime: processed.mime_type,
                                }
                            }
                            Err(e) => {
                                BatchStepResult::Error(format!("image processing failed: {e}"))
                            }
                        }
                    }
                    Err(e) => BatchStepResult::Error(format!("screenshot failed: {e}")),
                }
            }

            BatchAction::WaitForIdle { timeout_ms } => {
                if let Err(e) = self.ensure_connected().await {
                    return BatchStepResult::Error(e);
                }
                let timeout = Duration::from_millis((*timeout_ms).unwrap_or(5000));
                let start = tokio::time::Instant::now();

                let client = self.ws_client.lock().await;
                let Some(client) = client.as_ref() else {
                    return BatchStepResult::Error("not connected".to_string());
                };

                let mut last_json = String::new();
                while start.elapsed() < timeout {
                    match client.request_snapshot().await {
                        Ok(snapshot) => {
                            let json = serde_json::to_string(&snapshot).unwrap_or_default();
                            if json == last_json && !last_json.is_empty() {
                                let ms = start.elapsed().as_millis();
                                return BatchStepResult::Text(format!("settled in {ms}ms"));
                            }
                            last_json = json;
                        }
                        Err(e) => {
                            return BatchStepResult::Error(format!("snapshot error: {e}"));
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                BatchStepResult::Error(format!("timed out after {}ms", timeout.as_millis()))
            }

            BatchAction::ListElements {} => {
                if let Err(e) = self.ensure_connected().await {
                    return BatchStepResult::Error(e);
                }
                let client = self.ws_client.lock().await;
                let Some(client) = client.as_ref() else {
                    return BatchStepResult::Error("not connected".to_string());
                };
                match client.get_snapshot().await {
                    Ok(snapshot) => {
                        BatchStepResult::Text(format!("\n{}", format_tree(&snapshot, 0)))
                    }
                    Err(e) => BatchStepResult::Error(format!("failed to get tree: {e}")),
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

fn format_tree(node: &crate::protocol::WidgetSnapshot, indent: usize) -> String {
    let prefix = "  ".repeat(indent);
    let b = &node.bounds;
    let type_badge = abbreviate_type(&node.type_name);

    // Smart display label: prefer the a11y label, fall back to dimensions
    let display_label = match &node.label {
        Some(lbl) => lbl.clone(),
        None => format_dims(b[2], b[3]),
    };

    let mut s = format!(
        "{prefix}[{}] {} \"{}\" @ ({:.0}, {:.0}, {:.0}x{:.0})",
        node.id, type_badge, display_label, b[0], b[1], b[2], b[3],
    );

    // Text content hint — quoted, truncated to 24 chars
    if let Some(text) = &node.text {
        if text.len() > 24 {
            s.push_str(&format!(" \"{}…\"", &text[..24]));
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

    s.push('\n');
    for child in &node.children {
        s.push_str(&format_tree(child, indent + 1));
    }
    s
}

/// Shortens type names for compact display, matching lumina-ui's inspector badges.
fn abbreviate_type(type_name: &str) -> &str {
    match type_name {
        "Container" => "Box",
        "TextField" => "Input",
        "Navigation" => "Nav",
        "ProgressBar" => "Progress",
        "RadioButton" => "Radio",
        "StaticText" => "Text",
        other => other,
    }
}

fn format_dims(w: f32, h: f32) -> String {
    format!("{}x{}", fmt_int(w), fmt_int(h))
}

fn fmt_int(v: f32) -> String {
    if (v - v.round()).abs() < 0.1 {
        format!("{}", v as i32)
    } else {
        format!("{:.1}", v)
    }
}

fn format_frame_stats(captures: &[crate::protocol::WireFrameCapture]) -> String {
    let n = captures.len() as f64;
    let avg_quads = captures.iter().map(|c| c.quad_count as f64).sum::<f64>() / n;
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
         \n  Quads:             avg={:.1}\
         \n  Text regions:      avg={:.1}\
         \n  Render targets:    avg={:.1}\n",
        captures.len(),
        avg_draws,
        min_draws,
        max_draws,
        avg_quads,
        avg_text,
        avg_rt,
    );

    // GPU timing summary
    if !gpu_totals.is_empty() {
        let gpu_n = gpu_totals.len() as f64;
        let avg_gpu = gpu_totals.iter().sum::<f64>() / gpu_n;
        let min_gpu = gpu_totals.iter().cloned().reduce(f64::min).unwrap_or(0.0);
        let max_gpu = gpu_totals.iter().cloned().reduce(f64::max).unwrap_or(0.0);
        s.push_str(&format!(
            "\n  GPU frame time:    avg={:.0}us  min={:.0}us  max={:.0}us\n",
            avg_gpu, min_gpu, max_gpu,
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
                let fields_str: Vec<String> =
                    fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
                let fields_display = if fields_str.is_empty() {
                    String::new()
                } else {
                    format!(" {{{}}}", fields_str.join(", "))
                };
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
                let fields_str: Vec<String> =
                    fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
                let fields_display = if fields_str.is_empty() {
                    String::new()
                } else {
                    format!(" {{{}}}", fields_str.join(", "))
                };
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
        description = "Launch a Lumina app and connect to its devtools server. Specify `example` to run a cargo example, `bin` to run a binary target, or neither to run the crate's default binary. Set `project_dir` to target a different crate (e.g. lumina-builder)."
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
        let url = self.ws_url.lock().await.clone();

        let mut launcher = self.launcher.lock().await;
        if launcher.is_running() {
            let _ = launcher.kill().await;
            *self.ws_client.lock().await = None;
        }
        // Clear cached window position for the new app
        *self.window_origin.lock().await = None;

        if let Err(e) = launcher
            .launch(
                params.example.as_deref(),
                params.bin.as_deref(),
                params.features.as_deref(),
                params.project_dir.as_deref(),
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
                *self.ws_client.lock().await = Some(client);
                format!("Launched {target_name} and connected at {url}")
            }
            Err(e) => format!("App running but connection failed: {e}"),
        }
    }

    #[tool(
        description = "Get the widget tree showing all elements with IDs, type badges, accessibility labels, text content, state flags (disabled/selected/checked/expanded), and bounds"
    )]
    async fn list_elements(&self) -> String {
        if let Err(e) = self.ensure_connected().await {
            return format!("Error: {e}");
        }
        let client = self.ws_client.lock().await;
        let Some(client) = client.as_ref() else {
            return "Not connected".to_string();
        };
        match client.get_snapshot().await {
            Ok(snapshot) => format_tree(&snapshot, 0),
            Err(e) => format!("Failed to get tree: {e}"),
        }
    }

    #[tool(description = "Click on a UI element by element_id, label, or x/y coordinates")]
    async fn click(&self, Parameters(params): Parameters<ClickParams>) -> String {
        match self
            .resolve_coords(
                params.element_id,
                params.label.as_deref(),
                params.x,
                params.y,
            )
            .await
        {
            Ok((x, y)) => match self.input.click(x, y) {
                Ok(()) => format!("Clicked at ({x}, {y})"),
                Err(e) => format!("Click failed: {e}"),
            },
            Err(e) => e,
        }
    }

    #[tool(
        description = "Move mouse to hover over a UI element by element_id, label, or x/y coordinates"
    )]
    async fn hover(&self, Parameters(params): Parameters<HoverParams>) -> String {
        match self
            .resolve_coords(
                params.element_id,
                params.label.as_deref(),
                params.x,
                params.y,
            )
            .await
        {
            Ok((x, y)) => {
                if let Err(e) = self.input.move_to(x, y) {
                    return format!("Move failed: {e}");
                }
                if let (Some(id), Some(client)) = (params.element_id, &*self.ws_client.lock().await)
                {
                    let _ = client.highlight(id).await;
                }
                format!("Mouse moved to ({x}, {y})")
            }
            Err(e) => e,
        }
    }

    #[tool(description = "Type a text string using simulated keyboard input")]
    async fn type_text(&self, Parameters(params): Parameters<TypeTextParams>) -> String {
        match self.input.type_text(&params.text) {
            Ok(()) => format!("Typed: \"{}\"", params.text),
            Err(e) => format!("Type failed: {e}"),
        }
    }

    #[tool(
        description = "Press a key: enter, tab, escape, space, arrows, f1-f12, or single character"
    )]
    async fn press_key(&self, Parameters(params): Parameters<PressKeyParams>) -> String {
        match self.input.press_key(&params.key) {
            Ok(()) => format!("Pressed: {}", params.key),
            Err(e) => format!("Key press failed: {e}"),
        }
    }

    #[tool(description = "Scroll the mouse wheel. Positive dy = up, positive dx = right")]
    async fn scroll(&self, Parameters(params): Parameters<ScrollParams>) -> String {
        let dx = params.dx.unwrap_or(0);
        let dy = params.dy.unwrap_or(0);
        match self.input.scroll(dx, dy) {
            Ok(()) => format!("Scrolled dx={dx}, dy={dy}"),
            Err(e) => format!("Scroll failed: {e}"),
        }
    }

    #[tool(
        description = "Capture a screenshot and return it as an image. By default captures just the app window, downscaled to 800px wide, as JPEG quality 75. Use full_screen=true to capture the entire display. Set max_width=0 to disable downscaling. Set format=\"png\" for lossless output."
    )]
    async fn screenshot(
        &self,
        Parameters(params): Parameters<ScreenshotParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let full_screen = params.full_screen.unwrap_or(false);

        // Resolve the window region (if connected) before capturing.
        let region = if full_screen {
            None
        } else {
            let guard = self.ws_client.lock().await;
            let info = match guard.as_ref() {
                Some(c) => c.get_window_info().await.ok(),
                None => None,
            };
            drop(guard);
            info.map(|info| {
                let scale = info.scale_factor;
                (
                    (info.content_x as f64 / scale).round() as i32,
                    (info.content_y as f64 / scale).round() as i32,
                    (info.content_width as f64 / scale).round() as i32,
                    (info.content_height as f64 / scale).round() as i32,
                )
            })
        };

        let png_bytes = match region {
            Some((x, y, w, h)) => screenshot::capture_region(x, y, w, h).await,
            None => screenshot::capture_screenshot().await,
        };

        match png_bytes {
            Ok(raw_png) => {
                let max_width = match params.max_width {
                    Some(0) => None,
                    Some(w) => Some(w),
                    None => Some(800),
                };
                let (quality, mime_override) = match params.format.as_deref() {
                    Some("png") => (None, None),
                    _ => (Some(params.quality.unwrap_or(75)), None),
                };

                match screenshot::process_image(raw_png, max_width, quality) {
                    Ok(processed) => {
                        let mime = mime_override.unwrap_or(processed.mime_type);
                        let b64 =
                            base64::engine::general_purpose::STANDARD.encode(&processed.bytes);
                        Ok(CallToolResult::success(vec![Content::image(b64, mime)]))
                    }
                    Err(e) => Ok(CallToolResult::error(vec![Content::text(format!(
                        "Image processing failed: {e}"
                    ))])),
                }
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(format!(
                "Screenshot failed: {e}"
            ))])),
        }
    }

    #[tool(
        description = "Capture render frame statistics. Returns avg/min/max draw calls, quad counts, and phase durations"
    )]
    async fn get_frame_stats(&self, Parameters(params): Parameters<FrameStatsParams>) -> String {
        if let Err(e) = self.ensure_connected().await {
            return format!("Error: {e}");
        }
        let client = self.ws_client.lock().await;
        let Some(client) = client.as_ref() else {
            return "Not connected".to_string();
        };

        let count = params.frame_count.unwrap_or(60);
        let timeout = Duration::from_secs(10);

        match client.collect_frame_captures(count, timeout).await {
            Ok(captures) if captures.is_empty() => {
                "No frame captures received (is the app sending them?)".to_string()
            }
            Ok(captures) => format_frame_stats(&captures),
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
        if !crate::protocol::is_valid_debug_overlay(&params.mode) {
            return format!(
                "Invalid mode \"{}\". Valid: none, z_index, render_layer, material_id, wireframe",
                params.mode
            );
        }

        if let Err(e) = self.ensure_connected().await {
            return format!("Error: {e}");
        }
        let client = self.ws_client.lock().await;
        let Some(client) = client.as_ref() else {
            return "Not connected".to_string();
        };

        match client
            .send_command(crate::protocol::InspectorCommand::SetDebugOverlay {
                mode: params.mode.clone(),
            })
            .await
        {
            Ok(()) => format!("Debug overlay set to \"{}\"", params.mode),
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
        if let Err(e) = self.ensure_connected().await {
            return format!("Error: {e}");
        }
        let client = self.ws_client.lock().await;
        let Some(client) = client.as_ref() else {
            return "Not connected".to_string();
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
        description = "Resize the app window to a target content size in logical pixels (desktop only — the devtools server does not run on wasm). This is a request to the windowing system: the window manager may clamp it (minimum window size, display bounds), so the reported size is the actual resulting content size, which can differ from the target. A clamped resize is a normal outcome, not an error."
    )]
    async fn resize(&self, Parameters(params): Parameters<ResizeParams>) -> String {
        let (w, h) = (params.width, params.height);
        if !w.is_finite()
            || !h.is_finite()
            || !(1.0..=16384.0).contains(&w)
            || !(1.0..=16384.0).contains(&h)
        {
            return format!(
                "Invalid size {w}x{h}: width and height must be between 1 and 16384 logical pixels"
            );
        }

        if let Err(e) = self.ensure_connected().await {
            return format!("Error: {e}");
        }
        let client = self.ws_client.lock().await;
        let Some(client) = client.as_ref() else {
            return "Not connected".to_string();
        };

        let logical = |info: &ws_client::WindowInfo| {
            (
                info.content_width as f64 / info.scale_factor,
                info.content_height as f64 / info.scale_factor,
            )
        };
        let close = |a: f64, b: f64| (a - b).abs() <= 1.0;

        let initial = client.get_window_info().await.ok().map(|i| logical(&i));

        if let Err(e) = client
            .send_command(crate::protocol::InspectorCommand::Resize {
                width: w,
                height: h,
            })
            .await
        {
            return format!("Failed to send resize command: {e}");
        }

        // request_inner_size is a request: window managers clamp it and may
        // apply it asynchronously. Poll until the size settles — at the
        // target, or stably away from it — and report what actually happened.
        let timeout = Duration::from_millis(params.timeout_ms.unwrap_or(3000));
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

        // The window may have moved or changed size — drop the cached
        // content origin so click/hover re-query it.
        *self.window_origin.lock().await = None;

        match outcome {
            Ok((lw, lh, at_target)) if at_target => {
                format!("Resized to {lw:.0}x{lh:.0} logical px")
            }
            Ok((lw, lh, _)) => format!(
                "Requested {w:.0}x{h:.0}, settled at {lw:.0}x{lh:.0} logical px (clamped by the window manager)"
            ),
            Err(e) => e,
        }
    }

    #[tool(description = "Wait for the UI to become idle (animations settled)")]
    async fn wait_for_idle(&self, Parameters(params): Parameters<WaitForIdleParams>) -> String {
        if let Err(e) = self.ensure_connected().await {
            return format!("Error: {e}");
        }

        let timeout = Duration::from_millis(params.timeout_ms.unwrap_or(5000));
        let start = tokio::time::Instant::now();

        let client = self.ws_client.lock().await;
        let Some(client) = client.as_ref() else {
            return "Not connected".to_string();
        };

        let mut last_json = String::new();
        while start.elapsed() < timeout {
            match client.request_snapshot().await {
                Ok(snapshot) => {
                    let json = serde_json::to_string(&snapshot).unwrap_or_default();
                    if json == last_json && !last_json.is_empty() {
                        return "UI is idle".to_string();
                    }
                    last_json = json;
                }
                Err(e) => return format!("Snapshot error: {e}"),
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        format!("Timed out after {}ms", timeout.as_millis())
    }

    #[tool(
        description = "Execute a sequence of actions without round-tripping to the agent between steps. Actions run in order. Returns results for each action. Stops on first error unless continue_on_error is true."
    )]
    async fn batch(
        &self,
        Parameters(params): Parameters<BatchParams>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let total = params.actions.len();
        if total == 0 {
            return Ok(CallToolResult::error(vec![Content::text(
                "No actions provided",
            )]));
        }

        let continue_on_err = params.continue_on_error.unwrap_or(false);
        let mut contents: Vec<Content> = Vec::new();
        let mut had_error = false;

        for (i, action) in params.actions.iter().enumerate() {
            let step = format!("[{}/{}]", i + 1, total);
            let name = batch_action_name(action);

            match self.execute_batch_step(action).await {
                BatchStepResult::Text(msg) => {
                    contents.push(Content::text(format!("{step} {name} → {msg}")));
                }
                BatchStepResult::Image { base64, mime } => {
                    contents.push(Content::text(format!("{step} {name} → ok")));
                    contents.push(Content::image(base64, mime));
                }
                BatchStepResult::Error(msg) => {
                    contents.push(Content::text(format!("{step} {name} → ERROR: {msg}")));
                    had_error = true;
                    if !continue_on_err {
                        break;
                    }
                }
            }
        }

        if had_error {
            Ok(CallToolResult::error(contents))
        } else {
            Ok(CallToolResult::success(contents))
        }
    }
}

#[tool_handler]
impl ServerHandler for LuminaMcpServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "MCP server for Lumina UI apps. Tools: launch, connect, list_elements, \
                 click, hover, type_text, press_key, scroll, resize, screenshot, \
                 wait_for_idle, get_frame_stats, set_debug_overlay, \
                 get_tracing_snapshot, batch.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- BatchAction deserialization -------------------------------------------

    #[test]
    fn deserialize_click_with_label() {
        let json = r#"{"action": "click", "label": "Submit"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(action, BatchAction::Click { label: Some(l), .. } if l == "Submit"));
    }

    #[test]
    fn deserialize_click_with_element_id() {
        let json = r#"{"action": "click", "element_id": 42}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::Click {
                element_id: Some(42),
                ..
            }
        ));
    }

    #[test]
    fn deserialize_click_with_coordinates() {
        let json = r#"{"action": "click", "x": 100.0, "y": 200.0}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Click { x, y, .. } => {
                assert_eq!(x, Some(100.0));
                assert_eq!(y, Some(200.0));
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
            BatchAction::Hover {
                element_id: Some(7),
                ..
            }
        ));
    }

    #[test]
    fn deserialize_type_text() {
        let json = r#"{"action": "type_text", "text": "hello world"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(action, BatchAction::TypeText { ref text } if text == "hello world"));
    }

    #[test]
    fn deserialize_press_key() {
        let json = r#"{"action": "press_key", "key": "enter"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(action, BatchAction::PressKey { ref key } if key == "enter"));
    }

    #[test]
    fn deserialize_scroll() {
        let json = r#"{"action": "scroll", "dy": -3}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Scroll { dx, dy } => {
                assert_eq!(dx, None);
                assert_eq!(dy, Some(-3));
            }
            _ => panic!("expected Scroll"),
        }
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
            } => {
                assert_eq!(max_width, None);
                assert_eq!(quality, None);
                assert_eq!(format, None);
            }
            _ => panic!("expected Screenshot"),
        }
    }

    #[test]
    fn deserialize_screenshot_with_options() {
        let json = r#"{"action": "screenshot", "max_width": 1200, "quality": 90, "format": "png"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        match action {
            BatchAction::Screenshot {
                max_width,
                quality,
                format,
            } => {
                assert_eq!(max_width, Some(1200));
                assert_eq!(quality, Some(90));
                assert_eq!(format.as_deref(), Some("png"));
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
            BatchAction::WaitForIdle {
                timeout_ms: Some(3000)
            }
        ));
    }

    #[test]
    fn deserialize_wait_for_idle_default_timeout() {
        let json = r#"{"action": "wait_for_idle"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(
            action,
            BatchAction::WaitForIdle { timeout_ms: None }
        ));
    }

    #[test]
    fn deserialize_list_elements() {
        let json = r#"{"action": "list_elements"}"#;
        let action: BatchAction = serde_json::from_str(json).unwrap();
        assert!(matches!(action, BatchAction::ListElements {}));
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
        assert!(matches!(params.actions[0], BatchAction::Click { .. }));
        assert!(matches!(params.actions[1], BatchAction::TypeText { .. }));
        assert!(matches!(params.actions[2], BatchAction::PressKey { .. }));
        assert!(matches!(params.actions[3], BatchAction::TypeText { .. }));
        assert!(matches!(params.actions[4], BatchAction::Click { .. }));
        assert!(matches!(params.actions[5], BatchAction::WaitForIdle { .. }));
        assert!(matches!(params.actions[6], BatchAction::Screenshot { .. }));
    }

    // -- batch_action_name ----------------------------------------------------

    #[test]
    fn action_names_match_serde_tags() {
        let cases: Vec<(BatchAction, &str)> = vec![
            (
                BatchAction::Click {
                    element_id: None,
                    label: None,
                    x: None,
                    y: None,
                },
                "click",
            ),
            (
                BatchAction::Hover {
                    element_id: None,
                    label: None,
                    x: None,
                    y: None,
                },
                "hover",
            ),
            (
                BatchAction::TypeText {
                    text: String::new(),
                },
                "type_text",
            ),
            (BatchAction::PressKey { key: String::new() }, "press_key"),
            (BatchAction::Scroll { dx: None, dy: None }, "scroll"),
            (
                BatchAction::Screenshot {
                    max_width: None,
                    quality: None,
                    format: None,
                },
                "screenshot",
            ),
            (
                BatchAction::WaitForIdle { timeout_ms: None },
                "wait_for_idle",
            ),
            (BatchAction::ListElements {}, "list_elements"),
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
}
