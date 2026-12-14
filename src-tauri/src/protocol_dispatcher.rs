use crate::app_state::AppState;
use crate::blade_event_scheduler;
use crate::blade_protocol::{self, BladeError, BladeIntent, SystemEvent, Version};
use crate::chat_orchestrator::handle_send_message;
use crate::commands::{chat, files, tools};
use crate::core_state::TabInfo;
use std::collections::HashSet;
use std::sync::atomic::Ordering;
use tauri::{Emitter, Manager, State};
use tokio::fs;

fn emit_blade_event(
    window: &tauri::Window,
    causality_id: Option<String>,
    event: blade_protocol::BladeEvent,
) {
    blade_event_scheduler::emit_blade_event(window.app_handle(), causality_id, event);
}

fn emit_system_event(window: &tauri::Window, intent_id: uuid::Uuid, event: SystemEvent) {
    emit_blade_event(
        window,
        Some(intent_id.to_string()),
        blade_protocol::BladeEvent::System(event),
    );
}

fn dedupe_non_empty_paths(paths: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut deduped = Vec::new();
    let mut seen = HashSet::new();

    for path in paths {
        if path.trim().is_empty() {
            continue;
        }
        if seen.insert(path.clone()) {
            deduped.push(path);
        }
    }

    deduped
}

fn open_file_paths_from_tabs(tabs: &[TabInfo]) -> Vec<String> {
    dedupe_non_empty_paths(tabs.iter().filter_map(|tab| tab.path.clone()))
}

fn sync_open_files_from_tabs(state: &AppState) {
    let open_files = {
        let tabs = state.tabs.lock().unwrap();
        open_file_paths_from_tabs(&tabs)
    };
    *state.open_files.lock().unwrap() = open_files;
}

fn hydrate_loaded_conversation(
    state: &AppState,
    window: &tauri::Window,
    intent_id: uuid::Uuid,
    conversation_id: String,
    stored_local: Option<crate::conversation_store::StoredConversation>,
    full_conversation: blade_protocol::FullConversation,
) {
    eprintln!(
        "[History] Loaded {} messages for session {}",
        full_conversation.messages.len(),
        full_conversation.session_id
    );

    // Acquire chat_manager BEFORE conversation to match the global lock order
    // (chat_manager -> conversation) and prevent AB-BA deadlocks.
    let session_id = {
        let mut mgr = state.chat_manager.lock().unwrap();
        let mut conversation = state.conversation.lock().unwrap();
        if let Some(stored) = stored_local {
            let session_id = stored
                .metadata
                .session_id
                .clone()
                .unwrap_or_else(|| full_conversation.session_id.clone());
            let planning_mode = stored.metadata.planning_mode;
            let runtime_mode = stored.metadata.runtime_mode.clone();
            let mode_source = stored.metadata.mode_source.clone();
            *conversation = crate::conversation::ConversationHistory::from_stored(stored);
            conversation.metadata.session_id = Some(session_id.clone());
            mgr.session_id = Some(session_id.clone());
            mgr.planning_mode = planning_mode;
            mgr.runtime_mode = runtime_mode;
            mgr.mode_source = mode_source;
            session_id
        } else {
            conversation.clear();
            conversation.metadata.id = conversation_id;
            conversation.metadata.session_id = Some(full_conversation.session_id.clone());
            conversation.metadata.title = full_conversation.title.clone();

            for msg in &full_conversation.messages {
                let role = match msg.role.as_str() {
                    "user" => crate::protocol::ChatRole::User,
                    "assistant" => crate::protocol::ChatRole::Assistant,
                    "system" => crate::protocol::ChatRole::System,
                    "tool" => crate::protocol::ChatRole::Tool,
                    _ => crate::protocol::ChatRole::User,
                };

                let mut chat_msg = crate::protocol::ChatMessage::new(role, msg.content.clone());
                if let Some(ref tc_val) = msg.tool_calls {
                    if let Ok(tool_calls) =
                        serde_json::from_value::<Vec<crate::protocol::ToolCall>>(tc_val.clone())
                    {
                        chat_msg.tool_calls = Some(tool_calls);
                    }
                }
                chat_msg.tool_call_id = msg.tool_call_id.clone();
                conversation.push(chat_msg);
            }
            conversation.mark_saved();
            mgr.session_id = Some(full_conversation.session_id.clone());
            mgr.planning_mode = None;
            mgr.runtime_mode = None;
            mgr.mode_source = None;
            full_conversation.session_id.clone()
        }
    };

    crate::blade_event_scheduler::reset_chat_stream();
    let _ = window.app_handle().emit(
        crate::events::event_names::SESSION_ID_CHANGED,
        session_id,
    );

    emit_blade_event(
        window,
        Some(intent_id.to_string()),
        blade_protocol::BladeEvent::History(blade_protocol::HistoryEvent::ConversationLoaded(
            Box::new(full_conversation),
        )),
    );
}

#[cfg(test)]
mod tests {
    use super::open_file_paths_from_tabs;
    use crate::core_state::{TabInfo, TabType};

    fn file_tab(id: &str, path: Option<&str>) -> TabInfo {
        TabInfo {
            id: id.to_string(),
            title: id.to_string(),
            tab_type: TabType::File,
            path: path.map(str::to_string),
            is_dirty: false,
        }
    }

    #[test]
    fn open_file_paths_from_tabs_keeps_all_unique_file_paths_in_tab_order() {
        let tabs = vec![
            file_tab("one", Some("src/main.rs")),
            file_tab("two", Some("src/lib.rs")),
            file_tab("duplicate", Some("src/main.rs")),
            file_tab("empty", Some("")),
            file_tab("scratch", None),
        ];

        assert_eq!(
            open_file_paths_from_tabs(&tabs),
            vec!["src/main.rs".to_string(), "src/lib.rs".to_string()]
        );
    }
}

#[tauri::command]
pub async fn dispatch(
    envelope: blade_protocol::BladeEnvelope<blade_protocol::BladeIntentEnvelope>,
    window: tauri::Window,
    app_handle: tauri::AppHandle,
    state: State<'_, AppState>,
    _terminal_manager: State<'_, crate::terminal::TerminalManager>,
) -> Result<(), blade_protocol::BladeError> {
    // 1. Version Check (v1.1: semantic versioning)
    if !Version::CURRENT.is_compatible(&envelope.version) {
        let error = BladeError::VersionMismatch {
            expected: Version::CURRENT,
            received: envelope.version,
        };

        let system_event = SystemEvent::IntentFailed {
            intent_id: envelope.message.id,
            error: error.clone(),
        };

        emit_system_event(&window, envelope.message.id, system_event);
        return Err(error);
    }

    let intent_id = envelope.message.id;
    let intent = envelope.message.intent;

    // 2. Emit ProtocolVersion on first dispatch
    if !state.protocol_version_emitted.swap(true, Ordering::SeqCst) {
        let protocol_version_event = SystemEvent::ProtocolVersion {
            supported: vec![Version::CURRENT],
            current: Version::CURRENT,
        };
        blade_event_scheduler::emit_blade_event(
            window.app_handle(),
            None,
            blade_protocol::BladeEvent::System(protocol_version_event),
        );
    }

    // 4. Ack (Process Started)
    emit_system_event(
        &window,
        intent_id,
        SystemEvent::ProcessStarted { intent_id },
    );

    // 3. Route Intent
    match intent {
        BladeIntent::Chat(chat_intent) => {
            match chat_intent {
                blade_protocol::ChatIntent::SendMessage {
                    content,
                    model,
                    message_id,
                    images,
                    context,
                    mentions,
                    resources,
                    mode,
                } => {
                    // Extract context if available
                    let (
                        active_file,
                        open_files,
                        cursor_line,
                        cursor_column,
                        selection_start,
                        selection_end,
                        diagnostics,
                        active_buffer_content,
                    ) = if let Some(ctx) = context {
                        (
                            ctx.active_file,
                            Some(ctx.open_files),
                            ctx.cursor_line.map(|l| l as usize),
                            ctx.cursor_column.map(|c| c as usize),
                            ctx.selection_start.map(|l| l as usize),
                            ctx.selection_end.map(|l| l as usize),
                            Some(ctx.diagnostics),
                            ctx.active_buffer_content,
                        )
                    } else {
                        let state_af = state.active_file.lock().unwrap().clone();
                        (state_af, None, None, None, None, None, None, None)
                    };

                    handle_send_message(
                        content,
                        message_id,
                        images,
                        Some(model),
                        active_file,
                        open_files,
                        cursor_line,
                        cursor_column,
                        selection_start,
                        selection_end,
                        diagnostics,
                        active_buffer_content,
                        mentions,
                        resources,
                        mode,
                        window.clone(),
                        state.clone(),
                        app_handle.clone(),
                    )
                    .await
                    .map_err(|e| blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e,
                    })
                }
                blade_protocol::ChatIntent::StopGeneration {} => {
                    chat::stop_generation(state.clone(), app_handle.clone());
                    Ok(())
                }
                blade_protocol::ChatIntent::ClearHistory {} => {
                    chat::graceful_close_active_chat_session(state.inner()).await;
                    crate::commands::acp::end_agent_session_unless(&app_handle, None).await;
                    let fresh_session = crate::chat_manager::fresh_session_id();
                    let cleared_conversation_id = {
                        let mut manager = state.chat_manager.lock().map_err(|_| {
                            blade_protocol::BladeError::Internal {
                                trace_id: intent_id.to_string(),
                                message: "chat state unavailable".into(),
                            }
                        })?;
                        let mut conversation = state.conversation.lock().map_err(|e| {
                            blade_protocol::BladeError::Internal {
                                trace_id: intent_id.to_string(),
                                message: format!("Failed to lock conversation state: {}", e),
                            }
                        })?;
                        let conv_id = conversation.metadata.id.clone();
                        conversation.clear();
                        if let Some(execution) = conversation.metadata.execution.as_mut() {
                            execution.external_session_id = None;
                        }
                        conversation.metadata.session_id = Some(fresh_session.clone());
                        manager.session_id = Some(fresh_session.clone());
                        manager.planning_mode = None;
                        manager.runtime_mode = None;
                        manager.mode_source = None;
                        conv_id
                    };
                    if let Ok(conv_uuid) = uuid::Uuid::parse_str(&cleared_conversation_id) {
                        state.integrations.delete_conversation_artifacts(None, conv_uuid);
                    }
                    if let Err(err) = chat::save_active_conversation_delta(&app_handle).await {
                        eprintln!("[CHAT] Failed to persist cleared conversation: {}", err);
                    }
                    crate::blade_event_scheduler::reset_chat_stream();
                    let _ = app_handle.emit(
                        crate::events::event_names::SESSION_ID_CHANGED,
                        fresh_session,
                    );
                    emit_blade_event(
                        &window,
                        Some(intent_id.to_string()),
                        blade_protocol::BladeEvent::Chat(blade_protocol::ChatEvent::ChatState {
                            messages: Vec::new(),
                        }),
                    );
                    Ok(())
                }
                blade_protocol::ChatIntent::NewConversation { model } => {
                    chat::new_conversation(model, state.clone(), app_handle.clone())
                        .await
                        .map(|_| ())
                        .map_err(|e| blade_protocol::BladeError::Internal {
                            trace_id: intent_id.to_string(),
                            message: e,
                        })
                }
                blade_protocol::ChatIntent::SetSelectedModel { model } => {
                    chat::set_selected_model(model, state.clone())
                        .await
                        .map_err(|e| blade_protocol::BladeError::Internal {
                            trace_id: intent_id.to_string(),
                            message: e,
                        })
                }
            }
        }
        BladeIntent::File(file_intent) => match file_intent {
            blade_protocol::FileIntent::Read { path } => {
                let requested_path = std::path::PathBuf::from(&path);
                let resolved_path =
                    files::resolve_path_under_workspace_async(&state, requested_path)
                        .await
                        .map_err(|e| BladeError::ResourceNotFound {
                            id: path.clone() + " (" + &e + ")",
                        })?;

                match fs::read_to_string(&resolved_path).await {
                    Ok(content) => {
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Content {
                                path,
                                data: content,
                            }),
                        );
                        Ok(())
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Content {
                                path,
                                data: String::new(),
                            }),
                        );
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::ResourceNotFound {
                        id: path + " (" + &e.to_string() + ")",
                    }),
                }
            }
            blade_protocol::FileIntent::Write { path, content } => {
                let requested_path = std::path::PathBuf::from(&path);
                let resolved_path =
                    files::resolve_path_under_workspace_async(&state, requested_path)
                        .await
                        .map_err(|e| blade_protocol::BladeError::Internal {
                            trace_id: intent_id.to_string(),
                            message: e,
                        })?;

                match fs::write(&resolved_path, &content).await {
                    Ok(_) => {
                        let sync_app = app_handle.clone();
                        let sync_path = resolved_path.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::file_state_sync::sync_after_write(
                                &sync_app,
                                &sync_path,
                                &content,
                            );
                        })
                        .await;
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Written {
                                path,
                            }),
                        );
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e.to_string(),
                    }),
                }
            }
            blade_protocol::FileIntent::List { path } => {
                let blocking_app_handle = app_handle.clone();
                let blocking_path = path.clone();
                match tokio::task::spawn_blocking(move || {
                    let state = blocking_app_handle.state::<AppState>();
                    files::list_files_logic(blocking_path, &state)
                })
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: format!("directory listing task failed: {}", e),
                })? {
                    Ok(entries) => {
                        let protocol_entries = entries
                            .into_iter()
                            .map(|e| blade_protocol::FileEntry {
                                name: e.name,
                                path: e.path,
                                is_dir: e.is_dir,
                                children: None,
                            })
                            .collect();

                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Listing {
                                path,
                                entries: protocol_entries,
                            }),
                        );
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e,
                    }),
                }
            }
            blade_protocol::FileIntent::Create { path, is_dir } => {
                let resolved_path = files::resolve_path_under_workspace_async(
                    &state,
                    std::path::PathBuf::from(&path),
                )
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: e,
                })?;

                let result = if is_dir {
                    tokio::fs::create_dir_all(&resolved_path)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    if let Some(parent) = resolved_path.parent() {
                        if let Err(e) = tokio::fs::create_dir_all(parent).await {
                            return Err(blade_protocol::BladeError::Internal {
                                trace_id: intent_id.to_string(),
                                message: format!("Failed to create parent directories: {}", e),
                            });
                        }
                    }
                    tokio::fs::File::create(&resolved_path)
                        .await
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                };

                match result {
                    Ok(_) => {
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Created {
                                path: path.clone(),
                                is_dir,
                            }),
                        );
                        blade_event_scheduler::queue_refresh_explorer(window.app_handle());
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: format!("{:?}", e),
                    }),
                }
            }
            blade_protocol::FileIntent::Delete { path } => {
                let (canonical_root, resolved_path) =
                    files::resolve_link_entry_under_workspace_async(
                        &state,
                        std::path::PathBuf::from(&path),
                    )
                    .await
                    .map_err(|e| blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e,
                    })?;

                if resolved_path == canonical_root {
                    return Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: "Refusing to delete the workspace root directory".to_string(),
                    });
                }

                // Use symlink_metadata so directory symlinks are unlinked rather than
                // recursively traversed via remove_dir_all.
                let meta = tokio::fs::symlink_metadata(&resolved_path)
                    .await
                    .map_err(|e| blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e.to_string(),
                    })?;

                let result = if meta.file_type().is_dir() {
                    tokio::fs::remove_dir_all(&resolved_path)
                        .await
                        .map_err(|e| e.to_string())
                } else {
                    tokio::fs::remove_file(&resolved_path)
                        .await
                        .map_err(|e| e.to_string())
                };

                match result {
                    Ok(_) => {
                        let sync_app = app_handle.clone();
                        let sync_path = resolved_path.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            crate::file_state_sync::sync_after_delete(&sync_app, &sync_path);
                        })
                        .await;
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Deleted {
                                path: path.clone(),
                            }),
                        );
                        blade_event_scheduler::queue_refresh_explorer(window.app_handle());
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: format!("{:?}", e),
                    }),
                }
            }
            blade_protocol::FileIntent::Rename { old_path, new_path } => {
                let (canonical_root, resolved_old) =
                    files::resolve_link_entry_under_workspace_async(
                        &state,
                        std::path::PathBuf::from(&old_path),
                    )
                    .await
                    .map_err(|e| blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e,
                    })?;
                if resolved_old == canonical_root {
                    return Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: "Refusing to rename the workspace root directory".to_string(),
                    });
                }
                let resolved_new = files::resolve_path_under_workspace_async(
                    &state,
                    std::path::PathBuf::from(&new_path),
                )
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: e,
                })?;
                if resolved_new == canonical_root {
                    return Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: "Refusing to overwrite the workspace root directory".to_string(),
                    });
                }

                match tokio::fs::rename(&resolved_old, &resolved_new).await {
                    Ok(_) => {
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::File(blade_protocol::FileEvent::Renamed {
                                old_path: old_path.clone(),
                                new_path: new_path.clone(),
                            }),
                        );
                        blade_event_scheduler::queue_refresh_explorer(window.app_handle());
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: format!("{:?}", e),
                    }),
                }
            }
        },
        BladeIntent::Editor(editor_intent) => {
            // Check if backend authority is enabled
            let backend_authority = state.feature_flags.editor_backend_authority();

            match editor_intent {
                blade_protocol::EditorIntent::OpenFile { path } => {
                    if backend_authority {
                        // Update backend state
                        {
                            let mut active = state.active_file.lock().unwrap();
                            *active = Some(path.clone());
                        }
                        {
                            let mut open = state.open_files.lock().unwrap();
                            if !open.contains(&path) {
                                open.push(path.clone());
                            }
                        }

                        // Emit FileOpened event
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::FileOpened { path },
                            ),
                        );
                    } else {
                        // Legacy: just log, frontend handles state
                        println!("[Editor] OpenFile (frontend authority): {}", path);
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::CloseFile { path } => {
                    if backend_authority {
                        {
                            let mut open = state.open_files.lock().unwrap();
                            open.retain(|p| p != &path);
                        }
                        // If closing the active file, clear it
                        {
                            let mut active = state.active_file.lock().unwrap();
                            if active.as_ref() == Some(&path) {
                                *active = None;
                            }
                        }

                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::FileClosed { path },
                            ),
                        );
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::SetActiveFile { path } => {
                    {
                        let mut active = state.active_file.lock().unwrap();
                        *active = path.clone();
                    }

                    if backend_authority {
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::ActiveFileChanged { path },
                            ),
                        );
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::SetOpenFiles { paths } => {
                    *state.open_files.lock().unwrap() = dedupe_non_empty_paths(paths);
                    Ok(())
                }
                blade_protocol::EditorIntent::SyncDocument {
                    path,
                    content,
                    version,
                } => {
                    // Capture workspace ownership before scheduling work. Editor
                    // synchronization must not create the symbol database.
                    let documents = state.document_service();
                    let blocking_app_handle = app_handle.clone();
                    let sync_path = path.clone();
                    let sync_content = content.clone();
                    match tokio::task::spawn_blocking(move || {
                        let documents = documents?;
                        let version = i32::try_from(version).map_err(|_| {
                            "Document version exceeds the supported range".to_string()
                        })?;
                        documents
                            .sync(&sync_path, Some(version), &sync_content)
                            .map_err(|error| error.to_string())?;
                        let state = blocking_app_handle.state::<AppState>();
                        if let Some(service) = state.language_service_for_documents(&documents)? {
                            service
                                .sync_document_overlay(&sync_path)
                                .map_err(|error| error.to_string())?;
                        }
                        Ok::<(), String>(())
                    })
                    .await
                    {
                        Ok(Err(error)) => {
                            eprintln!(
                                "[Editor] Live document sync skipped for {}: {}",
                                path, error
                            );
                        }
                        Err(error) => {
                            eprintln!(
                                "[Editor] Live document sync task failed for {}: {}",
                                path, error
                            );
                        }
                        Ok(Ok(())) => {}
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::CloseDocument { path } => {
                    let documents = state.document_service();
                    let blocking_app_handle = app_handle.clone();
                    let close_path = path.clone();
                    match tokio::task::spawn_blocking(move || {
                        let documents = documents?;
                        documents
                            .close(&close_path)
                            .map_err(|error| error.to_string())?;
                        let state = blocking_app_handle.state::<AppState>();
                        if let Some(service) = state.language_service_for_documents(&documents)? {
                            service
                                .retire_closed_overlay(&close_path)
                                .map_err(|error| error.to_string())?;
                        }
                        Ok::<(), String>(())
                    })
                    .await
                    {
                        Ok(Err(error)) => {
                            eprintln!("[Editor] Failed to close live document {}: {}", path, error);
                        }
                        Err(error) => {
                            eprintln!(
                                "[Editor] Live document close task failed for {}: {}",
                                path, error
                            );
                        }
                        Ok(Ok(())) => {}
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::UpdateCursor { line, column } => {
                    // Always update backend state for AI context (regardless of authority mode)
                    {
                        let mut cursor_line = state.cursor_line.lock().unwrap();
                        let mut cursor_col = state.cursor_column.lock().unwrap();
                        *cursor_line = Some(line as usize);
                        *cursor_col = Some(column as usize);
                    }
                    // No event emission for cursor - too frequent, would cause noise
                    Ok(())
                }
                blade_protocol::EditorIntent::UpdateSelection { start, end } => {
                    // Always update backend state for AI context
                    {
                        let mut sel_start = state.selection_start_line.lock().unwrap();
                        let mut sel_end = state.selection_end_line.lock().unwrap();
                        *sel_start = Some(start as usize);
                        *sel_end = Some(end as usize);
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::GetState {} => {
                    // Return current editor state snapshot
                    let snapshot = {
                        let active = state.active_file.lock().unwrap();
                        let open = state.open_files.lock().unwrap();
                        let cursor_line = state.cursor_line.lock().unwrap();
                        let cursor_col = state.cursor_column.lock().unwrap();
                        let sel_start = state.selection_start_line.lock().unwrap();
                        let sel_end = state.selection_end_line.lock().unwrap();

                        blade_protocol::EditorEvent::StateSnapshot {
                            active_file: active.clone(),
                            open_files: open.clone(),
                            cursor_line: cursor_line.map(|l| l as u32),
                            cursor_column: cursor_col.map(|c| c as u32),
                            selection_start: sel_start.map(|l| l as u32),
                            selection_end: sel_end.map(|l| l as u32),
                        }
                    };

                    emit_blade_event(
                        &window,
                        Some(intent_id.to_string()),
                        blade_protocol::BladeEvent::Editor(snapshot),
                    );
                    Ok(())
                }
                // Tab management (headless)
                blade_protocol::EditorIntent::OpenTab {
                    id,
                    title,
                    path,
                    tab_type,
                    content,
                    suggested_name,
                } => {
                    let tabs_authority = state.feature_flags.tabs_backend_authority();

                    if tabs_authority {
                        let tab_info = crate::core_state::TabInfo {
                            id: id.clone(),
                            title,
                            path: path.clone(),
                            is_dirty: false,
                            tab_type: match tab_type.as_deref() {
                                Some("ephemeral") => crate::core_state::TabType::Ephemeral {
                                    content: content.unwrap_or_default(),
                                    suggested_name: suggested_name.unwrap_or_default(),
                                },
                                _ => crate::core_state::TabType::File,
                            },
                        };

                        {
                            let mut tabs = state.tabs.lock().unwrap();
                            // Remove existing tab with same ID if present
                            tabs.retain(|t| t.id != id);
                            tabs.push(tab_info.clone());
                        }
                        {
                            let mut active = state.active_tab_id.lock().unwrap();
                            *active = Some(id.clone());
                        }
                        // Also update active_file if it's a file tab
                        if let Some(ref p) = path {
                            let mut active_file = state.active_file.lock().unwrap();
                            *active_file = Some(p.clone());
                        }
                        sync_open_files_from_tabs(&state);

                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::TabOpened { tab: tab_info },
                            ),
                        );
                    } else {
                        println!("[Editor] OpenTab (frontend authority): {}", id);
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::CloseTab { tab_id } => {
                    let tabs_authority = state.feature_flags.tabs_backend_authority();

                    if tabs_authority {
                        {
                            let mut tabs = state.tabs.lock().unwrap();
                            tabs.retain(|t| t.id != tab_id);
                        }
                        sync_open_files_from_tabs(&state);
                        {
                            let mut active = state.active_tab_id.lock().unwrap();
                            if active.as_ref() == Some(&tab_id) {
                                *active = None;
                            }
                        }

                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::TabClosed { tab_id },
                            ),
                        );
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::SetActiveTab { tab_id } => {
                    let tabs_authority = state.feature_flags.tabs_backend_authority();

                    if tabs_authority {
                        // Get the path of the tab being activated (if it's a file tab)
                        let tab_path = {
                            let tabs = state.tabs.lock().unwrap();
                            tab_id.as_ref().and_then(|id| {
                                tabs.iter()
                                    .find(|t| &t.id == id)
                                    .and_then(|t| t.path.clone())
                            })
                        };

                        {
                            let mut active = state.active_tab_id.lock().unwrap();
                            *active = tab_id.clone();
                        }
                        // Also update active_file
                        {
                            let mut active_file = state.active_file.lock().unwrap();
                            *active_file = tab_path;
                        }

                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::ActiveTabChanged { tab_id },
                            ),
                        );
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::ReorderTabs { tab_ids } => {
                    let tabs_authority = state.feature_flags.tabs_backend_authority();

                    if tabs_authority {
                        {
                            let mut tabs = state.tabs.lock().unwrap();
                            // Reorder tabs according to the provided order
                            let mut reordered = Vec::with_capacity(tab_ids.len());
                            for id in &tab_ids {
                                if let Some(tab) = tabs.iter().find(|t| &t.id == id).cloned() {
                                    reordered.push(tab);
                                }
                            }
                            *tabs = reordered;
                        }
                        sync_open_files_from_tabs(&state);

                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::Editor(
                                blade_protocol::EditorEvent::TabsReordered { tab_ids },
                            ),
                        );
                    }
                    Ok(())
                }
                blade_protocol::EditorIntent::GetTabState {} => {
                    let snapshot = {
                        let tabs = state.tabs.lock().unwrap();
                        let active = state.active_tab_id.lock().unwrap();

                        blade_protocol::EditorEvent::TabStateSnapshot {
                            tabs: tabs.clone(),
                            active_tab_id: active.clone(),
                        }
                    };

                    emit_blade_event(
                        &window,
                        Some(intent_id.to_string()),
                        blade_protocol::BladeEvent::Editor(snapshot),
                    );
                    Ok(())
                }
            }
        }
        BladeIntent::Workflow(workflow_intent) => match workflow_intent {
            blade_protocol::WorkflowIntent::ApproveTool { approved } => {
                tools::approve_tool_decision(
                    if approved {
                        "approve_once".to_string()
                    } else {
                        "reject".to_string()
                    },
                    app_handle.clone(),
                )
                .await;
                Ok(())
            }
            blade_protocol::WorkflowIntent::ApproveToolDecision { decision } => {
                tools::approve_tool_decision(decision, app_handle.clone()).await;
                Ok(())
            }
        },
        BladeIntent::Terminal(terminal_intent) => match terminal_intent {
            blade_protocol::TerminalIntent::Spawn {
                id,
                command,
                cwd,
                owner,
                interactive,
            } => {
                let blocking_app_handle = app_handle.clone();
                let missing_command_for_non_interactive = !interactive && command.is_none();
                tokio::task::spawn_blocking(move || {
                    if interactive {
                        let terminal_app_handle = blocking_app_handle.clone();
                        let terminal_manager =
                            blocking_app_handle.state::<crate::terminal::TerminalManager>();
                        crate::terminal::create_terminal(
                            id,
                            cwd,
                            command,
                            owner,
                            terminal_app_handle,
                            terminal_manager,
                        )
                    } else {
                        match command {
                            Some(cmd) => {
                                let terminal_app_handle = blocking_app_handle.clone();
                                let state = blocking_app_handle.state::<AppState>();
                                crate::terminal::execute_command_in_terminal(
                                    id,
                                    cmd,
                                    cwd,
                                    terminal_app_handle,
                                    state,
                                )
                            }
                            None => Err("Command required for non-interactive spawn".to_string()),
                        }
                    }
                })
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: format!("terminal spawn task failed: {}", e),
                })?
                .map_err(|e| {
                    if missing_command_for_non_interactive {
                        blade_protocol::BladeError::ValidationError {
                            field: "command".into(),
                            message: e,
                        }
                    } else {
                        blade_protocol::BladeError::Internal {
                            trace_id: intent_id.to_string(),
                            message: e,
                        }
                    }
                })
            }
            blade_protocol::TerminalIntent::Input { id, data, hidden } => {
                let blocking_app = app_handle.clone();
                tokio::task::spawn_blocking(move || {
                    let manager = blocking_app.state::<crate::terminal::TerminalManager>();
                    manager.write_input(id, data, hidden)
                })
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: format!("terminal input task failed: {}", e),
                })?
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: e,
                })
            }
            blade_protocol::TerminalIntent::Resize { id, rows, cols } => {
                let blocking_app = app_handle.clone();
                tokio::task::spawn_blocking(move || {
                    let manager = blocking_app.state::<crate::terminal::TerminalManager>();
                    manager.resize_pty(id, rows, cols)
                })
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: format!("terminal resize task failed: {}", e),
                })?
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: e,
                })
            }
            blade_protocol::TerminalIntent::Kill { id } => {
                let blocking_app = app_handle.clone();
                tokio::task::spawn_blocking(move || {
                    let manager = blocking_app.state::<crate::terminal::TerminalManager>();
                    manager.kill_pty(id)
                })
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: format!("terminal kill task failed: {}", e),
                })?
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: e,
                })
            }
        },
        BladeIntent::History(history_intent) => match history_intent {
            blade_protocol::HistoryIntent::ListConversations { project_id } => {
                println!("[History] ListConversations: project={}", project_id);

                let is_local = state.is_local_model_active().await;
                let conversations_result = if is_local {
                    let blocking_app_handle = app_handle.clone();
                    let project_id_for_list = project_id.clone();
                    tokio::task::spawn_blocking(move || {
                        let state = blocking_app_handle.state::<AppState>();
                        let conversations =
                            state.with_conversation_store(|store| Ok(store.list_conversations()))?;
                        Ok::<Vec<blade_protocol::ConversationSummary>, String>(
                            conversations
                                .into_iter()
                                .map(|c| blade_protocol::ConversationSummary {
                                    id: c.id,
                                    project_id: project_id_for_list.clone(),
                                    title: c.title,
                                    created_at: c.created_at.to_rfc3339(),
                                    last_active_at: c.updated_at.to_rfc3339(),
                                    message_count: c.message_count as u32,
                                    preview: String::new(),
                                })
                                .collect(),
                        )
                    })
                    .await
                    .map_err(|e| format!("list conversations task failed: {}", e))
                    .and_then(|res| res)
                } else {
                    let ws_manager = state.ws_connection.clone();
                    ws_manager.request_history_list(project_id).await
                };

                match conversations_result {
                    Ok(conversations) => {
                        emit_blade_event(
                            &window,
                            Some(intent_id.to_string()),
                            blade_protocol::BladeEvent::History(
                                blade_protocol::HistoryEvent::ConversationList { conversations },
                            ),
                        );
                        Ok(())
                    }
                    Err(e) => {
                        let error = blade_protocol::BladeError::Internal {
                            trace_id: intent_id.to_string(),
                            message: e,
                        };
                        emit_system_event(
                            &window,
                            intent_id,
                            blade_protocol::SystemEvent::IntentFailed {
                                intent_id,
                                error: error.clone(),
                            },
                        );
                        Err(error)
                    }
                }
            }
            blade_protocol::HistoryIntent::LoadConversation { session_id } => {
                println!("[History] LoadConversation: session={}", session_id);

                let is_local = state.is_local_model_active().await;
                chat::graceful_close_active_chat_session(state.inner()).await;
                crate::commands::acp::end_agent_session_unless(
                    &app_handle,
                    if is_local { Some(&session_id) } else { None },
                )
                .await;
                if let Err(err) = chat::save_active_conversation_delta(&app_handle).await {
                    eprintln!("[History] Failed to save active conversation before load: {}", err);
                }

                let loaded = if is_local {
                    let blocking_app_handle = app_handle.clone();
                    let session_id_for_load = session_id.clone();
                    tokio::task::spawn_blocking(move || {
                        let state = blocking_app_handle.state::<AppState>();
                        let stored = state.with_conversation_store(|store| {
                            let loaded = store.load_conversation(&session_id_for_load)?;
                            store.set_active(&session_id_for_load)?;
                            Ok(loaded)
                        })?;
                        let messages = stored
                            .messages
                            .iter()
                            .map(|m| blade_protocol::HistoryMessage {
                                role: m.role.clone(),
                                content: m.content.clone(),
                                tool_calls: m
                                    .tool_calls
                                    .as_ref()
                                    .and_then(|tc| serde_json::to_value(tc).ok()),
                                tool_call_id: m.tool_call_id.clone(),
                                created_at: stored.metadata.updated_at.to_rfc3339(),
                            })
                            .collect();

                        let ws_path = state.workspace_root();
                        let project_id = ws_path
                            .as_deref()
                            .and_then(|p| crate::project::get_or_create_project_id(p).ok())
                            .unwrap_or_else(|| "unknown".to_string());

                        let full_conversation = blade_protocol::FullConversation {
                            session_id: stored
                                .metadata
                                .session_id
                                .clone()
                                .unwrap_or(session_id_for_load),
                            project_id,
                            title: stored.metadata.title.clone(),
                            created_at: stored.metadata.created_at.to_rfc3339(),
                            last_active_at: stored.metadata.updated_at.to_rfc3339(),
                            message_count: stored.metadata.message_count as u32,
                            messages,
                        };
                        let conv_id = stored.metadata.id.clone();
                        Ok::<(String, Option<crate::conversation_store::StoredConversation>, blade_protocol::FullConversation), String>((
                            conv_id,
                            Some(stored),
                            full_conversation,
                        ))
                    })
                    .await
                    .map_err(|e| format!("load conversation task failed: {}", e))
                    .and_then(|res| res)
                } else {
                    let ws_manager = state.ws_connection.clone();
                    ws_manager
                        .request_history_detail(session_id)
                        .await
                        .map(|full| (uuid::Uuid::new_v4().to_string(), None, full))
                };

                match loaded {
                    Ok((conversation_id, stored_local, full_conversation)) => {
                        hydrate_loaded_conversation(
                            &state,
                            &window,
                            intent_id,
                            conversation_id,
                            stored_local,
                            full_conversation,
                        );
                        Ok(())
                    }
                    Err(e) => Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: e,
                    }),
                }
            }
        },
        BladeIntent::System(system_intent) => {
            println!("System Intent: {:?}", system_intent);
            Ok(())
        }
        BladeIntent::Language(language_intent) => match language_intent {
            blade_protocol::LanguageIntent::ZlpMessage { data } => {
                let is_local = state.is_local_model_active().await;
                if is_local {
                    return Err(blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: "ZLP messages are not supported when a local model is active"
                            .to_string(),
                    });
                }
                let window_clone = window.clone();
                let intent_id_clone = intent_id;
                let request_payload = data.clone();
                let ws_manager = state.ws_connection.clone();

                tauri::async_runtime::spawn(async move {
                    match ws_manager.request_zlp(request_payload).await {
                        Ok(val) => {
                            emit_blade_event(
                                &window_clone,
                                Some(intent_id_clone.to_string()),
                                blade_protocol::BladeEvent::Language(
                                    blade_protocol::LanguageEvent::ZlpResponse {
                                        original_request_id: intent_id_clone.to_string(),
                                        result: val,
                                    },
                                ),
                            );
                        }
                        Err(message) => {
                            emit_system_event(
                                &window_clone,
                                intent_id_clone,
                                blade_protocol::SystemEvent::IntentFailed {
                                    intent_id: intent_id_clone,
                                    error: blade_protocol::BladeError::Internal {
                                        trace_id: intent_id_clone.to_string(),
                                        message,
                                    },
                                },
                            );
                        }
                    }

                    emit_system_event(
                        &window_clone,
                        intent_id_clone,
                        SystemEvent::ProcessCompleted {
                            intent_id: intent_id_clone,
                        },
                    );
                });

                Ok(())
            }
            other => {
                eprintln!("[Language] Intent received: {:?}", other);
                let blocking_app_handle = app_handle.clone();
                let handler = tokio::task::spawn_blocking(move || {
                    let state = blocking_app_handle.state::<AppState>();
                    state.language_handler()
                })
                .await
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: format!("language handler task failed: {}", e),
                })?
                .map_err(|e| blade_protocol::BladeError::Internal {
                    trace_id: intent_id.to_string(),
                    message: e,
                })?;
                let maybe_event = handler
                    .handle(other, intent_id, Some(&state))
                    .await
                    .map_err(|e| blade_protocol::BladeError::Internal {
                        trace_id: intent_id.to_string(),
                        message: format!("{:?}", e),
                    })?;

                if let Some(event) = maybe_event {
                    blade_event_scheduler::emit_envelope(window.app_handle(), event);
                }
                Ok(())
            }
        },
    }
}
