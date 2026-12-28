//! Launch Lumina apps as child processes (examples, binaries, or default targets).

use std::path::PathBuf;
use std::time::Duration;

use tokio::time::sleep;

/// Errors from launching apps.
#[derive(Debug)]
#[non_exhaustive]
pub enum LaunchError {
    /// The lumina project directory was not found.
    ProjectNotFound(PathBuf),
    /// Failed to start the example process.
    SpawnFailed(String),
    /// Timed out waiting for the devtools server.
    DevToolsTimeout,
    /// An app is already running.
    AlreadyRunning,
    /// The process exited before devtools became available.
    ProcessExited(String),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProjectNotFound(p) => write!(f, "lumina project not found at: {}", p.display()),
            Self::SpawnFailed(msg) => write!(f, "failed to spawn example: {msg}"),
            Self::DevToolsTimeout => write!(f, "timed out waiting for devtools WebSocket"),
            Self::AlreadyRunning => write!(f, "an app is already running; stop it first"),
            Self::ProcessExited(msg) => write!(f, "process exited: {msg}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Manages a running Lumina app process.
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
    /// The project directory is resolved from `LUMINA_PROJECT_DIR`,
    /// or defaults to `../lumina-ui` relative to the current directory.
    ///
    /// Note: target crates must host `DevToolsServer` under their `devtools`
    /// feature (for example `lumina-ui` apps/examples or `lumina-builder`).
    /// Raw `lumina` examples on `AppLoop` do not run a devtools server.
    pub fn new() -> Self {
        let project_dir = std::env::var("LUMINA_PROJECT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("../lumina-ui"));

        Self {
            child: None,
            project_dir,
        }
    }

    /// Launches a Lumina app.
    ///
    /// Specify `example` to run `cargo run --example <name>`, `bin` to run
    /// `cargo run --bin <name>`, or neither to run the crate's default binary.
    /// Optionally pass cargo `features` to enable, a `project_dir` override,
    /// and a `port` override (propagated via `LUMINA_DEVTOOLS_PORT`).
    pub async fn launch(
        &mut self,
        example: Option<&str>,
        bin: Option<&str>,
        features: Option<&str>,
        project_dir: Option<&str>,
        port: Option<u16>,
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

        let mut args = vec!["run", "--release"];
        if let Some(ex) = example {
            args.extend(["--example", ex]);
        } else if let Some(b) = bin {
            args.extend(["--bin", b]);
        }
        args.extend(["--features", &merged_features]);

        let mut cmd = tokio::process::Command::new("cargo");
        cmd.args(&args)
            .current_dir(&dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        if let Some(p) = port {
            cmd.env("LUMINA_DEVTOOLS_PORT", p.to_string());
        }

        // Create a new process group so we can kill cargo AND the example
        // binary it spawns (cargo run forks the example as a child process).
        #[cfg(unix)]
        cmd.process_group(0);

        let child = cmd
            .spawn()
            .map_err(|e| LaunchError::SpawnFailed(e.to_string()))?;

        self.child = Some(child);
        Ok(())
    }

    /// Waits for the devtools WebSocket to become available.
    ///
    /// Checks whether the child process is still alive each iteration,
    /// returning immediately with stderr output if it exits early.
    pub async fn wait_for_devtools(
        &mut self,
        url: &str,
        timeout: Duration,
    ) -> Result<(), LaunchError> {
        let start = tokio::time::Instant::now();

        while start.elapsed() < timeout {
            // If the child process exited, stop polling immediately.
            if let Some(child) = &mut self.child {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let msg = self.collect_stderr(status).await;
                        self.child = None;
                        return Err(LaunchError::ProcessExited(msg));
                    }
                    Ok(None) => {} // still running
                    Err(e) => return Err(LaunchError::SpawnFailed(e.to_string())),
                }
            }

            // Per-attempt timeout prevents a stale TCP listener from
            // blocking the entire polling loop.
            let attempt = tokio::time::timeout(
                Duration::from_secs(5),
                tokio_tungstenite::connect_async(url),
            );
            match attempt.await {
                Ok(Ok(_)) => return Ok(()),
                _ => sleep(Duration::from_millis(500)).await,
            }
        }

        Err(LaunchError::DevToolsTimeout)
    }

    /// Reads stderr from a finished child process for diagnostics.
    async fn collect_stderr(&mut self, status: std::process::ExitStatus) -> String {
        let Some(child) = &mut self.child else {
            return format!("exit {status}");
        };
        let Some(stderr) = child.stderr.take() else {
            return format!("exit {status}");
        };

        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut reader = stderr;
        let _ = reader.read_to_end(&mut buf).await;

        if buf.is_empty() {
            return format!("exit {status}");
        }

        let text = String::from_utf8_lossy(&buf);
        // Return the last few lines — the most relevant error info.
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(10);
        lines.get(start..).unwrap_or(&[]).join("\n")
    }

    /// Kills the running app and its entire process group.
    pub async fn kill(&mut self) -> Result<(), LaunchError> {
        if let Some(mut child) = self.child.take() {
            kill_process_group(&child);
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        Ok(())
    }

    /// Returns true if an app is currently running.
    pub fn is_running(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for AppLauncher {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            kill_process_group(&child);
            let _ = child.start_kill();
        }
    }
}

/// Sends SIGKILL to the entire process group on Unix.
///
/// `cargo run` forks the example binary as a child process. Killing only
/// cargo leaves the example running as an orphan (still holding port 9229).
/// By placing the child in its own process group (via `process_group(0)`)
/// and killing that group, both cargo and the example binary are stopped.
#[cfg(unix)]
fn kill_process_group(child: &tokio::process::Child) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    // `launch` made the child a group leader (`process_group(0)`), so its PID
    // is also the group's ID.
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group(_child: &tokio::process::Child) {
    // On non-Unix platforms, fall through to the regular kill path.
}
