use crate::app_state::AppState;
use crate::config::{default_api_config_path, load_api_config, save_api_config};
use crate::remote_control::RemoteControlStatus;
use serde::Deserialize;
use tauri::State;

#[derive(Deserialize)]
struct TelegramUser {
    username: String,
}

#[derive(Deserialize)]
struct GetMeResponse {
    ok: bool,
    result: Option<TelegramUser>,
    description: Option<String>,
}

/// Get current remote control status (pairing state, connected user, etc.)
#[tauri::command]
pub async fn get_remote_control_status(
    state: State<'_, AppState>,
) -> Result<RemoteControlStatus, String> {
    Ok(state.remote_control.get_status().await)
}

/// Set and verify a Telegram Bot Token.
#[tauri::command]
pub async fn set_telegram_bot_token(
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    token: String,
) -> Result<RemoteControlStatus, String> {
    let trimmed_token = token.trim().to_string();
    if trimmed_token.is_empty() {
        return Err("Bot token cannot be empty".to_string());
    }

    let res = state
        .http_client
        .get(format!(
            "https://api.telegram.org/bot{}/getMe",
            trimmed_token
        ))
        .send()
        .await
        .map_err(|e| format!("Failed to reach Telegram: {}", e))?;

    let get_me: GetMeResponse = res
        .json()
        .await
        .map_err(|e| format!("Failed to parse Telegram response: {}", e))?;

    if !get_me.ok {
        return Err(get_me
            .description
            .unwrap_or_else(|| "Invalid bot token".to_string()));
    }

    // `ok` and `result` are independent fields on the wire: a response can report
    // success without carrying a user object. Unwrapping here would panic inside
    // the command rather than surfacing as a normal error in the settings dialog.
    let bot_username = get_me
        .result
        .ok_or_else(|| "Telegram accepted the token but returned no bot details".to_string())?
        .username;

    // Update in-memory config and persist off the async runtime
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.telegram_bot_token = trimmed_token.clone();
    }
    let token_to_save = trimmed_token.clone();
    if let Err(e) = tokio::task::spawn_blocking(move || {
        let config_path = default_api_config_path();
        let mut config = load_api_config(&config_path);
        config.telegram_bot_token = token_to_save;
        save_api_config(&config_path, &config)
    })
    .await
    .map_err(|e| format!("save bot token task failed: {}", e))
    .and_then(|res| res)
    {
        eprintln!("Failed to save bot token: {}", e);
    }

    // Set state
    state
        .remote_control
        .set_configured(bot_username.clone())
        .await;

    // Start polling in background
    crate::telegram_service::start_polling(app_handle.clone(), trimmed_token, bot_username).await;

    Ok(state.remote_control.get_status().await)
}

/// Disconnect the remote control session
#[tauri::command]
pub async fn disconnect_remote_control(
    state: State<'_, AppState>,
) -> Result<RemoteControlStatus, String> {
    state.remote_control.disconnect().await;

    // Clear in-memory and persisted config off the async runtime
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.telegram_bot_token.clear();
    }
    let _ = tokio::task::spawn_blocking(move || {
        let config_path = default_api_config_path();
        let mut config = load_api_config(&config_path);
        config.telegram_bot_token.clear();
        let _ = save_api_config(&config_path, &config);
    })
    .await;

    // Stop polling
    crate::telegram_service::stop_polling().await;

    Ok(state.remote_control.get_status().await)
}
