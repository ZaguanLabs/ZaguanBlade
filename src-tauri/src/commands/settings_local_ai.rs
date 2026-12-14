use crate::app_state::AppState;
use crate::commands::require_main_window;
use crate::config::{self, LocalAiConfig};
use tauri::State;

#[tauri::command]
pub fn get_local_ai_settings(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<LocalAiConfig, String> {
    require_main_window(&window)?;
    Ok(state
        .config
        .lock()
        .map_err(|e| format!("Failed to lock local AI settings: {}", e))?
        .local_ai_config())
}

#[tauri::command]
pub async fn save_local_ai_settings(
    window: tauri::WebviewWindow,
    settings: LocalAiConfig,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main_window(&window)?;
    if settings.ollama_enabled {
        config::validate_http_endpoint_url(&settings.ollama_url, "Ollama")?;
    }
    if settings.openai_compat_enabled {
        let normalized = config::normalize_openai_compat_url(&settings.openai_compat_url);
        config::validate_http_endpoint_url(&normalized, "OpenAI-compatible server")?;
    }

    state.wait_for_keyring_hydrated().await;
    let _write_guard = state.config_write_lock.lock().await;

    let settings_to_save = settings.clone();
    let path = config::default_api_config_path();
    tokio::task::spawn_blocking(move || config::save_local_ai_config(&path, &settings_to_save))
        .await
        .map_err(|e| format!("save local ai settings task failed: {}", e))??;

    let mut cfg = state
        .config
        .lock()
        .map_err(|e| format!("Failed to lock local AI settings: {}", e))?;
    cfg.apply_local_ai_config(&settings);
    Ok(())
}

#[tauri::command]
pub async fn test_local_ollama_connection(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    ollama_url: Option<String>,
    ollama_cloud_enabled: Option<bool>,
    ollama_cloud_api_key: Option<String>,
) -> Result<(), String> {
    require_main_window(&window)?;
    let (url, cloud_enabled, cloud_api_key) = {
        let config = state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock local AI settings: {}", e))?;
        let url = ollama_url.unwrap_or_else(|| config.ollama_url.clone());
        let cloud_enabled = ollama_cloud_enabled.unwrap_or(config.ollama_cloud_enabled);
        let cloud_key = ollama_cloud_api_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| config.ollama_cloud_api_key.clone());
        (url, cloud_enabled, cloud_key)
    };
    crate::models::ollama::test_connection(&url, cloud_enabled, &cloud_api_key).await
}

#[tauri::command]
pub fn refresh_local_ollama_models(window: tauri::WebviewWindow) -> Result<(), String> {
    require_main_window(&window)?;
    crate::models::ollama::clear_cache();
    Ok(())
}

#[tauri::command]
pub async fn test_local_openai_compat_connection(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    server_url: Option<String>,
) -> Result<(), String> {
    require_main_window(&window)?;
    let url = if let Some(url) = server_url {
        url
    } else {
        let config = state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock local AI settings: {}", e))?;
        config.openai_compat_url.clone()
    };
    crate::models::openai_compat::test_connection(&url).await
}

#[tauri::command]
pub fn refresh_local_openai_compat_models(window: tauri::WebviewWindow) -> Result<(), String> {
    require_main_window(&window)?;
    crate::models::openai_compat::clear_cache();
    Ok(())
}

#[derive(serde::Serialize)]
pub struct LocalModelPromptStatus {
    pub id: String,
    pub name: String,
    pub provider: Option<String>,
    /// True when a user-saved prompt file resolves for this model.
    pub has_local_prompt: bool,
    /// The matched prompt file name (e.g. "llama3:8b.md"), when `has_local_prompt`.
    pub prompt_file: Option<String>,
    /// Which bundled default applies when there is no local prompt: "local" | "cloud".
    pub builtin_kind: String,
}

/// Lists the currently-available LOCAL models (Ollama + OpenAI-compatible) together
/// with their user-prompt status, for the Settings -> Local AI models list.
#[tauri::command]
pub async fn list_local_models_with_prompt_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    draft_settings: Option<LocalAiConfig>,
) -> Result<Vec<LocalModelPromptStatus>, String> {
    require_main_window(&window)?;
    let mut config = {
        state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock local AI settings: {}", e))?
            .clone()
    };
    if let Some(draft) = draft_settings {
        if draft.ollama_enabled {
            config::validate_http_endpoint_url(&draft.ollama_url, "Ollama")?;
        }
        if draft.openai_compat_enabled {
            let normalized = config::normalize_openai_compat_url(&draft.openai_compat_url);
            config::validate_http_endpoint_url(&normalized, "OpenAI-compatible server")?;
        }
        config.apply_local_ai_config(&draft);
    }

    let ollama = async {
        if !config.ollama_enabled {
            return Vec::new();
        }
        crate::models::ollama::get_models(
            &config.ollama_url,
            config.ollama_cloud_enabled,
            &config.ollama_cloud_api_key,
        )
        .await
    };
    let compat = async {
        if !config.openai_compat_enabled {
            return Vec::new();
        }
        crate::models::openai_compat::get_models(&config.openai_compat_url).await
    };

    let (mut models, compat_models) = tokio::join!(ollama, compat);
    models.extend(compat_models);
    let model_ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let prompt_statuses =
        tokio::task::spawn_blocking(move || config::local_prompt_statuses_for_models(&model_ids))
            .await
            .map_err(|e| format!("resolve local prompt statuses task failed: {}", e))?;

    let result = models
        .into_iter()
        .zip(prompt_statuses)
        .map(|(m, (has_local_prompt, prompt_file))| {
            let builtin_kind = config::builtin_prompt_kind(&m.id).to_string();
            LocalModelPromptStatus {
                id: m.id,
                name: m.name,
                provider: m.provider,
                has_local_prompt,
                prompt_file,
                builtin_kind,
            }
        })
        .collect();
    Ok(result)
}
