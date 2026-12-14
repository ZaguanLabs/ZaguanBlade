use std::sync::atomic::Ordering;

use crate::app_state::AppState;
use crate::commands::require_main_window;
use crate::config::{self, RemoteAiConfig};
use tauri::{AppHandle, Manager, State};

#[tauri::command]
pub fn get_remote_ai_settings(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<RemoteAiConfig, String> {
    require_main_window(&window)?;
    Ok(state
        .config
        .lock()
        .map_err(|e| format!("Failed to lock remote settings: {}", e))?
        .remote_config())
}

#[tauri::command]
pub async fn save_remote_ai_settings(
    window: tauri::WebviewWindow,
    app: AppHandle,
    settings: RemoteAiConfig,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main_window(&window)?;
    state.wait_for_keyring_hydrated().await;

    let _write_guard = state.config_write_lock.lock().await;
    let settings_to_save = settings.clone();
    let path = config::default_api_config_path();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = config::ensure_global_prompts_dir() {
            eprintln!("[CONFIG] Failed to ensure global prompts directory: {}", e);
        }
        config::save_remote_ai_config(&path, &settings_to_save)
    })
    .await
    .map_err(|e| format!("save remote ai settings task failed: {}", e))??;

    let (next_api_key, next_user_id_str) = {
        let mut cfg = state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock remote settings: {}", e))?;
        cfg.apply_remote_config(&settings);
        if settings.clear_api_key || !settings.api_key.trim().is_empty() {
            state.api_key_from_env.store(false, Ordering::Relaxed);
        }
        (cfg.api_key.clone(), cfg.user_id.clone())
    };

    if let Some(main_window) = app.get_webview_window("main") {
        let _ =
            main_window.set_background_color(Some(crate::theme_background_color(&settings.theme)));
    }

    let next_user_id = if next_user_id_str.trim().is_empty() {
        None
    } else {
        Some(next_user_id_str.clone())
    };
    state.warmup_client.update_credentials(
        config::default_blade_url(),
        next_api_key.clone(),
        next_user_id_str,
    );
    state
        .ws_connection
        .update_credentials(config::default_blade_url(), next_api_key)
        .await;
    let mut user_id = state
        .user_id
        .lock()
        .map_err(|e| format!("Failed to lock user ID: {}", e))?;
    *user_id = next_user_id;

    Ok(())
}

/// Narrow display-preference save used by font zoom controls.
/// Never touches credentials, theme, or Telegram configuration.
#[tauri::command]
pub async fn save_display_settings(
    window: tauri::WebviewWindow,
    editor_font_size: u8,
    chat_font_size: u8,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main_window(&window)?;
    let _write_guard = state.config_write_lock.lock().await;
    let path = config::default_api_config_path();
    let (editor, chat) = tokio::task::spawn_blocking(move || {
        config::save_display_settings(&path, editor_font_size, chat_font_size)
    })
    .await
    .map_err(|e| format!("save display settings task failed: {}", e))??;

    let mut cfg = state
        .config
        .lock()
        .map_err(|e| format!("Failed to lock remote settings: {}", e))?;
    cfg.editor_font_size = editor;
    cfg.chat_font_size = chat;

    Ok(())
}
