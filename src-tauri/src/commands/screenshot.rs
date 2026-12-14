use crate::commands::require_main_window;
use crate::screenshot;

#[tauri::command]
pub async fn list_capturable_windows(
    window: tauri::WebviewWindow,
) -> Result<Vec<screenshot::WindowInfo>, String> {
    require_main_window(&window)?;
    tokio::task::spawn_blocking(screenshot::list_windows)
        .await
        .map_err(|e| format!("list capturable windows task failed: {}", e))?
}

#[tauri::command]
pub async fn capture_window(
    window: tauri::WebviewWindow,
    window_id: u32,
) -> Result<screenshot::CaptureResult, String> {
    require_main_window(&window)?;
    tokio::task::spawn_blocking(move || screenshot::capture_window(window_id))
        .await
        .map_err(|e| format!("capture window task failed: {}", e))?
}

#[tauri::command]
pub async fn capture_window_region(
    window: tauri::WebviewWindow,
    window_id: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<screenshot::CaptureResult, String> {
    require_main_window(&window)?;
    tokio::task::spawn_blocking(move || {
        screenshot::capture_window_region(window_id, x, y, width, height)
    })
    .await
    .map_err(|e| format!("capture window region task failed: {}", e))?
}
