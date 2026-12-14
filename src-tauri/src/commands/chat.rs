use crate::app_state::AppState;
use crate::conversation::ConversationHistory;
use crate::conversation_store;
use tauri::{AppHandle, Emitter, Manager, State};

const DISCONNECT_FLUSH_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

/// Tell the frontend the chat session id was minted or restored, so warmup
/// context prefetch can re-warm zcoderd under the new session key before the
/// first message of the (new/loaded/reset) conversation.
fn emit_session_id_changed(app: &AppHandle, session_id: &str) {
    let _ = app.emit(
        crate::events::event_names::SESSION_ID_CHANGED,
        session_id.to_string(),
    );
}
const SHUTDOWN_DISCONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(900);

pub(crate) async fn graceful_close_active_chat_session(state: &AppState) {
    let (close_target, was_active) = {
        let mut mgr = state.chat_manager.lock().unwrap();
        let close_target = mgr.take_ws_client_for_session_close();
        let was_active = mgr.begin_stop();
        mgr.invalidate_turn();
        mgr.abort_stream_task();
        (close_target, was_active)
    };

    {
        let mut batch_guard = state.pending_batch.lock().unwrap();
        *batch_guard = None;
    }
    {
        let mut approval_guard = state.pending_approval.lock().unwrap();
        if let Some(approval) = approval_guard.take() {
            let _ = approval.tx.send(false);
        }
    }

    let Some((ws_client, request_id, session_id)) = close_target else {
        return;
    };

    if was_active && (request_id.is_some() || session_id.is_some()) {
        if let Err(error) = ws_client
            .send_cancel_request(request_id.clone(), session_id.clone())
            .await
        {
            if !crate::blade_ws_client::BladeWsClient::is_already_closed_error(&error) {
                eprintln!(
                    "[SHUTDOWN] Failed to send cancel_request before disconnect: {}",
                    error
                );
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    match tokio::time::timeout(
        SHUTDOWN_DISCONNECT_TIMEOUT,
        ws_client.close_with_session_disconnect(session_id, DISCONNECT_FLUSH_WINDOW),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("[SHUTDOWN] Failed to send disconnect: {}", error),
        Err(_) => {
            eprintln!("[SHUTDOWN] Timed out while sending disconnect; closing without waiting")
        }
    }
}

#[tauri::command]
pub async fn list_models(
    state: State<'_, AppState>,
) -> Result<Vec<crate::models::registry::ModelInfo>, String> {
    state.wait_for_keyring_hydrated().await;
    let config = { state.config.lock().unwrap().clone() };
    Ok(crate::models::catalog::list_all_models(&config).await)
}

#[tauri::command]
pub fn get_conversation(state: State<'_, AppState>) -> Vec<crate::protocol::ChatMessage> {
    let conversation = state.conversation.lock().unwrap();
    conversation.get_messages()
}

/// Fetch a single page of messages from the active conversation.
/// Returns at most `limit` messages starting at `offset` (zero-indexed).
/// This avoids transferring the full history across the Tauri boundary.
#[tauri::command]
pub fn get_conversation_page(
    offset: usize,
    limit: usize,
    state: State<'_, AppState>,
) -> Vec<crate::protocol::ChatMessage> {
    let conversation = state.conversation.lock().unwrap();
    conversation.get_messages_page(offset, limit)
}

#[tauri::command]
pub fn get_conversation_tail(
    limit: usize,
    state: State<'_, AppState>,
) -> Vec<crate::protocol::ChatMessage> {
    let conversation = state.conversation.lock().unwrap();
    let start = conversation.len().saturating_sub(limit.min(200));
    conversation.get_messages_page(start, limit.min(200))
}

/// Return the active conversation metadata and total message count without
/// transferring any messages.
#[tauri::command]
pub fn get_conversation_metadata(
    state: State<'_, AppState>,
) -> conversation_store::ConversationMetadata {
    let conversation = state.conversation.lock().unwrap();
    conversation.metadata().clone()
}

pub(crate) async fn save_active_conversation_delta(app: &AppHandle) -> Result<Option<String>, String> {
    let app_for_task = app.clone();
    tokio::task::spawn_blocking(move || {
        let state = app_for_task.state::<AppState>();
        state.with_conversation_store(|store| {
            let (delta, saved_dirty, saved_len) = {
                let conversation = state
                    .conversation
                    .lock()
                    .map_err(|e| format!("Failed to lock conversation: {e}"))?;
                if conversation.is_empty() && conversation.dirty_from_sequence().is_none() {
                    return Ok(None);
                }
                let start = store.changed_tail_start_for_history(&conversation);
                let delta =
                    conversation_store::ConversationDelta::from_history(&conversation, start);
                (
                    delta,
                    conversation.dirty_from_sequence(),
                    conversation.absolute_len(),
                )
            };
            let id = delta.conversation_id().to_string();
            store.save_delta(delta)?;
            if let Ok(mut conversation) = state.conversation.lock() {
                if conversation.metadata.id == id
                    && conversation.dirty_from_sequence() == saved_dirty
                    && conversation.absolute_len() == saved_len
                {
                    conversation.mark_saved();
                }
            }
            Ok(Some(id))
        })
    })
    .await
    .map_err(|e| format!("save active conversation task failed: {e}"))?
}

#[tauri::command]
pub async fn truncate_conversation(
    len: Option<usize>,
    message_id: Option<String>,
    reset_session: Option<bool>,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<(), String> {
    // Stop any active native turn or ACP agent session before mutating conversation history.
    graceful_close_active_chat_session(state.inner()).await;
    crate::commands::acp::end_agent_session_unless(&app, None).await;

    let fresh_session = {
        let mut conversation = state
            .conversation
            .lock()
            .map_err(|e| format!("Failed to lock conversation: {}", e))?;

        let target_local_len = if let Some(id) = message_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            // Authoritative message_id lookup: never silently fall back to an unsafe frontend
            // index when the requested ID does not exist in backend history.
            conversation
                .messages_ref()
                .iter()
                .position(|message| message.id.as_deref() == Some(id))
                .ok_or_else(|| {
                    format!(
                        "Message '{}' was not found in the active conversation history",
                        id
                    )
                })?
        } else {
            let requested =
                len.ok_or_else(|| "A truncation position or message id is required".to_string())?;
            if requested >= conversation.storage_offset()
                && requested <= conversation.absolute_len()
            {
                requested - conversation.storage_offset()
            } else if conversation.storage_offset() == 0 && requested <= conversation.len() {
                requested
            } else {
                return Err(format!(
                    "Cannot truncate conversation to {} messages; valid range is {}..={}",
                    requested,
                    conversation.storage_offset(),
                    conversation.absolute_len()
                ));
            }
        };

        conversation.truncate(target_local_len);
        if reset_session.unwrap_or(false) {
            let fresh = crate::chat_manager::fresh_session_id();
            conversation.metadata.session_id = Some(fresh.clone());
            conversation.mark_dirty_metadata();
            Some(fresh)
        } else {
            None
        }
    };

    if let Some(fresh) = fresh_session {
        let mut mgr = state
            .chat_manager
            .lock()
            .map_err(|e| format!("Failed to lock chat manager: {}", e))?;
        mgr.session_id = Some(fresh.clone());
        mgr.planning_mode = None;
        mgr.runtime_mode = None;
        mgr.mode_source = None;
        drop(mgr);
        emit_session_id_changed(&app, &fresh);
    }

    if let Err(err) = save_active_conversation_delta(&app).await {
        eprintln!("[CHAT] Failed to persist truncated conversation: {}", err);
    }
    Ok(())
}

#[tauri::command]
pub async fn list_conversations(
    _state: State<'_, AppState>,
    app: AppHandle,
) -> Result<Vec<conversation_store::ConversationMetadata>, String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.with_conversation_store(|store| Ok(store.list_conversations()))
    })
    .await
    .map_err(|e| format!("list conversations task failed: {}", e))?
}

/// Load a bounded page ending immediately before `before`.
///
/// Passing no cursor returns the newest page. The backend reads only the
/// corresponding message files, and the page is capped by both count and
/// serialized bytes.
#[tauri::command]
pub async fn load_conversation_page(
    id: String,
    before: Option<usize>,
    limit: usize,
    app: AppHandle,
) -> Result<conversation_store::ConversationPage, String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.with_conversation_store(|store| store.load_message_page_before(&id, before, limit))
    })
    .await
    .map_err(|e| format!("load conversation page task failed: {e}"))?
}

#[tauri::command]
pub async fn load_conversation(
    id: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<conversation_store::ConversationPage, String> {
    graceful_close_active_chat_session(state.inner()).await;
    if let Err(err) = save_active_conversation_delta(&app).await {
        eprintln!("[CHAT] Failed to persist active conversation before switching: {}", err);
    }
    crate::commands::acp::end_agent_session_unless(&app, Some(&id)).await;

    let app_for_task = app.clone();
    let (metadata, page) = tokio::task::spawn_blocking(move || {
        let state = app_for_task.state::<AppState>();
        state.with_conversation_store(|store| {
            let loaded = store.load_conversation_tail(&id, 100)?;
            store.set_active(&id)?;
            Ok(loaded)
        })
    })
    .await
    .map_err(|e| format!("load conversation task failed: {}", e))??;

    let session_id_stored = metadata.session_id.clone();
    let planning_mode = metadata.planning_mode;
    let runtime_mode = metadata.runtime_mode.clone();
    let mode_source = metadata.mode_source.clone();

    // Give the UI the same bounded page used to restore the model context.
    // Copy outside the locks so opening history never needs a second disk read.
    let history =
        ConversationHistory::from_persisted_page(metadata, page.messages.clone(), page.offset);

    // Acquire chat_manager BEFORE conversation to match the global lock order
    // (chat_manager -> conversation) and prevent AB-BA deadlocks.
    let session_id = {
        let mut mgr = state.chat_manager.lock().unwrap();
        let mut conversation = state.conversation.lock().unwrap();
        *conversation = history;

        // Restore session ID to ChatManager so it can resume the session.
        // Pre-Blade-minting conversations may lack one — mint on the spot so the
        // resumed conversation still shares a session key with warmup.
        let session_id = match &session_id_stored {
            Some(session_id) => {
                eprintln!("[CHAT] Restored session ID: {}", session_id);
                session_id.clone()
            }
            None => {
                let fresh = crate::chat_manager::fresh_session_id();
                eprintln!(
                    "[CHAT] No session ID in loaded conversation; minted {}",
                    fresh
                );
                fresh
            }
        };
        mgr.session_id = Some(session_id.clone());
        mgr.planning_mode = planning_mode;
        mgr.runtime_mode = runtime_mode;
        mgr.mode_source = mode_source;
        session_id
    };
    crate::blade_event_scheduler::reset_chat_stream();
    emit_session_id_changed(&app, &session_id);

    Ok(page)
}

#[tauri::command]
pub async fn new_conversation(
    model_id: String,
    state: State<'_, AppState>,
    app: AppHandle,
) -> Result<String, String> {
    graceful_close_active_chat_session(state.inner()).await;
    crate::commands::acp::end_agent_session_unless(&app, None).await;

    let blocking_model_id = model_id.clone();
    let app_for_task = app.clone();
    let metadata = tokio::task::spawn_blocking(move || {
        let state = app_for_task.state::<AppState>();
        state.with_conversation_store(|store| {
            let delta = {
                let conversation = state.conversation.lock().unwrap();
                if conversation.is_empty() && conversation.dirty_from_sequence().is_none() {
                    None
                } else {
                    let start = store.changed_tail_start_for_history(&conversation);
                    Some(conversation_store::ConversationDelta::from_history(
                        &conversation,
                        start,
                    ))
                }
            };
            if let Some(delta) = delta {
                store.save_delta(delta)?;
            }
            store.create_new_conversation(blocking_model_id)
        })
    })
    .await
    .map_err(|e| format!("new conversation task failed: {}", e))??;

    // Mint the session id for the new conversation up front — warmup sends it
    // to zcoderd before the first message, and the first chat message reuses
    // it, so the prewarmed context bundle lands on this conversation.
    let fresh = crate::chat_manager::fresh_session_id();
    {
        let mut mgr = state.chat_manager.lock().unwrap();
        mgr.session_id = Some(fresh.clone());
        mgr.planning_mode = None;
        mgr.runtime_mode = None;
        mgr.mode_source = None;
    }
    emit_session_id_changed(&app, &fresh);

    let id = metadata.id.clone();

    let mut conversation = state.conversation.lock().unwrap();
    *conversation = ConversationHistory::from_stored(conversation_store::StoredConversation {
        metadata,
        messages: vec![],
    });
    crate::blade_event_scheduler::reset_chat_stream();

    Ok(id)
}

pub fn stop_generation(state: State<'_, AppState>, app_handle: tauri::AppHandle) -> bool {
    crate::telegram_service::cancel_telegram_interaction();
    let (stop_signal_target, stopped, stopped_generation) = {
        let mut mgr = state.chat_manager.lock().unwrap();
        let stop_signal_target = mgr.take_zaguan_stop_target();
        let stopped = mgr.begin_stop();
        let generation = mgr.turn_generation;
        if stop_signal_target.is_none() {
            // Local providers (Ollama / OpenAI-compat) and idle states abort immediately.
            mgr.abort_stream_task();
        }
        (stop_signal_target, stopped, generation)
    };

    if let Some((ws_client, request_id_hint, session_id_hint, abort_handle)) = stop_signal_target {
        let app_for_stop = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let cancel_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut request_id = request_id_hint;
            let mut session_id = session_id_hint;
            let mut sent_cancel = false;
            let mut last_error: Option<String> = None;

            while std::time::Instant::now() < cancel_deadline {
                {
                    let state = app_for_stop.state::<AppState>();
                    let mgr = state.chat_manager.lock().unwrap();
                    if mgr.turn_generation != stopped_generation {
                        break;
                    }
                }
                if request_id.is_none() {
                    request_id = ws_client.get_active_request_id().await;
                }
                if session_id.is_none() {
                    session_id = ws_client.get_session_id().await;
                }

                if request_id.is_some() || session_id.is_some() {
                    match ws_client
                        .send_cancel_request(request_id.clone(), session_id.clone())
                        .await
                    {
                        Ok(()) => {
                            sent_cancel = true;
                            break;
                        }
                        Err(error) => {
                            if crate::blade_ws_client::BladeWsClient::is_already_closed_error(
                                &error,
                            ) {
                                break;
                            }
                            last_error = Some(error);
                        }
                    }
                }

                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }

            if sent_cancel {
                tokio::time::sleep(DISCONNECT_FLUSH_WINDOW).await;
            } else if let Some(error) = last_error {
                if !crate::blade_ws_client::BladeWsClient::is_already_closed_error(&error) {
                    eprintln!("[STOP] Failed to send cancel_request to zcoderd: {}", error);
                }
            }

            // Close only the stopped transport socket without sending a server-side
            // `disconnect { session_id }` frame, so a rapid follow-up message in the
            // same conversation session cannot race with a delayed session disconnect.
            ws_client.close().await;

            if let Some(handle) = abort_handle {
                handle.abort();
            }
            let state = app_for_stop.state::<AppState>();
            let mut mgr = state.chat_manager.lock().unwrap();
            if mgr.turn_generation == stopped_generation {
                mgr.abort_stream_task();
            }
        });
    }

    // Clear any pending command batch when stopping
    let mut batch_guard = state.pending_batch.lock().unwrap();
    *batch_guard = None;

    // Signal the pending_approval oneshot so the orchestrator unblocks
    // from command approval waits (e.g. waiting for user to approve a command)
    {
        let mut approval_guard = state.pending_approval.lock().unwrap();
        if let Some(approval) = approval_guard.take() {
            eprintln!("[STOP] Signalling pending_approval oneshot to unblock orchestrator");
            let _ = approval.tx.send(false); // false = not approved, just unblocking
        }
    }

    // Flush any queued partial deltas/tool updates before emitting cancellation
    // and chat-done so late chunks cannot resurrect the stopped stream.
    crate::blade_event_scheduler::flush_now();

    // Cancel all executing commands (actively killing child processes so silent
    // commands unblock immediately) and emit events.
    let cancelled_handles: Vec<(String, std::sync::Arc<crate::terminal::ExecutingCommandHandle>)> = {
        let mut executing = state.executing_commands.lock().unwrap();
        executing.drain().collect()
    };
    for (call_id, handle) in cancelled_handles {
        handle.cancel();
        eprintln!("[STOP] Cancelled executing command: {}", call_id);

        // Emit tool-execution-completed event immediately so UI updates
        let _ = app_handle.emit(
            "tool-execution-completed",
            crate::events::ToolExecutionCompletedPayload {
                tool_name: "run_command".to_string(),
                tool_call_id: call_id.clone(),
                success: false,
                skipped: true, // Cancelled commands are treated as skipped
            },
        );
    }

    crate::blade_event_scheduler::reset_chat_stream();

    // Emit chat-done so the frontend resets loading state immediately
    // The orchestrator loop will also see streaming=false + rx=None and break
    let _ = app_handle.emit(
        crate::events::event_names::CHAT_DONE,
        crate::events::ChatDonePayload {
            finish_reason: "stop".to_string(),
        },
    );

    let app_for_save = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = save_active_conversation_delta(&app_for_save).await {
            eprintln!("[CHAT] Failed to persist conversation on stop_generation: {}", err);
        }
    });

    stopped
}

#[tauri::command]
pub async fn set_selected_model(
    model_id: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    state.wait_for_keyring_hydrated().await;
    if model_id.is_empty() {
        *state.selected_model.lock().unwrap() = None;
        return Ok(());
    }
    let config = state.config.lock().unwrap().clone();
    let models = crate::models::catalog::list_all_models(&config).await;
    let model = crate::models::catalog::resolve_model(&models, &model_id)?;
    *state.selected_model.lock().unwrap() =
        Some(crate::providers::ModelSelection::from_model(model));
    Ok(())
}

/// Returns whether the backend is currently streaming a response.
/// Used by the frontend to restore `loading` state after a UI reload.
#[tauri::command]
pub fn get_chat_status(state: State<'_, AppState>) -> bool {
    let mgr = state.chat_manager.lock().unwrap();
    mgr.streaming || mgr.rx.is_some()
}

#[tauri::command]
pub async fn is_local_model_active(state: State<'_, AppState>) -> Result<bool, String> {
    Ok(state.is_local_model_active().await)
}
