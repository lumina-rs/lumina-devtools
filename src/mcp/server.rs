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
    /// Name of the Lumina example to run.
    pub example: String,
    /// Seconds to wait for devtools (default: 30).
    pub timeout_secs: Option<u64>,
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
pub struct WaitForIdleParams {
    /// Maximum wait time in milliseconds (default: 5000).
    pub timeout_ms: Option<u64>,
}

#[derive(Clone)]
pub struct LuminaMcpServer {
    ws_client: Arc<Mutex<Option<DevToolsClient>>>,
    input: Arc<InputDriver>,
    launcher: Arc<Mutex<AppLauncher>>,
    ws_url: Arc<Mutex<String>>,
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

    async fn resolve_coords(
        &self,
        element_id: Option<u64>,
        label: Option<&str>,
        x: Option<f32>,
        y: Option<f32>,
    ) -> Result<(i32, i32), String> {
        if let Some(id) = element_id {
            self.ensure_connected().await?;
            let client = self.ws_client.lock().await;
            let client = client.as_ref().ok_or("not connected")?;
            let snapshot = client.get_snapshot().await.map_err(|e| e.to_string())?;
            let el = ws_client::find_element(&snapshot, id)
                .ok_or_else(|| format!("Element {id} not found"))?;
            let (cx, cy) = ws_client::element_center(&el.bounds);
            return Ok((cx as i32, cy as i32));
        }

        if let Some(lbl) = label {
            self.ensure_connected().await?;
            let client = self.ws_client.lock().await;
            let client = client.as_ref().ok_or("not connected")?;
            let snapshot = client.get_snapshot().await.map_err(|e| e.to_string())?;
            let el = ws_client::find_element_by_label(&snapshot, lbl)
                .ok_or_else(|| format!("No element matching \"{lbl}\""))?;
            let (cx, cy) = ws_client::element_center(&el.bounds);
            return Ok((cx as i32, cy as i32));
        }

        match (x, y) {
            (Some(x), Some(y)) => Ok((x as i32, y as i32)),
            _ => Err("Provide element_id, label, or x/y coordinates".into()),
        }
    }
}

fn format_tree(node: &crate::protocol::WidgetSnapshot, indent: usize) -> String {
    let prefix = "  ".repeat(indent);
    let b = &node.bounds;
    let mut s = format!(
        "{prefix}[{}] {} \"{}\" @ ({:.0}, {:.0}, {:.0}x{:.0})\n",
        node.id, node.type_name, node.display_label, b[0], b[1], b[2], b[3],
    );
    for child in &node.children {
        s.push_str(&format_tree(child, indent + 1));
    }
    s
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

    #[tool(description = "Launch a Lumina example app and connect to its devtools server")]
    async fn launch(&self, Parameters(params): Parameters<LaunchParams>) -> String {
        let timeout = Duration::from_secs(params.timeout_secs.unwrap_or(30));
        let url = self.ws_url.lock().await.clone();

        let mut launcher = self.launcher.lock().await;
        if launcher.is_running() {
            let _ = launcher.kill().await;
            *self.ws_client.lock().await = None;
        }

        if let Err(e) = launcher.launch(&params.example).await {
            return format!("Failed to launch {}: {e}", params.example);
        }

        if let Err(e) = launcher.wait_for_devtools(&url, timeout).await {
            let _ = launcher.kill().await;
            return format!("App launched but devtools not available: {e}");
        }

        drop(launcher);
        match DevToolsClient::connect(&url).await {
            Ok(client) => {
                *self.ws_client.lock().await = Some(client);
                format!("Launched {} and connected at {url}", params.example)
            }
            Err(e) => format!("App running but connection failed: {e}"),
        }
    }

    #[tool(
        description = "Get the widget tree showing all elements with IDs, types, labels, and bounds"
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

    #[tool(description = "Capture a screenshot and return it as an image")]
    async fn screenshot(&self) -> Result<CallToolResult, rmcp::ErrorData> {
        match screenshot::capture_screenshot().await {
            Ok(png_bytes) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
                Ok(CallToolResult::success(vec![Content::image(
                    b64,
                    "image/png",
                )]))
            }
            Err(e) => Ok(CallToolResult::error(vec![Content::text(format!(
                "Screenshot failed: {e}"
            ))])),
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
                 click, hover, type_text, press_key, scroll, screenshot, wait_for_idle.",
        )
    }
}
