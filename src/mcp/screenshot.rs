//! Platform-specific screenshot capture.
//!
//! Captures a screenshot to a temporary file and returns image bytes.
//! Uses native tools: `screencapture` on macOS, `grim`/`import` on Linux.
//!
//! The [`process_image`] function handles optional downscaling and JPEG
//! conversion to keep image payloads small for LLM context windows.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Generate a unique temp path without creating the file.
/// Lets `screencapture` create the file itself — avoids the NamedTempFile
/// drop-deletes-file footgun entirely.
fn unique_temp_path(suffix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("lumina_mcp_{pid}_{n}{suffix}"))
}

/// Captures a full-screen screenshot, returning the PNG bytes.
pub async fn capture_screenshot() -> Result<Vec<u8>, ScreenshotError> {
    let path = unique_temp_path(".png");

    capture_to_file(&path).await?;

    let bytes = std::fs::read(&path).map_err(ScreenshotError::IoError)?;
    let _ = std::fs::remove_file(&path);
    Ok(bytes)
}

/// Captures a screenshot of a specific window region.
pub async fn capture_region(x: i32, y: i32, w: i32, h: i32) -> Result<Vec<u8>, ScreenshotError> {
    let path = unique_temp_path(".png");

    capture_region_to_file(&path, x, y, w, h).await?;

    let bytes = std::fs::read(&path).map_err(ScreenshotError::IoError)?;
    let _ = std::fs::remove_file(&path);
    Ok(bytes)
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

/// Processed screenshot output with format metadata.
pub struct ProcessedImage {
    /// Encoded image bytes (PNG or JPEG).
    pub bytes: Vec<u8>,
    /// MIME type: `"image/png"` or `"image/jpeg"`.
    pub mime_type: &'static str,
}

/// Optionally downscale and convert a raw PNG screenshot.
///
/// - `max_width`: if set, the image is downscaled (preserving aspect ratio)
///   so its width does not exceed this value. No upscaling is performed.
/// - `quality`: JPEG quality 1–100. If set, the image is encoded as JPEG
///   instead of PNG. If `None`, the original PNG bytes are returned (possibly
///   after downscaling).
pub fn process_image(
    png_bytes: Vec<u8>,
    max_width: Option<u32>,
    quality: Option<u8>,
) -> Result<ProcessedImage, ScreenshotError> {
    let needs_resize = max_width.is_some_and(|_| true);
    let needs_jpeg = quality.is_some();

    if !needs_resize && !needs_jpeg {
        return Ok(ProcessedImage {
            bytes: png_bytes,
            mime_type: "image/png",
        });
    }

    let img = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
        .map_err(|e| ScreenshotError::CommandFailed(format!("failed to decode PNG: {e}")))?;

    let img = if let Some(max_w) = max_width {
        if img.width() > max_w {
            img.resize(max_w, u32::MAX, image::imageops::FilterType::Lanczos3)
        } else {
            img
        }
    } else {
        img
    };

    if let Some(q) = quality {
        let mut buf = Cursor::new(Vec::new());
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q);
        img.write_with_encoder(encoder)
            .map_err(|e| ScreenshotError::CommandFailed(format!("JPEG encode failed: {e}")))?;
        Ok(ProcessedImage {
            bytes: buf.into_inner(),
            mime_type: "image/jpeg",
        })
    } else {
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png)
            .map_err(|e| ScreenshotError::CommandFailed(format!("PNG encode failed: {e}")))?;
        Ok(ProcessedImage {
            bytes: buf.into_inner(),
            mime_type: "image/png",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_temp_path_does_not_create_file() {
        let path = unique_temp_path(".png");
        assert!(
            !path.exists(),
            "path should not exist yet — screencapture creates it"
        );
    }

    #[test]
    fn unique_temp_paths_are_unique() {
        let a = unique_temp_path(".png");
        let b = unique_temp_path(".png");
        assert_ne!(a, b);
    }

    // Integration tests below require macOS screen recording permission.
    // Run manually: cargo test --features mcp screenshot -- --ignored

    const PNG_HEADER: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    #[tokio::test]
    #[ignore = "requires macOS screen recording permission"]
    async fn capture_screenshot_returns_valid_png() {
        let bytes = capture_screenshot()
            .await
            .expect("capture_screenshot failed");
        assert!(
            bytes.len() > PNG_HEADER.len(),
            "screenshot too small ({} bytes)",
            bytes.len()
        );
        assert_eq!(
            &bytes[..8],
            &PNG_HEADER,
            "screenshot does not have PNG header"
        );
    }

    #[tokio::test]
    #[ignore = "requires macOS screen recording permission"]
    async fn capture_region_returns_valid_png() {
        let bytes = capture_region(0, 0, 100, 100)
            .await
            .expect("capture_region failed");
        assert!(
            bytes.len() > PNG_HEADER.len(),
            "screenshot too small ({} bytes)",
            bytes.len()
        );
        assert_eq!(
            &bytes[..8],
            &PNG_HEADER,
            "screenshot does not have PNG header"
        );
    }

    #[tokio::test]
    #[ignore = "requires macOS screen recording permission"]
    async fn capture_screenshot_cleans_up_temp_file() {
        let tmp_dir = std::env::temp_dir();
        let count_pngs = || {
            std::fs::read_dir(&tmp_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "png"))
                .count()
        };

        let before = count_pngs();
        let _ = capture_screenshot()
            .await
            .expect("capture_screenshot failed");
        let after = count_pngs();

        assert!(
            after <= before,
            "temp file not cleaned up: before={before}, after={after}"
        );
    }
}
