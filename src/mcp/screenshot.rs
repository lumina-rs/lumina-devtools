//! Screen capture through the operating system.
//!
//! The MCP server's window screenshots come from the app itself (it reads
//! its own frame back over the protocol), so this module only covers what
//! an app cannot see: the full display, and the fallback of cropping an OS
//! capture to the window when the app cannot read its frame back.
//!
//! On Linux the XDG desktop portal is asked first — the one capture path
//! every Wayland compositor and X11 session supports — and desktop-specific
//! tools (`spectacle`, `gnome-screenshot`, `grim`, ImageMagick's `import`)
//! are tried in turn when the portal is unavailable or refused. macOS uses
//! `screencapture`.
//!
//! [`process_image`] downscales and JPEG-encodes captures so image payloads
//! stay small for LLM context windows.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Errors from screenshot capture.
#[derive(Debug)]
#[non_exhaustive]
pub enum ScreenshotError {
    /// The platform has no supported screenshot tool.
    UnsupportedPlatform,
    /// Every capture method failed; the message lists each attempt.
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
            Self::CommandFailed(msg) => write!(f, "screenshot capture failed: {msg}"),
            Self::IoError(e) => write!(f, "failed to read screenshot: {e}"),
        }
    }
}

impl std::error::Error for ScreenshotError {}

/// Where the app's content area sits on screen, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowRegion {
    /// Screen X of the content area's top-left corner.
    pub x: i32,
    /// Screen Y of the content area's top-left corner.
    pub y: i32,
    /// Content width in physical pixels.
    pub width: u32,
    /// Content height in physical pixels.
    pub height: u32,
    /// Physical pixels per logical pixel on the window's display.
    pub scale_factor: f64,
}

/// Generate a unique temp path without creating the file.
/// Lets the capture tool create the file itself — avoids the NamedTempFile
/// drop-deletes-file footgun entirely.
fn unique_temp_path(suffix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("lumina_mcp_{pid}_{n}{suffix}"))
}

/// Captures the whole display as PNG bytes.
pub async fn capture_screen() -> Result<Vec<u8>, ScreenshotError> {
    let path = unique_temp_path(".png");
    capture_screen_to(&path).await?;
    read_and_remove(&path)
}

/// Captures the display and returns just the app window's content area.
pub async fn capture_window_region(region: WindowRegion) -> Result<Vec<u8>, ScreenshotError> {
    #[cfg(target_os = "macos")]
    {
        // `screencapture -R` takes points, not pixels.
        let scale = region.scale_factor;
        let rect = format!(
            "{},{},{},{}",
            round_to_i32(f64::from(region.x) / scale),
            round_to_i32(f64::from(region.y) / scale),
            round_to_i32(f64::from(region.width) / scale),
            round_to_i32(f64::from(region.height) / scale),
        );
        let path = unique_temp_path(".png");
        run_capture_tool(
            "screencapture",
            &["-C", "-x", "-R", &rect, "-t", "png"],
            &path,
        )
        .await
        .map_err(ScreenshotError::CommandFailed)?;
        read_and_remove(&path)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let full = capture_screen().await?;
        crop_png(&full, region.x, region.y, region.width, region.height)
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::cast_possible_truncation)]
fn round_to_i32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn read_and_remove(path: &Path) -> Result<Vec<u8>, ScreenshotError> {
    let bytes = std::fs::read(path).map_err(ScreenshotError::IoError)?;
    let _ = std::fs::remove_file(path);
    Ok(bytes)
}

async fn capture_screen_to(path: &Path) -> Result<(), ScreenshotError> {
    #[cfg(target_os = "macos")]
    {
        return run_capture_tool("screencapture", &["-C", "-x", "-t", "png"], path)
            .await
            .map_err(ScreenshotError::CommandFailed);
    }

    #[cfg(target_os = "linux")]
    {
        return linux::capture_screen_to(path).await;
    }

    #[allow(unreachable_code)]
    {
        let _ = path;
        Err(ScreenshotError::UnsupportedPlatform)
    }
}

/// Runs a capture tool that writes a PNG to its final argument.
///
/// Reports "not installed" distinctly from a tool that ran and failed, and
/// treats a run that leaves no file behind as a failure even on exit 0.
#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn run_capture_tool(program: &str, args: &[&str], path: &Path) -> Result<(), String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .arg(path)
        .output()
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "not installed".to_string()
            } else {
                e.to_string()
            }
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(if stderr.is_empty() {
            format!("exited with {}", output.status)
        } else {
            stderr.to_string()
        });
    }
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > 0 => Ok(()),
        _ => Err("exited successfully but wrote no image".to_string()),
    }
}

/// Crops a PNG to a rectangle in its own pixel space, clamping to the image.
#[cfg(any(not(target_os = "macos"), test))]
pub fn crop_png(
    png: &[u8],
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, ScreenshotError> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| ScreenshotError::CommandFailed(format!("failed to decode PNG: {e}")))?;

    let img_w = i64::from(img.width());
    let img_h = i64::from(img.height());
    let x0 = u32::try_from(i64::from(x).clamp(0, img_w)).unwrap_or(0);
    let y0 = u32::try_from(i64::from(y).clamp(0, img_h)).unwrap_or(0);
    let x1 =
        u32::try_from((i64::from(x) + i64::from(width)).clamp(0, img_w)).unwrap_or(img.width());
    let y1 =
        u32::try_from((i64::from(y) + i64::from(height)).clamp(0, img_h)).unwrap_or(img.height());
    if x1 <= x0 || y1 <= y0 {
        return Err(ScreenshotError::CommandFailed(format!(
            "window region {width}x{height} at ({x}, {y}) lies outside the {}x{} capture",
            img.width(),
            img.height()
        )));
    }

    let cropped = img.crop_imm(x0, y0, x1 - x0, y1 - y0);
    let mut buf = Cursor::new(Vec::new());
    cropped
        .write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| ScreenshotError::CommandFailed(format!("PNG encode failed: {e}")))?;
    Ok(buf.into_inner())
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::Path;
    use std::time::Duration;

    use super::{ScreenshotError, run_capture_tool};

    /// How long to wait for the portal. A compositor may show a permission
    /// prompt on first use; if nobody answers it, the fallbacks get a turn.
    const PORTAL_TIMEOUT: Duration = Duration::from_secs(15);

    /// Desktop capture tools in preference order, each taking the output
    /// path as its final argument. `spectacle` (KDE) and `gnome-screenshot`
    /// work on their own desktops under Wayland and X11; `grim` is
    /// wlroots-only; `import` (ImageMagick) sees only X11 windows.
    const FALLBACK_TOOLS: [(&str, &[&str]); 4] = [
        ("spectacle", &["-b", "-n", "-o"]),
        ("gnome-screenshot", &["-f"]),
        ("grim", &[]),
        ("import", &["-window", "root"]),
    ];

    pub async fn capture_screen_to(path: &Path) -> Result<(), ScreenshotError> {
        let mut failures = Vec::new();

        match tokio::time::timeout(PORTAL_TIMEOUT, portal_capture(path)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => failures.push(format!("portal: {e}")),
            Err(_) => failures.push(format!(
                "portal: no answer within {}s (a permission prompt may be waiting)",
                PORTAL_TIMEOUT.as_secs()
            )),
        }

        for (program, args) in FALLBACK_TOOLS {
            match run_capture_tool(program, args, path).await {
                Ok(()) => return Ok(()),
                Err(e) => failures.push(format!("{program}: {e}")),
            }
        }

        Err(ScreenshotError::CommandFailed(format!(
            "every capture method failed — {}",
            failures.join("; ")
        )))
    }

    /// Asks `org.freedesktop.portal.Screenshot` for a non-interactive shot
    /// and moves the file it wrote to `path`.
    async fn portal_capture(path: &Path) -> Result<(), String> {
        use ashpd::desktop::screenshot::Screenshot;

        let request = Screenshot::request()
            .interactive(false)
            .modal(false)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let shot = request.response().map_err(|e| e.to_string())?;
        let src = shot
            .uri()
            .to_file_path()
            .map_err(|_| format!("portal returned a non-file URI: {}", shot.uri()))?;
        move_file(&src, path)
            .map_err(|e| format!("could not move {} into place: {e}", src.display()))
    }

    /// Rename where possible; the portal's file may live on another
    /// filesystem than the temp dir, in which case copy and delete.
    fn move_file(src: &Path, dst: &Path) -> std::io::Result<()> {
        if std::fs::rename(src, dst).is_ok() {
            return Ok(());
        }
        std::fs::copy(src, dst)?;
        let _ = std::fs::remove_file(src);
        Ok(())
    }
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
    if max_width.is_none() && quality.is_none() {
        return Ok(ProcessedImage {
            bytes: png_bytes,
            mime_type: "image/png",
        });
    }

    let img = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
        .map_err(|e| ScreenshotError::CommandFailed(format!("failed to decode PNG: {e}")))?;

    let img = match max_width {
        Some(max_w) if img.width() > max_w => {
            img.resize(max_w, u32::MAX, image::imageops::FilterType::Lanczos3)
        }
        _ => img,
    };

    let mut buf = Cursor::new(Vec::new());
    if let Some(q) = quality {
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q);
        img.write_with_encoder(encoder)
            .map_err(|e| ScreenshotError::CommandFailed(format!("JPEG encode failed: {e}")))?;
        Ok(ProcessedImage {
            bytes: buf.into_inner(),
            mime_type: "image/jpeg",
        })
    } else {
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

    const PNG_HEADER: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    /// A 4x3 PNG whose pixel (x, y) is (x*50, y*80, 0).
    fn gradient_png() -> Vec<u8> {
        let img = image::RgbImage::from_fn(4, 3, |x, y| {
            let r = u8::try_from(x).unwrap_or(0) * 50;
            let g = u8::try_from(y).unwrap_or(0) * 80;
            image::Rgb([r, g, 0])
        });
        let mut buf = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    #[test]
    fn unique_temp_path_does_not_create_file() {
        let path = unique_temp_path(".png");
        assert!(
            !path.exists(),
            "path should not exist yet — the tool creates it"
        );
    }

    #[test]
    fn unique_temp_paths_are_unique() {
        let a = unique_temp_path(".png");
        let b = unique_temp_path(".png");
        assert_ne!(a, b);
    }

    #[test]
    fn crop_png_extracts_the_region() {
        let cropped = crop_png(&gradient_png(), 1, 1, 2, 2).unwrap();
        let img = image::load_from_memory(&cropped).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (2, 2));
        assert_eq!(img.get_pixel(0, 0).0, [50, 80, 0]);
        assert_eq!(img.get_pixel(1, 1).0, [100, 160, 0]);
    }

    #[test]
    fn crop_png_clamps_to_the_image() {
        let cropped = crop_png(&gradient_png(), -5, 2, 100, 100).unwrap();
        let img = image::load_from_memory(&cropped).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (4, 1));
        assert_eq!(img.get_pixel(3, 0).0, [150, 160, 0]);
    }

    #[test]
    fn crop_png_rejects_a_region_outside_the_image() {
        let err = crop_png(&gradient_png(), 10, 10, 2, 2).unwrap_err();
        assert!(matches!(err, ScreenshotError::CommandFailed(_)));
    }

    #[test]
    fn process_image_passes_png_through_untouched_by_default() {
        let png = gradient_png();
        let out = process_image(png.clone(), None, None).unwrap();
        assert_eq!(out.mime_type, "image/png");
        assert_eq!(out.bytes, png);
    }

    #[test]
    fn process_image_downscales_and_encodes_jpeg() {
        let out = process_image(gradient_png(), Some(2), Some(80)).unwrap();
        assert_eq!(out.mime_type, "image/jpeg");
        let img = image::load_from_memory(&out.bytes).unwrap();
        assert_eq!(img.width(), 2);
    }

    #[test]
    fn process_image_never_upscales() {
        let out = process_image(gradient_png(), Some(800), None).unwrap();
        assert_eq!(out.mime_type, "image/png");
        assert_eq!(image::load_from_memory(&out.bytes).unwrap().width(), 4);
    }

    // Requires a desktop session (and on macOS, screen recording permission).
    // Run manually: cargo test --features mcp screenshot -- --ignored
    #[tokio::test]
    #[ignore = "requires a desktop session with screenshot permission"]
    async fn capture_screen_returns_valid_png() {
        let bytes = capture_screen().await.expect("capture_screen failed");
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
    #[ignore = "requires a desktop session with screenshot permission"]
    async fn capture_screen_cleans_up_temp_file() {
        let tmp_dir = std::env::temp_dir();
        let count_pngs = || {
            std::fs::read_dir(&tmp_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "png"))
                .count()
        };
        let before = count_pngs();
        let _ = capture_screen().await.expect("capture_screen failed");
        assert!(count_pngs() <= before, "temp file not cleaned up");
    }
}
