use crate::app_state::AppState;
use crate::commands::require_main_window;
use crate::config::{self, default_api_config_path};
use crate::remote_control::RemoteControlStatus;
use tauri::{Emitter, State};

/// Get current remote control status (pairing state, connected user, etc.)
#[tauri::command]
pub async fn get_remote_control_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<RemoteControlStatus, String> {
    require_main_window(&window)?;
    Ok(state.remote_control.get_status().await)
}

/// Set and verify a Telegram Bot Token.
#[tauri::command]
pub async fn set_telegram_bot_token(
    window: tauri::WebviewWindow,
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<RemoteControlStatus, String> {
    require_main_window(&window)?;
    let trimmed_token = crate::telegram_service::validate_bot_token(&token)?.to_string();
    let bot_username = crate::telegram_service::fetch_bot_username(&trimmed_token).await?;

    state.wait_for_keyring_hydrated().await;
    let _write_guard = state.config_write_lock.lock().await;

    // Persist to OS keyring + api.json FIRST; fail explicitly if keyring/disk write fails.
    let token_to_save = trimmed_token.clone();
    tokio::task::spawn_blocking(move || {
        let config_path = default_api_config_path();
        config::save_telegram_bot_token(&config_path, &token_to_save, None)
    })
    .await
    .map_err(|e| format!("save bot token task failed: {}", e))??;

    // Update in-memory config only after persistence succeeds.
    {
        let mut cfg = state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock config: {}", e))?;
        cfg.telegram_bot_token = trimmed_token.clone();
        cfg.telegram_chat_id = None;
    }

    // Fresh token starts unpaired with a short-lived single-use cryptographic pairing code.
    state
        .remote_control
        .set_configured_with_chat(bot_username.clone(), None)
        .await;

    // Start polling in background
    crate::telegram_service::start_polling(app_handle.clone(), trimmed_token, bot_username).await;

    let status = state.remote_control.get_status().await;
    let _ = app_handle.emit("remote_control_status", status.clone());
    let _ = app_handle.emit("remote-settings-changed", ());
    Ok(status)
}

/// Regenerate a short-lived single-use Telegram pairing code while unpaired.
#[tauri::command]
pub async fn regenerate_telegram_pairing_token(
    window: tauri::WebviewWindow,
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<RemoteControlStatus, String> {
    require_main_window(&window)?;
    state.remote_control.regenerate_pairing_token().await?;
    let status = state.remote_control.get_status().await;
    let _ = app_handle.emit("remote_control_status", status.clone());
    Ok(status)
}

/// Disconnect the remote control session
#[tauri::command]
pub async fn disconnect_remote_control(
    window: tauri::WebviewWindow,
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<RemoteControlStatus, String> {
    require_main_window(&window)?;

    // Stop polling first so no incoming updates race with teardown.
    crate::telegram_service::stop_polling().await;
    state.remote_control.disconnect().await;

    let _write_guard = state.config_write_lock.lock().await;
    tokio::task::spawn_blocking(move || {
        let config_path = default_api_config_path();
        config::clear_telegram_credentials(&config_path)
    })
    .await
    .map_err(|e| format!("disconnect remote control task failed: {}", e))??;

    {
        let mut cfg = state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock config: {}", e))?;
        cfg.telegram_bot_token.clear();
        cfg.telegram_chat_id = None;
    }

    let status = state.remote_control.get_status().await;
    let _ = app_handle.emit("remote_control_status", status.clone());
    let _ = app_handle.emit("remote-settings-changed", ());
    Ok(status)
}
