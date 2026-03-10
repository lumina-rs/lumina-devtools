//! Platform-specific screenshot capture.
//!
//! Captures a screenshot to a temporary file and returns the PNG bytes.
//! Uses native tools: `screencapture` on macOS, `grim`/`import` on Linux.

use std::path::Path;

/// Errors from screenshot capture.
#[derive(Debug)]
pub enum ScreenshotError {
    /// The platform has no supported screenshot tool.
    UnsupportedPlatform,
    /// The screenshot command failed.
    CommandFailed(String),
    /// Failed to read the captured file.
    IoError(std::io::Error),
}

impl std::fmt::Display for ScreenshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                write!(f, "no supported screenshot tool for this platform")
            }
            Self::CommandFailed(msg) => write!(f, "screenshot command failed: {msg}"),
            Self::IoError(e) => write!(f, "failed to read screenshot: {e}"),
        }
    }
}

impl std::error::Error for ScreenshotError {}

/// Captures a full-screen screenshot, returning the PNG bytes.
pub async fn capture_screenshot() -> Result<Vec<u8>, ScreenshotError> {
    let tmp = tempfile::Builder::new()
        .suffix(".png")
        .tempfile()
        .map_err(ScreenshotError::IoError)?;
    let path = tmp.path().to_path_buf();

    capture_to_file(&path).await?;

    std::fs::read(&path).map_err(ScreenshotError::IoError)
}

/// Captures a screenshot of a specific window region.
pub async fn capture_region(x: i32, y: i32, w: i32, h: i32) -> Result<Vec<u8>, ScreenshotError> {
    let tmp = tempfile::Builder::new()
        .suffix(".png")
        .tempfile()
        .map_err(ScreenshotError::IoError)?;
    let path = tmp.path().to_path_buf();

    capture_region_to_file(&path, x, y, w, h).await?;

    std::fs::read(&path).map_err(ScreenshotError::IoError)
}

async fn capture_to_file(path: &Path) -> Result<(), ScreenshotError> {
    #[cfg(target_os = "macos")]
    {
        let output = tokio::process::Command::new("screencapture")
            .args(["-C", "-x", "-t", "png"])
            .arg(path)
            .output()
            .await
            .map_err(|e| ScreenshotError::CommandFailed(e.to_string()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ScreenshotError::CommandFailed(stderr.into_owned()));
        }
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        // Try grim (Wayland) first, fall back to import (X11/ImageMagick)
        let grim = tokio::process::Command::new("grim")
            .arg(path)
            .output()
            .await;

        match grim {
            Ok(output) if output.status.success() => return Ok(()),
            _ => {}
        }

        let import = tokio::process::Command::new("import")
            .args(["-window", "root"])
            .arg(path)
            .output()
            .await
            .map_err(|e| {
                ScreenshotError::CommandFailed(format!("neither grim nor import available: {e}"))
            })?;

        if !import.status.success() {
            let stderr = String::from_utf8_lossy(&import.stderr);
            return Err(ScreenshotError::CommandFailed(stderr.into_owned()));
        }
        return Ok(());
    }

    #[allow(unreachable_code)]
    Err(ScreenshotError::UnsupportedPlatform)
}

async fn capture_region_to_file(
    path: &Path,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<(), ScreenshotError> {
    #[cfg(target_os = "macos")]
    {
        let region = format!("{x},{y},{w},{h}");
        let output = tokio::process::Command::new("screencapture")
            .args(["-C", "-x", "-R", &region, "-t", "png"])
            .arg(path)
            .output()
            .await
            .map_err(|e| ScreenshotError::CommandFailed(e.to_string()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ScreenshotError::CommandFailed(stderr.into_owned()));
        }
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let geometry = format!("{x},{y} {w}x{h}");
        let grim = tokio::process::Command::new("grim")
            .args(["-g", &geometry])
            .arg(path)
            .output()
            .await;

        match grim {
            Ok(output) if output.status.success() => return Ok(()),
            _ => {}
        }

        let crop = format!("{w}x{h}+{x}+{y}");
        let import = tokio::process::Command::new("import")
            .args(["-window", "root", "-crop", &crop])
            .arg(path)
            .output()
            .await
            .map_err(|e| {
                ScreenshotError::CommandFailed(format!("neither grim nor import available: {e}"))
            })?;

        if !import.status.success() {
            let stderr = String::from_utf8_lossy(&import.stderr);
            return Err(ScreenshotError::CommandFailed(stderr.into_owned()));
        }
        return Ok(());
    }

    #[allow(unreachable_code)]
    Err(ScreenshotError::UnsupportedPlatform)
}
