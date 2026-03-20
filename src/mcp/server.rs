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
}

fn format_tree(node: &crate::protocol::WidgetSnapshot, indent: usize) -> String {
    let prefix = "  ".repeat(indent);
    let b = &node.bounds;
    let type_badge = abbreviate_type(&node.type_name);

    // Smart display label: prefer a11y label, then role hint, then dimensions
    let display_label = if let Some(lbl) = &node.label {
        lbl.clone()
    } else if node.role.is_some() && node.type_name != "View" {
        format_dims(b[2], b[3])
    } else {
        format_dims(b[2], b[3])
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

    // Per-phase breakdown from the last capture
    if let Some(last) = captures.last() {
        s.push_str("\nPhases (last frame):\n");
        for phase in &last.phases {
            s.push_str(&format!(
                "  {} — {} draw calls, {} instances, {}x{}\n",
                phase.name,
                phase.draw_calls,
                phase.instances,
                phase.render_target_size.0,
                phase.render_target_size.1,
            ));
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
}

#[tool_handler]
impl ServerHandler for LuminaMcpServer {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "MCP server for Lumina UI apps. Tools: launch, connect, list_elements, \
                 click, hover, type_text, press_key, scroll, screenshot, wait_for_idle, \
                 get_frame_stats, set_debug_overlay, get_tracing_snapshot.",
        )
    }
}
