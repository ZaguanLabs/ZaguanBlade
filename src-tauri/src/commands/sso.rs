use crate::app_state::AppState;
use crate::commands::require_main_window;
use crate::config;
use crate::sso::{self, ApprovedLogin, PollOutcome, SsoLoginResult, SsoProgressEvent};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{Emitter, State};
use tauri_plugin_opener::OpenerExt;
use tokio::time::{sleep, Instant};
use tokio_util::sync::CancellationToken;

const MAX_SSO_EXPIRES_IN_SECS: u64 = 3600;
const MAX_SSO_INTERVAL_SECS: u64 = 60;

#[tauri::command]
pub async fn start_sso_login(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<SsoLoginResult, String> {
    require_main_window(&window)?;

    let generation = state
        .sso_generation
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    let cancel_token = CancellationToken::new();
    {
        let mut active = state
            .sso_cancel
            .lock()
            .map_err(|error| format!("Failed to lock sign-in state: {error}"))?;
        if active.is_some() {
            return Err("A Zaguán sign-in is already in progress.".to_string());
        }
        *active = Some((generation, cancel_token.clone()));
    }

    let result = run_sso_login(&app, &state, &cancel_token).await;

    if let Ok(mut active) = state.sso_cancel.lock() {
        if active
            .as_ref()
            .is_some_and(|(stored_gen, _)| *stored_gen == generation)
        {
            *active = None;
        }
    }

    if let Err(message) = &result {
        if !cancel_token.is_cancelled() {
            emit_progress(
                &app,
                SsoProgressEvent {
                    status: "error".to_string(),
                    user_code: None,
                    verification_uri: None,
                    message: Some(message.clone()),
                    email: None,
                    tier: None,
                },
            );
        }
    }

    result
}

#[tauri::command]
pub fn cancel_sso_login(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main_window(&window)?;
    let cancel = state
        .sso_cancel
        .lock()
        .map_err(|error| format!("Failed to lock sign-in state: {error}"))?
        .take();
    if let Some((_, token)) = cancel {
        token.cancel();
    }
    Ok(())
}

#[tauri::command]
pub async fn sign_out_zaguan(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main_window(&window)?;
    if let Ok(mut active) = state.sso_cancel.lock() {
        if let Some((_, token)) = active.take() {
            token.cancel();
        }
    }

    let _write_guard = state.config_write_lock.lock().await;
    let path = config::default_api_config_path();
    tokio::task::spawn_blocking(move || config::clear_zaguan_account(&path))
        .await
        .map_err(|error| format!("sign out task failed: {error}"))??;

    {
        let mut cfg = state
            .config
            .lock()
            .map_err(|error| format!("Failed to lock settings: {error}"))?;
        cfg.api_key.clear();
        cfg.user_id.clear();
        cfg.user_email.clear();
        cfg.tier.clear();
    }
    state.api_key_from_env.store(false, Ordering::Relaxed);

    state
        .warmup_client
        .update_credentials(config::default_blade_url(), String::new(), String::new());
    state
        .ws_connection
        .update_credentials(config::default_blade_url(), String::new())
        .await;

    if let Ok(mut user_id) = state.user_id.lock() {
        *user_id = None;
    }

    let _ = app.emit("remote-settings-changed", ());
    Ok(())
}

fn cancelled_error(app: &tauri::AppHandle) -> String {
    emit_progress(
        app,
        SsoProgressEvent {
            status: "cancelled".to_string(),
            user_code: None,
            verification_uri: None,
            message: Some("Sign-in cancelled.".to_string()),
            email: None,
            tier: None,
        },
    );
    "Zaguán sign-in cancelled.".to_string()
}

async fn run_sso_login(
    app: &tauri::AppHandle,
    state: &AppState,
    cancel_token: &CancellationToken,
) -> Result<SsoLoginResult, String> {
    let client = sso::build_sso_client()?;
    let website_base_url = sso::validated_website_base_url()?;

    emit_progress(
        app,
        SsoProgressEvent {
            status: "starting".to_string(),
            user_code: None,
            verification_uri: None,
            message: None,
            email: None,
            tier: None,
        },
    );

    let start = tokio::select! {
        _ = cancel_token.cancelled() => return Err(cancelled_error(app)),
        res = sso::start_device_auth(&client, &website_base_url) => res?,
    };

    emit_progress(
        app,
        SsoProgressEvent {
            status: "verification_required".to_string(),
            user_code: Some(start.user_code.clone()),
            verification_uri: Some(start.verification_uri_complete.clone()),
            message: None,
            email: None,
            tier: None,
        },
    );

    if let Err(error) = app
        .opener()
        .open_url(start.verification_uri_complete.clone(), None::<&str>)
    {
        eprintln!("[SSO] Failed to open verification URL: {error}");
    }

    let expires_in = start.expires_in.clamp(1, MAX_SSO_EXPIRES_IN_SECS);
    let now = Instant::now();
    let deadline = now
        .checked_add(Duration::from_secs(expires_in))
        .unwrap_or(now + Duration::from_secs(MAX_SSO_EXPIRES_IN_SECS));
    let base_interval = Duration::from_secs(start.interval.clamp(1, MAX_SSO_INTERVAL_SECS));
    let mut poll_delay = base_interval;
    let mut transient_backoff_secs: u64 = 2;

    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("Zaguán sign-in expired. Start a new sign-in request.".to_string());
        }

        let remaining = deadline.saturating_duration_since(now);
        let sleep_for = poll_delay.min(remaining);

        tokio::select! {
            _ = cancel_token.cancelled() => {
                return Err(cancelled_error(app));
            }
            _ = sleep(sleep_for) => {}
        }

        if Instant::now() >= deadline {
            return Err("Zaguán sign-in expired. Start a new sign-in request.".to_string());
        }

        let outcome = tokio::select! {
            _ = cancel_token.cancelled() => {
                return Err(cancelled_error(app));
            }
            res = sso::poll_device_auth(&client, &website_base_url, &start.device_code) => res?,
        };

        match outcome {
            PollOutcome::TransientError(err) => {
                eprintln!("[SSO] {err}; retrying in {transient_backoff_secs}s");
                poll_delay = Duration::from_secs(transient_backoff_secs);
                transient_backoff_secs = (transient_backoff_secs * 2).min(30);
            }
            PollOutcome::RateLimited(retry_after) => {
                transient_backoff_secs = 2;
                poll_delay = retry_after.clamp(Duration::from_secs(1), Duration::from_secs(MAX_SSO_INTERVAL_SECS));
                emit_progress(
                    app,
                    SsoProgressEvent {
                        status: "rate_limited".to_string(),
                        user_code: Some(start.user_code.clone()),
                        verification_uri: Some(start.verification_uri.clone()),
                        message: Some(format!(
                            "Waiting {} seconds before retrying.",
                            poll_delay.as_secs()
                        )),
                        email: None,
                        tier: None,
                    },
                );
            }
            PollOutcome::Status(response) => {
                transient_backoff_secs = 2;
                match response.status.as_str() {
                    "pending" => {
                        poll_delay = base_interval;
                        emit_progress(
                            app,
                            SsoProgressEvent {
                                status: "pending".to_string(),
                                user_code: Some(start.user_code.clone()),
                                verification_uri: Some(start.verification_uri.clone()),
                                message: None,
                                email: None,
                                tier: None,
                            },
                        );
                    }
                    "pending_subscription" => {
                        poll_delay = base_interval;
                        emit_progress(
                            app,
                            SsoProgressEvent {
                                status: "pending_subscription".to_string(),
                                user_code: Some(start.user_code.clone()),
                                verification_uri: Some(start.verification_uri_complete.clone()),
                                message: Some("Finish subscription checkout in the browser, then approve this device.".to_string()),
                                email: None,
                                tier: None,
                            },
                        );
                    }
                    "approved" => {
                        if cancel_token.is_cancelled() {
                            return Err(cancelled_error(app));
                        }
                        let approved = sso::approved_login(response)?;
                        let result =
                            persist_approved_login(app, state, cancel_token, approved).await?;
                        emit_progress(
                            app,
                            SsoProgressEvent {
                                status: "approved".to_string(),
                                user_code: None,
                                verification_uri: None,
                                message: None,
                                email: Some(result.email.clone()),
                                tier: result.tier.clone(),
                            },
                        );
                        let _ = app.emit("remote-settings-changed", ());
                        return Ok(result);
                    }
                    "denied" => {
                        return Err("Zaguán sign-in was denied in the browser.".to_string())
                    }
                    "expired" => {
                        return Err(
                            "Zaguán sign-in expired. Start a new sign-in request.".to_string()
                        )
                    }
                    "consumed" => {
                        return Err(
                            "This Zaguán sign-in was already used. Start a new request.".to_string()
                        )
                    }
                    other => return Err(format!("Unexpected Zaguán sign-in status: {other}")),
                }
            }
        }
    }
}

async fn persist_approved_login(
    app: &tauri::AppHandle,
    state: &AppState,
    cancel_token: &CancellationToken,
    approved: ApprovedLogin,
) -> Result<SsoLoginResult, String> {
    if !config::is_valid_zaguan_api_key(&approved.api_key) {
        return Err("Approved sign-in returned an API key in an invalid format.".to_string());
    }

    let _write_guard = state.config_write_lock.lock().await;
    if cancel_token.is_cancelled() {
        return Err(cancelled_error(app));
    }

    let path = config::default_api_config_path();
    let api_key_save = approved.api_key.clone();
    let user_id_save = approved.user_id.clone();
    let email_save = approved.email.clone();
    let tier_save = approved.tier.clone().unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        if let Err(error) = config::ensure_global_prompts_dir() {
            eprintln!("[CONFIG] Failed to ensure global prompts directory: {error}");
        }
        config::save_sso_credentials(&path, &api_key_save, &user_id_save, &email_save, &tier_save)
    })
    .await
    .map_err(|error| format!("save sso credentials task failed: {error}"))??;

    {
        let mut cfg = state
            .config
            .lock()
            .map_err(|error| format!("Failed to lock settings: {error}"))?;
        cfg.api_key = approved.api_key.clone();
        cfg.user_id = approved.user_id.clone();
        cfg.user_email = approved.email.clone();
        cfg.tier = approved.tier.clone().unwrap_or_default();
    }
    state.api_key_from_env.store(false, Ordering::Relaxed);

    state.warmup_client.update_credentials(
        config::default_blade_url(),
        approved.api_key.clone(),
        approved.user_id.clone(),
    );
    state
        .ws_connection
        .update_credentials(config::default_blade_url(), approved.api_key)
        .await;

    if let Ok(mut user_id) = state.user_id.lock() {
        *user_id = Some(approved.user_id.clone());
    }

    Ok(SsoLoginResult {
        user_id: approved.user_id,
        email: approved.email,
        tier: approved.tier,
    })
}

fn emit_progress(app: &tauri::AppHandle, payload: SsoProgressEvent) {
    let _ = app.emit("sso-login-progress", payload);
}
