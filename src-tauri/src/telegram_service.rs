use crate::protocol::ToolCall;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex as StdMutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, Mutex};

const MAX_TELEGRAM_CHARS: usize = 4000;
const FLUSH_INTERVAL: Duration = Duration::from_millis(1200);
const WORKER_QUEUE_CAPACITY: usize = 256;

static POLLING_TASK: LazyLock<Mutex<Option<tokio::task::JoinHandle<()>>>> =
    LazyLock::new(|| Mutex::new(None));
static TELEGRAM_SEND_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| Client::new())
});
static TELEGRAM_POLL_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap_or_else(|_| Client::new())
});

static HAS_ACTIVE_INTERACTION: AtomicBool = AtomicBool::new(false);
static WORKER_TX: LazyLock<StdMutex<Option<mpsc::Sender<InteractionCmd>>>> =
    LazyLock::new(|| StdMutex::new(None));

enum InteractionCmd {
    Start {
        token: String,
        chat_id: String,
        message_id: Option<i64>,
    },
    Text(String),
    Reasoning(String),
    Tools(Vec<ToolCall>),
    Complete(tokio::sync::oneshot::Sender<bool>),
    Cancel,
}

/// Validate a Telegram Bot API token format (`<digits>:<30..64 ASCII [A-Za-z0-9_-]>`).
/// Prevents URL path/query injection when constructing `https://api.telegram.org/bot<token>/...`.
pub fn validate_bot_token(token: &str) -> Result<&str, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("Bot token cannot be empty".to_string());
    }
    let Some((bot_id, secret)) = trimmed.split_once(':') else {
        return Err("Invalid Telegram bot token format".to_string());
    };
    if bot_id.is_empty()
        || bot_id.len() > 20
        || !bot_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Invalid Telegram bot token format".to_string());
    }
    if !(20..=128).contains(&secret.len())
        || !secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid Telegram bot token format".to_string());
    }
    Ok(trimmed)
}

/// Sanitize a `reqwest::Error` so the Telegram bot token embedded in the URL
/// never leaks to stderr logs or frontend alerts.
pub fn format_safe_reqwest_error(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

#[derive(Deserialize)]
struct TelegramBotUser {
    username: String,
}

#[derive(Deserialize)]
struct GetMeResponse {
    ok: bool,
    result: Option<TelegramBotUser>,
    description: Option<String>,
}

/// Validate a Telegram bot token and fetch the bot's username using a bounded timeout client,
/// ensuring any network error never leaks the token-bearing request URL.
pub async fn fetch_bot_username(token: &str) -> Result<String, String> {
    let valid_token = validate_bot_token(token)?;
    let url = format!("https://api.telegram.org/bot{}/getMe", valid_token);
    let res = TELEGRAM_SEND_CLIENT
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Failed to reach Telegram: {}", format_safe_reqwest_error(e)))?;

    let get_me: GetMeResponse = res.json().await.map_err(|e| {
        format!(
            "Failed to parse Telegram response: {}",
            format_safe_reqwest_error(e)
        )
    })?;

    if !get_me.ok {
        return Err(get_me
            .description
            .unwrap_or_else(|| "Invalid bot token".to_string()));
    }

    get_me
        .result
        .map(|u| u.username)
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| "Telegram accepted the token but returned no bot details".to_string())
}

pub fn has_active_interaction() -> bool {
    HAS_ACTIVE_INTERACTION.load(Ordering::Acquire)
}

fn ensure_worker() -> mpsc::Sender<InteractionCmd> {
    let mut guard = WORKER_TX.lock().unwrap();
    if let Some(tx) = guard.as_ref() {
        if !tx.is_closed() {
            return tx.clone();
        }
    }
    let (tx, rx) = mpsc::channel(WORKER_QUEUE_CAPACITY);
    tauri::async_runtime::spawn(run_interaction_worker(rx));
    *guard = Some(tx.clone());
    tx
}

#[derive(Deserialize)]
struct UpdateResponse {
    ok: bool,
    #[serde(default)]
    result: Vec<Update>,
    #[serde(default)]
    error_code: Option<u16>,
    #[serde(default)]
    parameters: Option<ResponseParameters>,
}

#[derive(Deserialize)]
struct ResponseParameters {
    #[serde(default)]
    retry_after: Option<u64>,
}

#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    chat: Chat,
    text: Option<String>,
    #[serde(default)]
    date: i64,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
    #[serde(rename = "type")]
    chat_type: String,
}

#[derive(Serialize)]
struct SendMessageReq<'a> {
    chat_id: String,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    parse_mode: Option<String>,
}

#[derive(Serialize)]
struct EditMessageTextReq<'a> {
    chat_id: String,
    message_id: i64,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    parse_mode: Option<String>,
}

#[derive(Deserialize)]
struct SendMessageResult {
    ok: bool,
    result: Option<SentMessage>,
}

#[derive(Deserialize)]
struct SentMessage {
    message_id: i64,
}

struct ActiveInteraction {
    token: String,
    chat_id: String,
    message_id: Option<i64>,
    accumulated_text: String,
    reasoning_text: String,
    tool_status: Vec<String>,
    needs_flush: bool,
}

async fn run_interaction_worker(mut rx: mpsc::Receiver<InteractionCmd>) {
    let mut active: Option<ActiveInteraction> = None;
    let mut ticker = tokio::time::interval(FLUSH_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else {
                    HAS_ACTIVE_INTERACTION.store(false, Ordering::Release);
                    break;
                };
                match cmd {
                    InteractionCmd::Start { token, chat_id, message_id } => {
                        active = Some(ActiveInteraction {
                            token,
                            chat_id,
                            message_id,
                            accumulated_text: String::new(),
                            reasoning_text: String::new(),
                            tool_status: Vec::new(),
                            needs_flush: false,
                        });
                        HAS_ACTIVE_INTERACTION.store(true, Ordering::Release);
                    }
                    InteractionCmd::Text(chunk) => {
                        if let Some(int) = active.as_mut() {
                            int.accumulated_text.push_str(&chunk);
                            int.needs_flush = true;
                        }
                    }
                    InteractionCmd::Reasoning(chunk) => {
                        if let Some(int) = active.as_mut() {
                            int.reasoning_text.push_str(&chunk);
                            int.needs_flush = true;
                        }
                    }
                    InteractionCmd::Tools(calls) => {
                        if let Some(int) = active.as_mut() {
                            int.tool_status = calls.iter().map(format_tool_call).collect();
                            int.needs_flush = false;
                            flush_live_edit(int).await;
                        }
                    }
                    InteractionCmd::Complete(reply) => {
                        HAS_ACTIVE_INTERACTION.store(false, Ordering::Release);
                        let completed = if let Some(int) = active.take() {
                            flush_final_interaction(&int).await;
                            true
                        } else {
                            false
                        };
                        let _ = reply.send(completed);
                    }
                    InteractionCmd::Cancel => {
                        HAS_ACTIVE_INTERACTION.store(false, Ordering::Release);
                        active = None;
                    }
                }
            }
            _ = ticker.tick(), if active.as_ref().is_some_and(|i| i.needs_flush) => {
                if let Some(int) = active.as_mut() {
                    int.needs_flush = false;
                    flush_live_edit(int).await;
                }
            }
        }
    }
}

pub async fn start_polling(app_handle: AppHandle, token: String, _bot_username: String) {
    let Ok(validated) = validate_bot_token(&token) else {
        eprintln!("[Telegram] Refusing to start polling with invalid bot token format");
        return;
    };
    let token = validated.to_string();

    let mut task_guard = POLLING_TASK.lock().await;
    if let Some(task) = task_guard.take() {
        task.abort();
    }

    let handle = tokio::spawn(async move {
        let started_at = chrono::Utc::now().timestamp();
        let mut offset: i64 = drain_stale_updates(&token).await;
        let mut backoff_secs: u64 = 2;

        loop {
            let url = format!(
                "https://api.telegram.org/bot{}/getUpdates?offset={}&timeout=30",
                token, offset
            );

            match TELEGRAM_POLL_CLIENT.get(&url).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status == reqwest::StatusCode::UNAUTHORIZED {
                        eprintln!("[Telegram] Bot token rejected (HTTP 401); stopping polling.");
                        let state = app_handle.state::<crate::app_state::AppState>();
                        state.remote_control.disconnect().await;
                        cancel_telegram_interaction();
                        let _ = app_handle.emit(
                            "remote_control_status",
                            state.remote_control.get_status().await,
                        );
                        break;
                    }

                    match resp.json::<UpdateResponse>().await {
                        Ok(update_resp) if update_resp.ok => {
                            backoff_secs = 2;
                            for update in update_resp.result {
                                offset = offset.max(update.update_id + 1);
                                if let Some(msg) = update.message {
                                    // Drop messages queued before this polling session started.
                                    if msg.date > 0 && msg.date < started_at - 5 {
                                        continue;
                                    }
                                    handle_message(&app_handle, &token, msg).await;
                                }
                            }
                        }
                        Ok(update_resp) => {
                            if update_resp.error_code == Some(401) {
                                eprintln!("[Telegram] Bot token unauthorized (401); stopping polling.");
                                let state = app_handle.state::<crate::app_state::AppState>();
                                state.remote_control.disconnect().await;
                                cancel_telegram_interaction();
                                let _ = app_handle.emit(
                                    "remote_control_status",
                                    state.remote_control.get_status().await,
                                );
                                break;
                            }
                            let wait = update_resp
                                .parameters
                                .and_then(|p| p.retry_after)
                                .map(|s| s.clamp(1, 120))
                                .unwrap_or(backoff_secs);
                            eprintln!(
                                "[Telegram] getUpdates returned error (status={}, code={:?}); retrying in {}s",
                                status.as_u16(),
                                update_resp.error_code,
                                wait
                            );
                            tokio::time::sleep(Duration::from_secs(wait)).await;
                            backoff_secs = (backoff_secs * 2).min(60);
                        }
                        Err(e) => {
                            eprintln!(
                                "[Telegram] Failed to decode getUpdates (status={}): {}; retrying in {}s",
                                status.as_u16(),
                                format_safe_reqwest_error(e),
                                backoff_secs
                            );
                            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                            backoff_secs = (backoff_secs * 2).min(60);
                        }
                    }
                }
                Err(e) => {
                    eprintln!(
                        "[Telegram] Poll error: {}; retrying in {}s",
                        format_safe_reqwest_error(e),
                        backoff_secs
                    );
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(60);
                }
            }
        }
    });

    *task_guard = Some(handle);
}

/// Advance Telegram's update offset past any pre-existing updates queued while Blade was closed.
async fn drain_stale_updates(token: &str) -> i64 {
    let url = format!(
        "https://api.telegram.org/bot{}/getUpdates?offset=-1&timeout=0",
        token
    );
    let Ok(resp) = TELEGRAM_SEND_CLIENT.get(&url).send().await else {
        return 0;
    };
    let Ok(update_resp) = resp.json::<UpdateResponse>().await else {
        return 0;
    };
    if !update_resp.ok {
        return 0;
    }
    update_resp
        .result
        .into_iter()
        .map(|u| u.update_id + 1)
        .max()
        .unwrap_or(0)
}

pub async fn stop_polling() {
    let mut task_guard = POLLING_TASK.lock().await;
    if let Some(task) = task_guard.take() {
        task.abort();
    }
    cancel_telegram_interaction();
}

pub fn cancel_telegram_interaction() {
    HAS_ACTIVE_INTERACTION.store(false, Ordering::Release);
    let tx_opt = WORKER_TX.lock().unwrap().clone();
    if let Some(tx) = tx_opt {
        let _ = tx.try_send(InteractionCmd::Cancel);
    }
}

async fn handle_message(app_handle: &AppHandle, token: &str, msg: Message) {
    let text = msg.text.unwrap_or_default();
    let chat_id = msg.chat.id.to_string();
    let state = app_handle.state::<crate::app_state::AppState>();

    if !state.remote_control.is_configured().await {
        return;
    }

    // Only allow private chats
    if msg.chat.chat_type != "private" {
        return;
    }

    let status = state.remote_control.get_status().await;
    if status.telegram_chat_id.is_none() {
        // Security: require an explicit `/start <pairing_token>` matching the active
        // short-lived single-use token generated by the desktop Settings dialog.
        let trimmed = text.trim();
        let supplied_token = trimmed
            .strip_prefix("/start")
            .map(str::trim)
            .filter(|t| !t.is_empty());

        if let Some(candidate) = supplied_token {
            if state
                .remote_control
                .try_pair_with_token(chat_id.clone(), candidate)
                .await
            {
                // Persist paired chat_id so restarts never re-open pairing.
                {
                    let mut cfg = state.config.lock().unwrap();
                    cfg.telegram_chat_id = Some(chat_id.clone());
                }
                let chat_id_to_save = chat_id.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let path = crate::config::default_api_config_path();
                    crate::config::save_telegram_chat_id(&path, Some(&chat_id_to_save))
                })
                .await;

                let _ = send_message(
                    &TELEGRAM_SEND_CLIENT,
                    token,
                    &chat_id,
                    "Connected to Zaguán Blade! Send me commands to execute.",
                )
                .await;
                let _ = app_handle.emit(
                    "remote_control_status",
                    state.remote_control.get_status().await,
                );
                return;
            }
        }

        let _ = send_message(
            &TELEGRAM_SEND_CLIENT,
            token,
            &chat_id,
            "Pairing requires scanning the active QR code or pairing link from Zaguán Blade Settings.",
        )
        .await;
        return;
    } else if let Some(paired_id) = status.telegram_chat_id {
        if paired_id != chat_id {
            let _ = send_message(
                &TELEGRAM_SEND_CLIENT,
                token,
                &chat_id,
                "This bot is already paired with another user.",
            )
            .await;
            return;
        }
    }

    if text.trim().starts_with("/start") {
        let _ = send_message(
            &TELEGRAM_SEND_CLIENT,
            token,
            &chat_id,
            "Ready to receive commands.",
        )
        .await;
        return;
    }

    if !text.trim().is_empty() {
        let msg_id = init_telegram_interaction(&chat_id, token, &TELEGRAM_SEND_CLIENT).await;
        let tx = ensure_worker();
        let _ = tx
            .send(InteractionCmd::Start {
                token: token.to_string(),
                chat_id,
                message_id: msg_id,
            })
            .await;

        let _ = app_handle.emit("telegram_command", text);
    }
}

async fn init_telegram_interaction(chat_id: &str, token: &str, client: &Client) -> Option<i64> {
    let initial_text = "🤖 <b>Zaguán Blade is working...</b>";
    let url = format!("https://api.telegram.org/bot{}/sendMessage", token);

    let req = SendMessageReq {
        chat_id: chat_id.to_string(),
        text: initial_text,
        parse_mode: Some("HTML".to_string()),
    };

    if let Ok(resp) = client.post(&url).json(&req).send().await {
        if let Ok(send_resp) = resp.json::<SendMessageResult>().await {
            if send_resp.ok {
                return send_resp.result.map(|m| m.message_id);
            }
        }
    }
    None
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn format_tool_call(tc: &ToolCall) -> String {
    let name = escape_html(&tc.function.name);
    let args_str = &tc.function.arguments;

    let detail = if let Ok(val) = serde_json::from_str::<serde_json::Value>(args_str) {
        if let Some(cmd) = val.get("CommandLine").and_then(|v| v.as_str()) {
            format!("CommandLine: <code>{}</code>", escape_html(&truncate_chars(cmd, 80)))
        } else if let Some(path) = val.get("TargetFile").and_then(|v| v.as_str()) {
            format!("File: <code>{}</code>", escape_html(&truncate_chars(path, 80)))
        } else if let Some(path) = val.get("AbsolutePath").and_then(|v| v.as_str()) {
            format!("File: <code>{}</code>", escape_html(&truncate_chars(path, 80)))
        } else {
            escape_html(&truncate_chars(args_str, 60))
        }
    } else {
        escape_html(&truncate_chars(args_str, 60))
    };

    let status_icon = match tc.status.as_deref() {
        Some("executing") | Some("running") => "⏳",
        Some("success") | Some("completed") | Some("done") => "✅",
        Some("failed") | Some("error") => "❌",
        _ => "🔧",
    };

    let status_text = escape_html(tc.status.as_deref().unwrap_or("queued"));

    format!(
        "{} <code>{}</code> ({}) - {}",
        status_icon, name, status_text, detail
    )
}

fn render_live_html(interaction: &ActiveInteraction) -> String {
    let mut parts = Vec::new();

    if !interaction.reasoning_text.is_empty() {
        parts.push(format!(
            "🧠 <b>Thinking:</b>\n<i>{}</i>",
            escape_html(&truncate_chars(&interaction.reasoning_text, 600))
        ));
    }

    if !interaction.tool_status.is_empty() {
        let mut tools_list = String::new();
        for tool in interaction.tool_status.iter().rev().take(8).rev() {
            tools_list.push_str(&format!("• {}\n", tool));
        }
        parts.push(format!("🔧 <b>Tools:</b>\n{}", tools_list));
    }

    if !interaction.accumulated_text.is_empty() {
        // Reserve budget so escaped HTML always stays well within Telegram's 4096 limit.
        let escaped_body = escape_html(&interaction.accumulated_text);
        let budget = 2400usize;
        let body = if escaped_body.chars().count() > budget {
            let tail: String = interaction
                .accumulated_text
                .chars()
                .rev()
                .take(1800)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("…\n{}", escape_html(&tail))
        } else {
            escaped_body
        };
        parts.push(format!("💬 <b>Response:</b>\n{}", body));
    } else if parts.is_empty() {
        parts.push("🤖 <b>Zaguán Blade is working...</b>".to_string());
    }

    let html = parts.join("\n\n");
    if html.chars().count() <= MAX_TELEGRAM_CHARS {
        html
    } else {
        // Fall back to plain escaped tail to guarantee valid HTML under 4096.
        escape_html(&truncate_chars(&interaction.accumulated_text, 3500))
    }
}

async fn flush_live_edit(int: &ActiveInteraction) {
    let Some(msg_id) = int.message_id else {
        return;
    };
    let html = render_live_html(int);
    let url = format!("https://api.telegram.org/bot{}/editMessageText", int.token);
    let req = EditMessageTextReq {
        chat_id: int.chat_id.clone(),
        message_id: msg_id,
        text: &html,
        parse_mode: Some("HTML".to_string()),
    };

    if let Err(e) = TELEGRAM_SEND_CLIENT.post(&url).json(&req).send().await {
        eprintln!("[Telegram] editMessageText failed: {}", format_safe_reqwest_error(e));
    }
}

async fn flush_final_interaction(int: &ActiveInteraction) {
    flush_live_edit(int).await;

    // If the complete response exceeded the live edit preview window, send the
    // full plain-text response in safe <=4000-char follow-up messages so nothing is lost.
    if int.accumulated_text.chars().count() > 1800 {
        let chars: Vec<char> = int.accumulated_text.chars().collect();
        for chunk in chars.chunks(MAX_TELEGRAM_CHARS) {
            let chunk_str: String = chunk.iter().collect();
            if let Err(e) = send_message(&TELEGRAM_SEND_CLIENT, &int.token, &int.chat_id, &chunk_str).await {
                eprintln!("[Telegram] Follow-up sendMessage failed: {}", format_safe_reqwest_error(e));
                break;
            }
        }
    }
}

pub async fn update_telegram_text<R: tauri::Runtime>(_app_handle: &AppHandle<R>, chunk: &str) {
    if !has_active_interaction() || chunk.is_empty() {
        return;
    }
    let tx = ensure_worker();
    let _ = tx.send(InteractionCmd::Text(chunk.to_string())).await;
}

pub async fn update_telegram_reasoning<R: tauri::Runtime>(_app_handle: &AppHandle<R>, chunk: &str) {
    if !has_active_interaction() || chunk.is_empty() {
        return;
    }
    let tx = ensure_worker();
    let _ = tx.send(InteractionCmd::Reasoning(chunk.to_string())).await;
}

pub async fn update_telegram_tools<R: tauri::Runtime>(
    _app_handle: &AppHandle<R>,
    tool_calls: &[ToolCall],
) {
    if !has_active_interaction() {
        return;
    }
    let tx = ensure_worker();
    let _ = tx.send(InteractionCmd::Tools(tool_calls.to_vec())).await;
}

pub async fn complete_telegram_interaction<R: tauri::Runtime>(
    _app_handle: &AppHandle<R>,
    _msg_id: &str,
) -> bool {
    if !has_active_interaction() {
        return false;
    }
    let tx = ensure_worker();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    if tx.send(InteractionCmd::Complete(reply_tx)).await.is_err() {
        HAS_ACTIVE_INTERACTION.store(false, Ordering::Release);
        return false;
    }
    reply_rx.await.unwrap_or(false)
}

async fn send_message(
    client: &Client,
    token: &str,
    chat_id: &str,
    text: &str,
) -> Result<(), reqwest::Error> {
    let url = format!("https://api.telegram.org/bot{}/sendMessage", token);
    let req = SendMessageReq {
        chat_id: chat_id.to_string(),
        text,
        parse_mode: None,
    };
    client.post(&url).json(&req).send().await?;
    Ok(())
}

pub async fn send_to_telegram<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    text: &str,
) -> Result<(), String> {
    let state = app_handle.state::<crate::app_state::AppState>();

    if !state.remote_control.is_configured().await {
        return Ok(());
    }

    let status = state.remote_control.get_status().await;
    let chat_id = match status.telegram_chat_id {
        Some(id) => id,
        None => return Ok(()),
    };

    let token = {
        let config = state.config.lock().unwrap();
        config.telegram_bot_token.clone()
    };

    if token.is_empty() {
        return Ok(());
    }

    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(MAX_TELEGRAM_CHARS) {
        let chunk_str: String = chunk.iter().collect();
        if let Err(e) = send_message(&TELEGRAM_SEND_CLIENT, &token, &chat_id, &chunk_str).await {
            eprintln!("[Telegram] send_to_telegram failed: {}", format_safe_reqwest_error(e));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_bot_token_rejects_malformed_and_url_injection() {
        assert!(validate_bot_token("").is_err());
        assert!(validate_bot_token("not-a-token").is_err());
        assert!(validate_bot_token("12345:abc/def?x=1").is_err());
        assert!(validate_bot_token("12345:short").is_err());
        assert!(validate_bot_token("abc:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").is_err());
        assert!(validate_bot_token("1234567890:AAH_valid-token_1234567890abcdef").is_ok());
    }

    #[test]
    fn format_tool_call_escapes_html_in_name_and_status() {
        let tc = ToolCall {
            id: "1".into(),
            typ: "function".into(),
            function: crate::protocol::ToolFunction {
                name: "mcp<evil>&tool".into(),
                arguments: r#"{"CommandLine":"echo <hi>"}"#.into(),
            },
            status: Some("err<1>&2".into()),
            result: None,
        };
        let rendered = format_tool_call(&tc);
        assert!(!rendered.contains("<evil>"));
        assert!(!rendered.contains("<1>"));
        assert!(rendered.contains("mcp&lt;evil&gt;&amp;tool"));
        assert!(rendered.contains("err&lt;1&gt;&amp;2"));
    }
}
