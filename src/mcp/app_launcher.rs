//! Launch Lumina examples as child processes.

use std::path::PathBuf;
use std::time::Duration;

use tokio::time::sleep;

/// Errors from launching apps.
#[derive(Debug)]
pub enum LaunchError {
    /// The lumina project directory was not found.
    ProjectNotFound(PathBuf),
    /// Failed to start the example process.
    SpawnFailed(String),
    /// Timed out waiting for the devtools server.
    DevToolsTimeout,
    /// An app is already running.
    AlreadyRunning,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProjectNotFound(p) => write!(f, "lumina project not found at: {}", p.display()),
            Self::SpawnFailed(msg) => write!(f, "failed to spawn example: {msg}"),
            Self::DevToolsTimeout => write!(f, "timed out waiting for devtools WebSocket"),
            Self::AlreadyRunning => write!(f, "an app is already running; stop it first"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Manages a running Lumina example process.
pub struct AppLauncher {
    child: Option<tokio::process::Child>,
    project_dir: PathBuf,
}

impl Default for AppLauncher {
    fn default() -> Self {
        Self::new()
    }
}

impl AppLauncher {
    /// Creates a new launcher.
    ///
    /// The lumina project directory is resolved from `LUMINA_PROJECT_DIR`
    /// env var, or defaults to `../lumina` relative to the current directory.
    pub fn new() -> Self {
        let project_dir = std::env::var("LUMINA_PROJECT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("../lumina"));

        Self {
            child: None,
            project_dir,
        }
    }

    /// Launches a Lumina example by name.
    ///
    /// Optionally pass cargo `features` to enable (e.g. `"devtools-server"`)
    /// and a `project_dir` override for targeting a different project or
    /// git worktree.
    pub async fn launch(
        &mut self,
        example: &str,
        features: Option<&str>,
        project_dir: Option<&str>,
    ) -> Result<(), LaunchError> {
        if self.child.is_some() {
            return Err(LaunchError::AlreadyRunning);
        }

        let dir = project_dir
            .map(PathBuf::from)
            .unwrap_or_else(|| self.project_dir.clone());

        if !dir.exists() {
            return Err(LaunchError::ProjectNotFound(dir));
        }

        // Always include "devtools" so the launched app starts its WebSocket
        // server. Callers shouldn't need to know about this implementation detail.
        let merged_features = match features {
            Some(f) if f.contains("devtools") => f.to_string(),
            Some(f) => format!("devtools,{f}"),
            None => "devtools".to_string(),
        };

        let mut args = vec!["run", "--release", "--example", example];
        args.push("--features");
        args.push(&merged_features);

        let child = tokio::process::Command::new("cargo")
            .args(&args)
            .current_dir(&dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| LaunchError::SpawnFailed(e.to_string()))?;

        self.child = Some(child);
        Ok(())
    }

    /// Waits for the devtools WebSocket to become available.
    pub async fn wait_for_devtools(&self, url: &str, timeout: Duration) -> Result<(), LaunchError> {
        let start = tokio::time::Instant::now();

        while start.elapsed() < timeout {
            match tokio_tungstenite::connect_async(url).await {
                Ok(_) => return Ok(()),
                Err(_) => sleep(Duration::from_millis(500)).await,
            }
        }

        Err(LaunchError::DevToolsTimeout)
    }

    /// Kills the running example.
    pub async fn kill(&mut self) -> Result<(), LaunchError> {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        Ok(())
    }

    /// Returns true if an example is currently running.
    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for AppLauncher {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}
