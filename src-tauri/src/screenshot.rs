use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use image::GenericImageView;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Cursor;

const MAX_CAPTURE_DIMENSION: u32 = 3840;
const FALLBACK_CAPTURE_DIMENSION: u32 = 1920;
const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
#[cfg(target_os = "linux")]
const XPROP_COMMAND_TIMEOUT_MS: u64 = 400;
#[cfg(target_os = "linux")]
const XPROP_TOTAL_BUDGET_MS: u64 = 1500;
#[cfg(target_os = "linux")]
const XPROP_MAX_STDOUT_BYTES: usize = 64 * 1024;
#[cfg(target_os = "linux")]
const XPROP_MAX_CANDIDATES: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app_name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureResult {
    pub data: String,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
}

fn prepare_capture_image(image: image::DynamicImage, max_dimension: u32) -> image::DynamicImage {
    let (width, height) = image.dimensions();
    if width > max_dimension || height > max_dimension {
        image.resize(
            max_dimension,
            max_dimension,
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    }
}

fn encode_png_bytes(image: &image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut png_bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(png_bytes)
}

fn encode_png(image: image::DynamicImage) -> Result<CaptureResult, String> {
    let mut prepared = prepare_capture_image(image, MAX_CAPTURE_DIMENSION);
    let mut png_bytes = encode_png_bytes(&prepared)?;

    if png_bytes.len() > MAX_PNG_BYTES {
        let (width, height) = prepared.dimensions();
        if width > FALLBACK_CAPTURE_DIMENSION || height > FALLBACK_CAPTURE_DIMENSION {
            prepared = prepare_capture_image(prepared, FALLBACK_CAPTURE_DIMENSION);
            png_bytes = encode_png_bytes(&prepared)?;
        }
    }

    if png_bytes.len() > MAX_PNG_BYTES {
        return Err(format!(
            "Captured screenshot exceeds maximum size limit ({} bytes > {} bytes)",
            png_bytes.len(),
            MAX_PNG_BYTES
        ));
    }

    let (width, height) = prepared.dimensions();
    Ok(CaptureResult {
        data: BASE64.encode(png_bytes),
        width,
        height,
        mime_type: "image/png".to_string(),
    })
}

fn crop_image_region(
    dyn_image: image::DynamicImage,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<image::DynamicImage, String> {
    if width == 0 || height == 0 {
        return Err("Capture region width and height must be greater than zero".to_string());
    }

    let (img_width, img_height) = dyn_image.dimensions();
    if img_width == 0 || img_height == 0 || x >= img_width || y >= img_height {
        return Err(format!(
            "Capture region ({}, {}, {}x{}) is outside window bounds ({}x{})",
            x, y, width, height, img_width, img_height
        ));
    }

    let safe_width = width.min(img_width - x);
    let safe_height = height.min(img_height - y);
    if safe_width == 0 || safe_height == 0 {
        return Err("Capture region produced an empty crop".to_string());
    }

    Ok(dyn_image.crop_imm(x, y, safe_width, safe_height))
}

#[cfg(any(target_os = "linux", test))]
fn is_wayland_env(wayland_display: Option<&str>, xdg_session_type: Option<&str>) -> bool {
    wayland_display.is_some_and(|v| !v.trim().is_empty())
        || xdg_session_type.is_some_and(|v| v.trim().eq_ignore_ascii_case("wayland"))
}

#[cfg(any(target_os = "linux", test))]
fn parse_xprop_desktop_id(text: &str) -> Option<u32> {
    let val_str = text.split('=').nth(1)?.trim();
    if let Some(hex) = val_str
        .strip_prefix("0x")
        .or_else(|| val_str.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).ok()
    } else {
        val_str.parse::<u32>().ok()
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_xprop_client_list(text: &str) -> Vec<u32> {
    let Some(ids_str) = text.split('=').nth(1) else {
        return Vec::new();
    };
    ids_str
        .split(',')
        .filter_map(|token| {
            let trimmed = token.trim();
            let hex = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .unwrap_or(trimmed);
            u32::from_str_radix(hex, 16).ok()
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn run_xprop_with_timeout(args: &[&str], timeout: std::time::Duration) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if timeout.is_zero() {
        return None;
    }

    let mut child = Command::new("xprop")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(XPROP_MAX_STDOUT_BYTES as u64)
            .read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(5).min(deadline - now));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    let status = status?;
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Get the set of X11 window IDs on the current desktop via EWMH.
/// Only runs on Linux X11 sessions (skipped on macOS/Windows and Wayland).
/// Returns None if EWMH is unavailable, times out, or lacks _NET_WM_DESKTOP
/// metadata (graceful fallback — all windows shown).
#[cfg(target_os = "linux")]
fn get_current_desktop_window_ids(candidate_ids: &HashSet<u32>) -> Option<HashSet<u32>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    if candidate_ids.is_empty() {
        return None;
    }

    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let xdg_session_type = std::env::var("XDG_SESSION_TYPE").ok();
    if is_wayland_env(wayland_display.as_deref(), xdg_session_type.as_deref()) {
        return None;
    }

    let total_deadline = Instant::now() + Duration::from_millis(XPROP_TOTAL_BUDGET_MS);
    let per_cmd = Duration::from_millis(XPROP_COMMAND_TIMEOUT_MS);

    let current_desktop_text =
        run_xprop_with_timeout(&["-root", "_NET_CURRENT_DESKTOP"], per_cmd)?;
    let current_desktop = parse_xprop_desktop_id(&current_desktop_text)?;

    let remaining = total_deadline.saturating_duration_since(Instant::now());
    let client_list_text = run_xprop_with_timeout(
        &["-root", "-notype", "_NET_CLIENT_LIST"],
        per_cmd.min(remaining),
    )?;
    let client_ids = parse_xprop_client_list(&client_list_text);
    if client_ids.is_empty() {
        return None;
    }

    // Only query windows that xcap actually returned as visible candidates.
    let target_ids: Vec<u32> = client_ids
        .into_iter()
        .filter(|id| candidate_ids.contains(id))
        .collect();
    if target_ids.is_empty() || target_ids.len() > XPROP_MAX_CANDIDATES {
        return None;
    }

    let observed_desktop_prop = AtomicBool::new(false);
    let any_timeout = AtomicBool::new(false);
    let on_current = std::sync::Mutex::new(HashSet::new());

    std::thread::scope(|scope| {
        for chunk in target_ids.chunks(8) {
            let mut handles = Vec::with_capacity(chunk.len());
            for &wid in chunk {
                let observed_ref = &observed_desktop_prop;
                let timeout_ref = &any_timeout;
                let on_current_ref = &on_current;
                handles.push(scope.spawn(move || {
                    let remaining = total_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        timeout_ref.store(true, Ordering::Relaxed);
                        return;
                    }
                    let id_arg = format!("0x{:x}", wid);
                    let Some(prop_text) = run_xprop_with_timeout(
                        &["-id", &id_arg, "-notype", "_NET_WM_DESKTOP"],
                        per_cmd.min(remaining),
                    ) else {
                        if Instant::now() >= total_deadline {
                            timeout_ref.store(true, Ordering::Relaxed);
                        }
                        return;
                    };
                    if let Some(desktop) = parse_xprop_desktop_id(&prop_text) {
                        observed_ref.store(true, Ordering::Relaxed);
                        if desktop == current_desktop || desktop == 0xFFFFFFFF {
                            if let Ok(mut guard) = on_current_ref.lock() {
                                guard.insert(wid);
                            }
                        }
                    }
                }));
            }
            for handle in handles {
                let _ = handle.join();
            }
            if any_timeout.load(Ordering::Relaxed) {
                break;
            }
        }
    });

    if any_timeout.load(Ordering::Relaxed) || !observed_desktop_prop.load(Ordering::Relaxed) {
        return None;
    }

    on_current.into_inner().ok()
}

#[cfg(not(target_os = "linux"))]
fn get_current_desktop_window_ids(_candidate_ids: &HashSet<u32>) -> Option<HashSet<u32>> {
    None
}

pub fn list_windows() -> Result<Vec<WindowInfo>, String> {
    let windows = xcap::Window::all().map_err(|e| e.to_string())?;
    let candidates: Vec<WindowInfo> = windows
        .into_iter()
        .filter(|w| {
            !w.is_minimized().unwrap_or(true)
                && w.width().unwrap_or(0) > 50
                && w.height().unwrap_or(0) > 50
                && !(w.title().unwrap_or_default().is_empty()
                    && w.app_name().unwrap_or_default().is_empty())
        })
        .filter_map(|window| {
            let id = window.id().ok()?;
            Some(WindowInfo {
                id,
                title: window.title().unwrap_or_default(),
                app_name: window.app_name().unwrap_or_default(),
                x: window.x().unwrap_or(0),
                y: window.y().unwrap_or(0),
                width: window.width().ok()?,
                height: window.height().ok()?,
            })
        })
        .collect();

    // On Linux X11 with virtual desktops, filter to current workspace only.
    // Falls back to showing all windows on Wayland, non-Linux OSes, or if EWMH is unavailable.
    let candidate_ids: HashSet<u32> = candidates.iter().map(|w| w.id).collect();
    let desktop_filter = get_current_desktop_window_ids(&candidate_ids);

    Ok(match desktop_filter {
        Some(allowed) => candidates
            .into_iter()
            .filter(|w| allowed.contains(&w.id))
            .collect(),
        None => candidates,
    })
}

pub fn capture_window(window_id: u32) -> Result<CaptureResult, String> {
    let windows = xcap::Window::all().map_err(|e| e.to_string())?;
    let window = windows
        .into_iter()
        .find(|w| w.id().ok() == Some(window_id))
        .ok_or_else(|| "Window not found".to_string())?;
    let image = window.capture_image().map_err(|e| e.to_string())?;
    encode_png(image::DynamicImage::ImageRgba8(image))
}

pub fn capture_window_region(
    window_id: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<CaptureResult, String> {
    if width == 0 || height == 0 {
        return Err("Capture region width and height must be greater than zero".to_string());
    }
    let windows = xcap::Window::all().map_err(|e| e.to_string())?;
    let window = windows
        .into_iter()
        .find(|w| w.id().ok() == Some(window_id))
        .ok_or_else(|| "Window not found".to_string())?;
    let image = window.capture_image().map_err(|e| e.to_string())?;
    let dyn_image = image::DynamicImage::ImageRgba8(image);
    let cropped = crop_image_region(dyn_image, x, y, width, height)?;
    encode_png(cropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image(width: u32, height: u32) -> image::DynamicImage {
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(width, height))
    }

    #[test]
    fn crop_image_region_rejects_zero_or_out_of_bounds_regions() {
        let img = test_image(100, 80);
        assert!(crop_image_region(img.clone(), 0, 0, 0, 10).is_err());
        assert!(crop_image_region(img.clone(), 0, 0, 10, 0).is_err());
        assert!(crop_image_region(img.clone(), 100, 0, 10, 10).is_err());
        assert!(crop_image_region(img.clone(), 0, 80, 10, 10).is_err());
        assert!(crop_image_region(img, 200, 200, 50, 50).is_err());
    }

    #[test]
    fn crop_image_region_clamps_partially_overlapping_region() {
        let img = test_image(100, 80);
        let cropped = crop_image_region(img, 70, 50, 60, 60).expect("valid partial overlap");
        assert_eq!(cropped.dimensions(), (30, 30));
    }

    #[test]
    fn prepare_capture_image_downscales_oversized_hidpi_captures() {
        let oversized = test_image(5120, 2880);
        let scaled = prepare_capture_image(oversized, MAX_CAPTURE_DIMENSION);
        let (w, h) = scaled.dimensions();
        assert!(w <= MAX_CAPTURE_DIMENSION && h <= MAX_CAPTURE_DIMENSION);
        assert_eq!((w, h), (3840, 2160));

        let normal = test_image(1280, 720);
        let unchanged = prepare_capture_image(normal, MAX_CAPTURE_DIMENSION);
        assert_eq!(unchanged.dimensions(), (1280, 720));
    }

    #[test]
    fn wayland_detection_matches_display_or_session_type() {
        assert!(is_wayland_env(Some("wayland-0"), None));
        assert!(is_wayland_env(None, Some("wayland")));
        assert!(is_wayland_env(Some(""), Some("Wayland")));
        assert!(!is_wayland_env(None, Some("x11")));
        assert!(!is_wayland_env(Some("  "), Some("x11")));
    }

    #[test]
    fn xprop_parsers_handle_decimal_hex_and_empty_values() {
        assert_eq!(
            parse_xprop_desktop_id("_NET_CURRENT_DESKTOP(CARDINAL) = 2\n"),
            Some(2)
        );
        assert_eq!(
            parse_xprop_desktop_id("_NET_WM_DESKTOP = 0xFFFFFFFF\n"),
            Some(0xFFFF_FFFF)
        );
        assert_eq!(parse_xprop_desktop_id("_NET_WM_DESKTOP:  not found."), None);
        assert_eq!(
            parse_xprop_client_list("_NET_CLIENT_LIST = 0xb00003, 0xf00001\n"),
            vec![0x00b0_0003, 0x00f0_0001]
        );
        assert!(parse_xprop_client_list("_NET_CLIENT_LIST:  not found.").is_empty());
    }
}
