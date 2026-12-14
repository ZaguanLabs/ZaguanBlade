use crate::app_state::AppState;
use crate::blade_event_scheduler;
use crate::blade_protocol::{ChatMention, WorkspaceDiagnostic};
use crate::chat_manager::DrainResult;
use crate::post_edit_validation;
use crate::project_settings;
use crate::utils::{extract_root_command, is_cwd_outside_workspace, parse_command};
use crate::{blade_protocol, local_artifacts};
use std::collections::HashSet;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

const CHAT_EVENT_NOTIFY_FALLBACK_MS: u64 = 16;
const CHAT_IDLE_NOTIFY_FALLBACK_MS: u64 = 50;
const CHAT_CONTEXT_INFERENCE_TIMEOUT_MS: u64 = 300;

static LOCAL_ARTIFACT_SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct LocalArtifactSnapshot {
    conversation_id: String,
    title: String,
    total_messages: i32,
    message_offset: i32,
    raw_messages: Vec<(String, &'static str, String)>,
}

fn extract_explicit_output_path(message: &str) -> Option<String> {
    message
        .split_whitespace()
        .map(|token| {
            token.trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | '"' | '\'' | ',' | '.' | ':' | ';' | ')' | '(' | '[' | ']'
                )
            })
        })
        .find(|token| token.contains('/') && token.contains('.'))
        .map(|token| token.to_string())
}

fn is_planning_artifact_path(path: &str) -> bool {
    let normalized = path.trim().trim_matches('/').to_ascii_lowercase();
    (normalized.starts_with("docs/")
        || normalized.ends_with(".md")
        || normalized.ends_with(".txt")
        || normalized.ends_with(".rst"))
        && !normalized.ends_with(".rs")
        && !normalized.ends_with(".ts")
        && !normalized.ends_with(".tsx")
        && !normalized.ends_with(".js")
        && !normalized.ends_with(".jsx")
        && !normalized.ends_with(".py")
        && !normalized.ends_with(".go")
        && !normalized.ends_with(".java")
        && !normalized.ends_with(".c")
        && !normalized.ends_with(".cpp")
        && !normalized.ends_with(".h")
        && !normalized.ends_with(".hpp")
}

fn should_allow_planning_artifact_write(mode: Option<&str>, message: &str) -> Option<String> {
    let is_planning = mode
        .map(|value| value.eq_ignore_ascii_case("planning"))
        .unwrap_or(false);
    if !is_planning {
        return None;
    }

    let lowercase = message.to_ascii_lowercase();
    let requests_write = ["write", "create", "save", "put"]
        .iter()
        .any(|verb| lowercase.contains(verb));
    let requests_plan_artifact = [
        "plan",
        "implementation plan",
        "roadmap",
        "spec",
        "specification",
        "design doc",
    ]
    .iter()
    .any(|keyword| lowercase.contains(keyword));
    if !requests_write || !requests_plan_artifact {
        return None;
    }

    let output_path = extract_explicit_output_path(message)?;
    if !is_planning_artifact_path(&output_path) {
        return None;
    }

    Some(output_path)
}

fn build_image_only_fallback_prompt(image_count: usize) -> String {
    let image_label = if image_count == 1 { "image" } else { "images" };
    format!(
        "[SYSTEM NOTE: The user attached {} {} without typing additional instructions. Analyze the attached {} in the context of the current workspace and help directly based on what you see. Do not treat this as an empty input and do not ask a generic \"How can I help?\" question. If intent is ambiguous, briefly describe the most relevant issue visible and propose the next concrete debugging step.]",
        image_count,
        image_label,
        image_label,
    )
}

fn ensure_non_empty_image_prompt(
    visible_user_message: &str,
    actual_message: String,
    image_count: usize,
) -> String {
    if image_count == 0 || !visible_user_message.trim().is_empty() {
        return actual_message;
    }

    let fallback = build_image_only_fallback_prompt(image_count);
    if actual_message.trim().is_empty() {
        return fallback;
    }

    format!("{}\n\n{}", actual_message, fallback)
}

fn format_workspace_diagnostics(diagnostics: Option<Vec<WorkspaceDiagnostic>>) -> Option<String> {
    let mut entries = diagnostics
        .unwrap_or_default()
        .into_iter()
        .filter(|diagnostic| {
            diagnostic.severity.eq_ignore_ascii_case("error")
                || diagnostic.severity.eq_ignore_ascii_case("warning")
        })
        .take(12)
        .collect::<Vec<_>>();

    if entries.is_empty() {
        return None;
    }

    entries.sort_by_key(|diagnostic| {
        if diagnostic.severity.eq_ignore_ascii_case("error") {
            0
        } else {
            1
        }
    });

    let mut output = String::from(
        "Heads up, the workspace is currently reporting these diagnostics. Please use them as helpful live feedback and fix any relevant errors before moving on:\n",
    );
    for diagnostic in entries {
        let severity = diagnostic.severity.to_ascii_uppercase();
        let location = match (&diagnostic.file, diagnostic.line, diagnostic.column) {
            (Some(file), Some(line), Some(column)) => format!("{}:{}:{}", file, line, column),
            (Some(file), Some(line), None) => format!("{}:{}", file, line),
            (Some(file), None, _) => file.clone(),
            _ => "workspace".to_string(),
        };
        output.push_str(&format!(
            "- {} [{}] {}: {}\n",
            severity, diagnostic.source, location, diagnostic.message
        ));
        if let Some(raw) = diagnostic.raw {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed != diagnostic.message {
                let preview: String = trimmed.chars().take(1200).collect();
                output.push_str("  Raw diagnostic:\n");
                for line in preview.lines().take(12) {
                    output.push_str("    ");
                    output.push_str(line);
                    output.push('\n');
                }
            }
        }
    }

    Some(output)
}

fn infer_context_files_from_query(
    state: &State<'_, AppState>,
    query: &str,
    limit: usize,
) -> Vec<String> {
    if let Some(root) = state.workspace_root() {
        if !crate::index_policy::enabled(&root).unwrap_or(false) {
            let active = state.active_file.lock().unwrap().clone();
            let open = state.open_files.lock().unwrap().clone();
            return crate::index_policy::file_context_paths(
                &root,
                query,
                active.as_deref(),
                &open,
                limit,
            );
        }
    }
    let mut files = Vec::new();
    let mut seen = HashSet::new();

    let service = match state.language_service() {
        Ok(service) => service,
        Err(error) => {
            eprintln!(
                "[LANGUAGE] Failed to initialize language service for query context: {}",
                error
            );
            return files;
        }
    };

    let active_file = state.active_file.lock().unwrap().clone();
    let open_files = state.open_files.lock().unwrap().clone();

    if let Ok(results) = service.search_symbols_contextual(
        query,
        limit.saturating_mul(4),
        active_file.as_deref(),
        &open_files,
    ) {
        for result in results {
            let path = result.symbol.file_path;
            if seen.insert(path.clone()) {
                files.push(path);
                if files.len() >= limit {
                    return files;
                }
            }
        }
    }
    let tokens: Vec<&str> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|token| token.len() >= 4)
        .take(8)
        .collect();

    for token in tokens {
        if let Ok(results) =
            service.search_symbols_contextual(token, 4, active_file.as_deref(), &open_files)
        {
            for result in results {
                let path = result.symbol.file_path;
                if seen.insert(path.clone()) {
                    files.push(path);
                    if files.len() >= limit {
                        return files;
                    }
                }
            }
        }
    }

    files
}

async fn select_turn_model(
    state: &State<'_, AppState>,
    requested: Option<&str>,
) -> Result<crate::providers::ModelSelection, String> {
    state.wait_for_keyring_hydrated().await;
    let config = state
        .config
        .lock()
        .map_err(|e| format!("Failed to lock config: {e}"))?
        .clone();
    let models = crate::models::catalog::list_all_models(&config).await;
    let selected = state
        .selected_model
        .lock()
        .map_err(|e| format!("Failed to lock selected model: {e}"))?;
    // Never redirect a prompt to a different provider if the picker is stale.
    let model = if let Some(id) = requested.filter(|id| !id.is_empty()) {
        crate::models::catalog::resolve_model(&models, id)?
    } else {
        crate::models::catalog::select_model(
            &models,
            selected.as_ref().map(|m| m.registry_id.as_str()),
            &config.hidden_local_models,
        )
        .ok_or("No model selected")?
    };
    Ok(crate::providers::ModelSelection::from_model(model))
}

pub async fn handle_send_message<R: Runtime>(
    message: String,
    message_id: Option<String>,
    images: Option<Vec<crate::protocol::ChatImage>>,
    model_id: Option<String>,
    active_file: Option<String>,
    open_files: Option<Vec<String>>,
    cursor_line: Option<usize>,
    cursor_column: Option<usize>,
    selection_start_line: Option<usize>,
    selection_end_line: Option<usize>,
    diagnostics: Option<Vec<WorkspaceDiagnostic>>,
    active_buffer_content: Option<String>,
    mentions: Option<Vec<ChatMention>>,
    resources: Option<Vec<crate::integrations::resources::ResourcePayload>>,
    mode: Option<String>,
    window: tauri::Window<R>,
    state: State<'_, AppState>,
    app: AppHandle<R>,
) -> Result<(), String> {
    println!("Received message from frontend: {}", message);
    // An ACP agent runs its own loop; its conversations never reach Blade's
    // native or cloud model routing.
    if state
        .conversation
        .lock()
        .map_err(|e| format!("Failed to lock conversation: {}", e))?
        .metadata
        .execution
        .is_some()
    {
        return Err("This conversation is run by an ACP agent.".to_string());
    }

    let workspace_root = {
        let workspace = state
            .workspace
            .lock()
            .map_err(|e| format!("Failed to lock workspace: {}", e))?;
        workspace.workspace.clone()
    };

    let normalize_to_workspace = |path: String| -> String {
        let path = std::path::Path::new(&path);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(root) = workspace_root.as_ref() {
            root.join(path)
        } else {
            path.to_path_buf()
        };
        crate::worktree::normalize_path(&resolved)
            .to_string_lossy()
            .to_string()
    };
    let normalized_mentions = mentions
        .unwrap_or_default()
        .into_iter()
        .filter(|mention| mention.kind == "path")
        .map(|mention| ChatMention {
            kind: mention.kind,
            path: normalize_to_workspace(mention.path),
            is_dir: mention.is_dir,
        })
        .collect::<Vec<_>>();

    // Parse @commands and convert to tool calls
    let (parsed_message, forced_tool) = parse_command(&message);
    let visible_user_message = parsed_message.clone();

    // Peek pending error feedback from previous turn (e.g. message too large).
    // Do not consume it until pre-flight validation and start_stream succeed.
    let peeked_error_feedback: Option<String> = {
        let feedback = state
            .pending_error_feedback
            .lock()
            .map_err(|e| format!("Failed to lock pending_error_feedback: {}", e))?;
        feedback.clone()
    };
    let mut actual_message: String = if let Some(ref hint) = peeked_error_feedback {
        eprintln!("[SEND MSG] Prepending error feedback to message: {}", hint);
        format!("[SYSTEM NOTE: {}]\n\n{}", hint, parsed_message)
    } else {
        parsed_message
    };
    if !normalized_mentions.is_empty() {
        let mention_preview = normalized_mentions
            .iter()
            .map(|mention| {
                if mention.is_dir {
                    format!("{} (dir)", mention.path)
                } else {
                    mention.path.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        actual_message = format!(
            "[SYSTEM NOTE: The user explicitly referenced these workspace paths: {}]\n\n{}",
            mention_preview, actual_message
        );
    }
    if let Some(diagnostic_feedback) = format_workspace_diagnostics(diagnostics) {
        actual_message = format!(
            "[SYSTEM NOTE: {}]\n\n{}",
            diagnostic_feedback, actual_message
        );
    }

    let effective_mode = if let Some(output_path) =
        should_allow_planning_artifact_write(mode.as_deref(), actual_message.as_str())
    {
        actual_message = format!(
            "[SYSTEM NOTE: The user explicitly requested a planning artifact to be written to {}. You may create or update that planning/documentation file while staying focused on planning. Avoid unrelated source-code edits unless the user also asked for implementation.]\n\n{}",
            output_path,
            actual_message
        );
        None
    } else {
        mode.clone()
    };

    // If there is no editor context, infer likely relevant files from indexed symbols.
    // This prevents the model from defaulting to generic project summaries.
    let mut effective_open_files = open_files
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(&normalize_to_workspace)
        .collect::<Vec<_>>();
    for mention in normalized_mentions.iter().filter(|mention| !mention.is_dir) {
        if !effective_open_files
            .iter()
            .any(|path| path == &mention.path)
        {
            effective_open_files.insert(0, mention.path.clone());
        }
    }
    let mut effective_active_file = active_file.clone().map(&normalize_to_workspace);
    if effective_active_file.is_none() {
        effective_active_file = normalized_mentions
            .iter()
            .find(|mention| !mention.is_dir)
            .map(|mention| mention.path.clone());
    }

    if active_file.is_none() && effective_open_files.is_empty() {
        let blocking_app = app.clone();
        let blocking_query = actual_message.clone();
        let inference_task = tokio::task::spawn_blocking(move || {
            let state = blocking_app.state::<AppState>();
            infer_context_files_from_query(&state, blocking_query.as_str(), 6)
        });

        effective_open_files = match tokio::time::timeout(
            Duration::from_millis(CHAT_CONTEXT_INFERENCE_TIMEOUT_MS),
            inference_task,
        )
        .await
        {
            Ok(Ok(files)) => files,
            Ok(Err(error)) => {
                eprintln!(
                    "[LANGUAGE] Context inference task failed for chat query fallback: {}",
                    error
                );
                Vec::new()
            }
            Err(_) => {
                eprintln!(
                    "[LANGUAGE] Context inference timed out after {}ms; sending chat without inferred files",
                    CHAT_CONTEXT_INFERENCE_TIMEOUT_MS
                );
                Vec::new()
            }
        }
        .into_iter()
        .map(normalize_to_workspace)
        .collect();
    }

    if let Some(active) = effective_active_file.clone() {
        if !effective_open_files.iter().any(|path| path == &active) {
            effective_open_files.insert(0, active);
        }
    }

    let mut deduped_open_files = Vec::new();
    let mut seen_files = HashSet::new();
    for path in effective_open_files {
        if seen_files.insert(path.clone()) {
            deduped_open_files.push(path);
        }
    }
    effective_open_files = deduped_open_files;

    let active_in_open = effective_active_file
        .as_ref()
        .map(|active| effective_open_files.iter().any(|path| path == active))
        .unwrap_or(false);
    let open_preview: Vec<String> = effective_open_files
        .iter()
        .take(5)
        .map(|path| {
            std::path::Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(path)
                .to_string()
        })
        .collect();
    let open_preview_suffix = if effective_open_files.len() > open_preview.len() {
        " ..."
    } else {
        ""
    };

    eprintln!(
        "[SEND MSG] active_file={:?}, open_files_count={}, active_in_open={}, open_files_preview=[{}{}], cursor_line={:?}, cursor_column={:?}",
        effective_active_file,
        effective_open_files.len(),
        active_in_open,
        open_preview.join(", "),
        open_preview_suffix,
        cursor_line,
        cursor_column
    );

    // Store editor state in AppState for tool execution
    {
        *state
            .active_file
            .lock()
            .map_err(|e| format!("Failed to lock active_file: {}", e))? =
            effective_active_file.clone();
        *state
            .open_files
            .lock()
            .map_err(|e| format!("Failed to lock open_files: {}", e))? =
            effective_open_files.clone();
        *state
            .cursor_line
            .lock()
            .map_err(|e| format!("Failed to lock cursor_line: {}", e))? = cursor_line;
        *state
            .cursor_column
            .lock()
            .map_err(|e| format!("Failed to lock cursor_column: {}", e))? = cursor_column;
        *state
            .selection_start_line
            .lock()
            .map_err(|e| format!("Failed to lock selection_start_line: {}", e))? =
            selection_start_line;
        *state
            .selection_end_line
            .lock()
            .map_err(|e| format!("Failed to lock selection_end_line: {}", e))? = selection_end_line;
    }

    // Attached last: resource text must not steer path inference or the
    // planning-artifact check above.
    let resource_provenance =
        match crate::integrations::resources::attach(resources.unwrap_or_default())? {
            Some((block, provenance)) => {
                actual_message = if actual_message.trim().is_empty() {
                    block
                } else {
                    format!("{actual_message}\n\n{block}")
                };
                Some(provenance)
            }
            None => None,
        };

    let selection = select_turn_model(&state, model_id.as_deref()).await?;
    let is_local_model = selection.is_local();

    // Commands like @research, @search, @web are now handled directly by zcoderd
    // No need to modify the message - just send it as-is
    if let Some((tool_name, query)) = forced_tool {
        eprintln!(
            "[COMMAND] Detected command: {} with query: {}",
            tool_name, query
        );
        eprintln!("[COMMAND] zcoderd will handle this directly");
    }

    // Apply image-only fallback prompt BEFORE building `chat_msg.backend_content`
    // so history, Ollama, OpenAI-compat, and Zaguan replay all preserve it.
    let image_count = images.as_ref().map(|imgs| imgs.len()).unwrap_or(0);
    actual_message =
        ensure_non_empty_image_prompt(visible_user_message.as_str(), actual_message, image_count);
    if image_count > 0 {
        let preview: String = actual_message.chars().take(160).collect();
        eprintln!(
            "[IMAGE SEND] visible_len={}, actual_len={}, image_count={}, actual_blank={}, preview={:?}",
            visible_user_message.len(),
            actual_message.len(),
            image_count,
            actual_message.trim().is_empty(),
            preview,
        );
    }

    // Build user ChatMessage up front; it is pushed into conversation right before
    // `start_stream` and rolled back cleanly if `start_stream` fails.
    let mut pending_user_msg = crate::protocol::ChatMessage::new(
        crate::protocol::ChatRole::User,
        visible_user_message.clone(),
    );
    if let Some(client_id) = message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        pending_user_msg.id = Some(client_id.to_string());
    }
    pending_user_msg.backend_content = Some(actual_message.clone());
    pending_user_msg.images = images.clone();
    pending_user_msg.resources = resource_provenance;
    if !normalized_mentions.is_empty() {
        pending_user_msg.mentions = Some(
            normalized_mentions
                .iter()
                .map(|mention| crate::protocol::ChatMention {
                    kind: mention.kind.clone(),
                    path: mention.path.clone(),
                    is_dir: mention.is_dir,
                })
                .collect(),
        );
    }

    // 2. Start Stream
    let mcp_remote_blocked = state.remote_control.is_configured().await;
    let workspace_path = {
        let workspace = state
            .workspace
            .lock()
            .map_err(|e| format!("Failed to lock workspace: {}", e))?;
        workspace.workspace.clone()
    };
    // Precompute all synchronous disk/filesystem context off the chat mutexes
    // (settings, active-file identity, project ID, skills snapshot, local instructions/prompt).
    let (
        storage_mode_from_settings,
        auto_approve_run_commands,
        active_file_identity,
        staged_turn_io,
    ) = tokio::task::spawn_blocking({
        let workspace_path = workspace_path.clone();
        let effective_active_file = effective_active_file.clone();
        let effective_open_files = effective_open_files.clone();
        let active_buffer_content = active_buffer_content.clone();
        let provider = selection.provider;
        let model_id_for_request = selection.model_id_for_request.clone();
        move || {
            let (mode, auto_approve) = workspace_path
                .as_ref()
                .map(|p| {
                    let settings = project_settings::load_project_settings_or_default(p);
                    let mode = match settings.storage.mode {
                        project_settings::StorageMode::Local => "local".to_string(),
                        project_settings::StorageMode::Server => "server".to_string(),
                    };
                    (mode, settings.auto_approve_run_commands)
                })
                .unwrap_or_else(|| ("local".to_string(), false));
            let active_identity = match (workspace_path.as_ref(), effective_active_file.as_ref()) {
                (Some(root), Some(active)) => crate::warmup_bundle::active_file_identity(
                    root,
                    active,
                    active_buffer_content.as_deref(),
                ),
                _ => None,
            };
            let turn_io = crate::chat_manager::preload_turn_io(
                provider,
                &model_id_for_request,
                workspace_path.as_ref(),
                effective_active_file.as_deref(),
                Some(&effective_open_files),
            );
            (mode, auto_approve, active_identity, Some(turn_io))
        }
    })
    .await
    .unwrap_or_else(|error| {
        eprintln!("[CHAT] pre-turn I/O task failed: {}", error);
        ("local".to_string(), false, None, None)
    });
    let storage_mode = if is_local_model {
        Some("local".to_string())
    } else {
        Some(storage_mode_from_settings)
    };
    if active_file_identity
        .as_ref()
        .is_some_and(|identity| identity.hash.is_none())
    {
        // Acceptance criterion: a missing hash for a known active file should be
        // exceptional (dirty-without-buffer / truncated / secret / gitignored /
        // binary). Log it; the workspace entry is sent without a hash.
        eprintln!(
            "[CHAT] active-file hash unavailable; workspace entry sent without hash (active_file={:?})",
            effective_active_file
        );
    }

    let orchestration_generation = {
        let mut mgr = state
            .chat_manager
            .lock()
            .map_err(|e| format!("Failed to lock chat_manager: {}", e))?;
        let mut conversation = state
            .conversation
            .lock()
            .map_err(|e| format!("Failed to lock conversation: {}", e))?;
        let config = state
            .config
            .lock()
            .map_err(|e| format!("Failed to lock config: {}", e))?;

        // A catalog refresh can reorder entries between a request and its tool results.
        *state
            .selected_model
            .lock()
            .map_err(|e| format!("Failed to lock selected model: {e}"))? = Some(selection.clone());

        let http = state.http_client.clone();

        // Ensure workspace root is valid
        let ws = workspace_path.as_ref();

        let composite_tools_enabled = state.feature_flags.composite_tools_enabled();

        // Hand the off-lock identity and preloaded disk context to the manager for this fresh turn.
        mgr.stage_active_file_identity(active_file_identity);
        mgr.stage_turn_io(staged_turn_io);
        let shared_ls = state
            .language_service
            .read()
            .ok()
            .and_then(|slot| slot.clone())
            .filter(|svc| !svc.lifetime.is_cancelled());
        mgr.stage_language_service(shared_ls);

        if let Some(previous) = mgr.native_mcp.take() {
            previous.cancel.cancel();
        }
        if window.label() == "main"
            && matches!(
                selection.provider,
                crate::providers::ProviderId::Ollama
                    | crate::providers::ProviderId::OpenAiCompat
                    | crate::providers::ProviderId::Zaguan
            )
        {
            if let (Ok(documents), Ok(conversation_id)) = (
                state.document_service(),
                uuid::Uuid::parse_str(&conversation.metadata.id),
            ) {
                mgr.native_mcp = crate::integrations::native_turn::NativeMcpTurn::new(
                    state.integrations.clone(),
                    documents,
                    conversation_id,
                    mcp_remote_blocked,
                )
                .ok();
                if let Some(turn) = &mgr.native_mcp {
                    turn.set_auto_approve(auto_approve_run_commands);
                }
            }
        }

        let rollback_point = conversation.push_rollback_point();
        conversation.push(pending_user_msg);

        if let Err(err) = mgr.start_stream(
            actual_message,
            &mut conversation,
            &config,
            &selection,
            ws,
            effective_active_file.clone(),
            Some(effective_open_files.clone()),
            cursor_line,
            cursor_column,
            http,
            storage_mode,
            effective_mode,
            composite_tools_enabled,
        ) {
            conversation.restore_push_rollback_point(rollback_point);
            return Err(err);
        }

        if let Some(ref consumed_hint) = peeked_error_feedback {
            if let Ok(mut feedback) = state.pending_error_feedback.lock() {
                if feedback.as_ref() == Some(consumed_hint) {
                    *feedback = None;
                }
            }
        }

        blade_event_scheduler::reset_chat_stream();
        mgr.turn_generation
    };

    // 3. Event-Driven Processing (Background Task)
    // Only processes events when there's actual streaming activity
    let app_handle = app.clone();

    tauri::async_runtime::spawn(async move {
        let mut last_session_id: Option<String> = None;
        let event_notifier = {
            let state = app_handle.state::<AppState>();
            let mgr = state.chat_manager.lock().unwrap();
            mgr.event_notifier()
        };

        loop {
            // Register for the *next* provider event before draining so we don't miss
            // notifications that arrive between processing and waiting.
            let next_event = event_notifier.notified();
            let state = app_handle.state::<AppState>();

            let (
                result,
                is_streaming,
                session_id,
                has_rx,
                has_pending,
                has_pending_done_without_tools,
                finish_reason,
            ) = {
                let mut mgr = state.chat_manager.lock().unwrap();
                if mgr.turn_generation != orchestration_generation {
                    break;
                }
                let mut conversation = state.conversation.lock().unwrap();
                let res = mgr.drain_events(&mut conversation);
                (
                    res,
                    mgr.streaming,
                    mgr.session_id.clone(),
                    mgr.rx.is_some(),
                    !mgr.pending_results.is_empty(),
                    mgr.has_pending_done_without_tools(),
                    mgr.last_finish_reason.clone(),
                )
            };

            // If the backend session_id changes, reset loop detection history.
            // Otherwise, old tool-call history can cause false-positive loop detection
            // (e.g., read_file blocked immediately in a fresh session).
            if session_id != last_session_id {
                {
                    let mut workflow = state.workflow.lock().unwrap();
                    workflow.clear_history();
                }
                {
                    let mut cache = state.approved_command_roots.lock().unwrap();
                    cache.clear();
                }
                last_session_id = session_id.clone();
            }

            if let DrainResult::None = result {
                // Only consider conversation done if:
                // 1. Not streaming (no active content being received)
                // 2. No active receiver channel (no WebSocket connection waiting for events)
                // This fixes the bug where the loop would break after continue_tool_batch
                // because streaming=false but rx=Some(channel) - we're still waiting for events!
                if !is_streaming && !has_rx {
                    // Re-verify generation + stop_requested before mutating metadata or autosaving.
                    let expected_conversation_id = {
                        let mgr = state.chat_manager.lock().unwrap();
                        if mgr.turn_generation != orchestration_generation || mgr.stop_requested() {
                            break;
                        }
                        let mut conversation = state.conversation.lock().unwrap();
                        conversation.metadata.session_id = session_id.clone();
                        conversation.metadata.id.clone()
                    };

                    // Auto-save conversation delta before emitting done; run heavier
                    // local artifact extraction + SQLite indexing off the completion
                    // critical path and completely outside state.conversation.lock().
                    let local_artifact_task: Option<(std::path::PathBuf, LocalArtifactSnapshot)> = {
                        let workspace_path = {
                            let workspace = state.workspace.lock().unwrap();
                            workspace.workspace.clone()
                        };
                        let blocking_app_handle = app_handle.clone();
                        let is_local_model_clone = is_local_model;
                        let expected_id_for_save = expected_conversation_id.clone();
                        let autosave_result = tokio::task::spawn_blocking(move || {
                            let state = blocking_app_handle.state::<AppState>();

                            let saved_id = state.with_conversation_store(|store| {
                                // Capture only the changed tail while the live
                                // history is locked; perform disk I/O afterward.
                                let (delta, saved_dirty, saved_len) = {
                                    let conversation = state.conversation.lock().unwrap();
                                    if conversation.metadata.id != expected_id_for_save {
                                        return Ok(None);
                                    }
                                    let start = store.changed_tail_start_for_history(&conversation);
                                    (
                                        crate::conversation_store::ConversationDelta::from_history(
                                            &conversation,
                                            start,
                                        ),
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
                            });

                            match &saved_id {
                                Err(e) => eprintln!("Failed to auto-save conversation: {}", e),
                                Ok(Some(id)) => println!("Auto-saved conversation: {}", id),
                                Ok(None) => return None,
                            }

                            // RFC-002: Snapshot raw message strings briefly under lock so
                            // code-reference extraction, moment extraction, JSON write, and
                            // SQLite indexing can run in the background after CHAT_DONE.
                            if let Some(ws_path) = workspace_path {
                                let settings =
                                    project_settings::load_project_settings_or_default(&ws_path);
                                if settings.storage.mode == project_settings::StorageMode::Local
                                    || is_local_model_clone
                                {
                                    let snapshot = {
                                        let conversation = state.conversation.lock().unwrap();
                                        if conversation.metadata.id != expected_id_for_save {
                                            return None;
                                        }
                                        let title = if conversation.metadata.title.is_empty() {
                                            "Untitled".to_string()
                                        } else {
                                            conversation.metadata.title.clone()
                                        };
                                        let raw_messages = conversation
                                            .iter()
                                            .enumerate()
                                            .map(|(index, message)| {
                                                let role = match message.role {
                                                    crate::protocol::ChatRole::User => "user",
                                                    crate::protocol::ChatRole::Assistant => {
                                                        "assistant"
                                                    }
                                                    crate::protocol::ChatRole::System => "system",
                                                    crate::protocol::ChatRole::Tool => "tool",
                                                };
                                                let id = message
                                                    .id
                                                    .clone()
                                                    .unwrap_or_else(|| format!("msg_{index}"));
                                                (id, role, message.content.clone())
                                            })
                                            .collect();
                                        LocalArtifactSnapshot {
                                            conversation_id: conversation.metadata.id.clone(),
                                            title,
                                            total_messages: i32::try_from(
                                                conversation.metadata.message_count,
                                            )
                                            .unwrap_or(i32::MAX),
                                            message_offset: i32::try_from(
                                                conversation.storage_offset(),
                                            )
                                            .unwrap_or(i32::MAX),
                                            raw_messages,
                                        }
                                    };
                                    return Some((ws_path, snapshot));
                                }
                            }
                            None
                        })
                        .await;

                        match autosave_result {
                            Ok(task) => task,
                            Err(e) => {
                                eprintln!("Failed to run auto-save conversation task: {}", e);
                                None
                            }
                        }
                    };
                    if !is_turn_active(&state, orchestration_generation) {
                        break;
                    }
                    blade_event_scheduler::flush_now_async().await;
                    if !is_turn_active(&state, orchestration_generation) {
                        break;
                    }
                    window
                        .emit(
                            crate::events::event_names::CHAT_DONE,
                            crate::events::ChatDonePayload {
                                finish_reason: finish_reason.unwrap_or_else(|| "stop".to_string()),
                            },
                        )
                        .unwrap_or_default();

                    if let Some((ws_path, snapshot)) = local_artifact_task {
                        let artifact_handle = tokio::task::spawn_blocking(move || {
                            let _guard = LOCAL_ARTIFACT_SAVE_LOCK
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let project_id = crate::project::get_or_create_project_id(&ws_path)
                                .unwrap_or_else(|_| "unknown".to_string());
                            let now = chrono::Utc::now().to_rfc3339();
                            let mut artifact = local_artifacts::ConversationArtifact::new(
                                snapshot.conversation_id,
                                project_id,
                                snapshot.title,
                            );
                            artifact.messages.reserve(snapshot.raw_messages.len());
                            for (id, role, content) in snapshot.raw_messages {
                                let code_references =
                                    crate::conversation_memory::extract_code_references(&content);
                                artifact.messages.push(local_artifacts::Message {
                                    id,
                                    role: role.to_string(),
                                    content,
                                    timestamp: now.clone(),
                                    code_references,
                                });
                            }
                            artifact.metadata.total_messages = snapshot.total_messages;
                            artifact.metadata.message_offset = snapshot.message_offset;
                            artifact.moments =
                                crate::conversation_memory::extract_moments(&artifact.messages);

                            let artifact_store =
                                local_artifacts::LocalArtifactStore::new(&ws_path);
                            if let Err(e) = artifact_store.save_conversation(&artifact) {
                                eprintln!("[LOCAL] Failed to save local artifact: {}", e);
                            } else {
                                eprintln!(
                                    "[LOCAL] Saved conversation to .zblade/artifacts/conversations/{}.json",
                                    artifact.conversation_id
                                );
                            }
                        });
                        state.track_artifact_task(artifact_handle);
                    }
                    break;
                }

                if !has_pending && !has_pending_done_without_tools {
                    if has_rx {
                        let fallback_ms = if is_streaming {
                            CHAT_EVENT_NOTIFY_FALLBACK_MS
                        } else {
                            CHAT_IDLE_NOTIFY_FALLBACK_MS
                        };
                        let _ =
                            tokio::time::timeout(Duration::from_millis(fallback_ms), next_event)
                                .await;
                    } else {
                        next_event.await;
                    }
                }
                continue;
            } else if let DrainResult::Research {
                content,
                suggested_name,
            } = result
            {
                println!("[RESEARCH] Creating ephemeral document: {}", suggested_name);
                // Create ephemeral document
                let state = app_handle.state::<AppState>();
                let document_id = state
                    .ephemeral_docs
                    .create(content.clone(), suggested_name.clone());

                // Emit event to open the document tab
                window
                    .emit(
                        crate::events::event_names::OPEN_EPHEMERAL_DOCUMENT,
                        crate::events::EphemeralDocPayload {
                            id: document_id,
                            title: "Research Results".to_string(),
                            content,
                            suggested_name,
                        },
                    )
                    .unwrap_or_default();

                // Continue polling for done event
            } else if let DrainResult::Update(msg_id, chunk) = result {
                let msg_id = if msg_id.is_empty() {
                    "streaming-msg".to_string()
                } else {
                    msg_id
                };

                blade_event_scheduler::queue_chat_message_delta(
                    &app_handle,
                    msg_id.clone(),
                    Some(msg_id.clone()),
                    chunk.clone(),
                );

                if crate::telegram_service::has_active_interaction() {
                    let app_handle_clone = app_handle.clone();
                    let chunk_clone = chunk.clone();
                    tauri::async_runtime::spawn(async move {
                        crate::telegram_service::update_telegram_text(
                            &app_handle_clone,
                            &chunk_clone,
                        )
                        .await;
                    });
                }
            } else if let DrainResult::Reasoning(msg_id, chunk) = result {
                let msg_id = if msg_id.is_empty() {
                    "streaming-msg".to_string()
                } else {
                    msg_id
                };

                blade_event_scheduler::queue_chat_reasoning_delta(
                    &app_handle,
                    msg_id.clone(),
                    Some(msg_id.clone()),
                    chunk.clone(),
                );

                if crate::telegram_service::has_active_interaction() {
                    let app_handle_clone = app_handle.clone();
                    let chunk_clone = chunk.clone();
                    tauri::async_runtime::spawn(async move {
                        crate::telegram_service::update_telegram_reasoning(
                            &app_handle_clone,
                            &chunk_clone,
                        )
                        .await;
                    });
                }
            } else if let DrainResult::Error(e) = result {
                crate::telegram_service::cancel_telegram_interaction();
                save_conversation_if_generation_matches(&app_handle, orchestration_generation)
                    .await;
                blade_event_scheduler::flush_now_async().await;
                if is_turn_active(&state, orchestration_generation) {
                    window
                        .emit(
                            crate::events::event_names::CHAT_ERROR,
                            crate::events::ChatErrorPayload {
                                code: "request_failed".to_string(),
                                error: Some("Request failed".to_string()),
                                message: Some(e.clone()),
                                detail: Some(e),
                                i18n_key: Some("chat.system.requestFailed".to_string()),
                                i18n_params: None,
                            },
                        )
                        .unwrap_or_default();
                }
                break;
            } else if let DrainResult::ToolCreated(msg_id, new_calls) = result {
                for tc in &new_calls {
                    blade_event_scheduler::queue_tool_update(
                        &app_handle,
                        Some(msg_id.clone()),
                        msg_id.clone(),
                        tc.id.clone(),
                        "executing".to_string(),
                        None,
                        Some(tc.clone()),
                    );
                }

                if crate::telegram_service::has_active_interaction() {
                    let app_handle_clone = app_handle.clone();
                    let new_calls_clone = new_calls.clone();
                    tauri::async_runtime::spawn(async move {
                        crate::telegram_service::update_telegram_tools(
                            &app_handle_clone,
                            &new_calls_clone,
                        )
                        .await;
                    });
                }
            } else if let DrainResult::ToolActivity {
                tool_name,
                file_path,
                action,
                tool_call_id,
            } = result
            {
                blade_event_scheduler::queue_tool_activity(
                    &app_handle,
                    tool_name,
                    file_path,
                    action,
                    tool_call_id,
                );
            } else if let DrainResult::CognitiveInterrupt(payload) = result {
                blade_event_scheduler::emit_blade_event(
                    &app_handle,
                    None,
                    blade_protocol::BladeEvent::Chat(
                        blade_protocol::ChatEvent::CognitiveInterrupt {
                            state: payload.state,
                            level: payload.level,
                            frame: payload.frame,
                            reason: payload.reason,
                            next_action_type: payload.next_action_type,
                            summary: payload.summary,
                            tool_name: payload.tool_name,
                            cleared_by_tool: payload.cleared_by_tool,
                            failure_count: payload.failure_count,
                        },
                    ),
                );
            } else if let DrainResult::ApprovalRequest(payload) = result {
                blade_event_scheduler::flush_now_async().await;
                if !is_turn_active(&state, orchestration_generation) {
                    break;
                }
                window
                    .emit(
                        crate::events::event_names::APPROVAL_REQUEST,
                        crate::events::ApprovalRequestPayload {
                            session_id: payload.session_id,
                            approval_id: payload.approval_id,
                            tool_call_id: payload.tool_call_id,
                            tool_name: payload.tool_name,
                            arguments: payload.arguments,
                            source: payload.source,
                            rule_name: payload.rule_name,
                            message: payload.message,
                            decision: payload.decision,
                        },
                    )
                    .unwrap_or_default();
            } else if let DrainResult::ToolStatusUpdate {
                message_id,
                tool_calls,
            } = result
            {
                // v1.1: Emit delta-only ToolUpdate events via blade-event
                for tc in &tool_calls {
                    let status = tc.status.clone().unwrap_or_else(|| "unknown".to_string());

                    blade_event_scheduler::queue_tool_update(
                        &app_handle,
                        Some(message_id.clone()),
                        message_id.clone(),
                        tc.id.clone(),
                        status,
                        tc.result.clone(),
                        Some(tc.clone()),
                    );
                }

                if crate::telegram_service::has_active_interaction() {
                    let app_handle_clone = app_handle.clone();
                    let tool_calls_clone = tool_calls;
                    tauri::async_runtime::spawn(async move {
                        crate::telegram_service::update_telegram_tools(
                            &app_handle_clone,
                            &tool_calls_clone,
                        )
                        .await;
                    });
                }
            } else if let DrainResult::Progress {
                message,
                stage,
                percent,
            } = result
            {
                // Emit progress event to frontend for @research command
                #[derive(Clone, serde::Serialize)]
                struct ProgressPayload {
                    message: String,
                    stage: String,
                    percent: i32,
                }
                window
                    .emit(
                        "research-progress",
                        ProgressPayload {
                            message,
                            stage,
                            percent,
                        },
                    )
                    .unwrap_or_default();
            } else if let DrainResult::TodoUpdated(todos) = result {
                // Emit todo_updated event to frontend
                let event_todos: Vec<crate::events::TodoItem> = todos
                    .into_iter()
                    .map(|t| crate::events::TodoItem {
                        content: t.content.clone(),
                        active_form: t.active_form.unwrap_or_else(|| t.content.clone()),
                        status: t.status,
                    })
                    .collect();
                eprintln!(
                    "[LIB] Emitting TODO_UPDATED event with {} items",
                    event_todos.len()
                );
                match window.emit(
                    crate::events::event_names::TODO_UPDATED,
                    crate::events::TodoUpdatedPayload { todos: event_todos },
                ) {
                    Ok(_) => eprintln!("[LIB] TODO_UPDATED event emitted successfully"),
                    Err(e) => eprintln!("[LIB] Failed to emit TODO_UPDATED: {}", e),
                }
            } else if let DrainResult::MessageCompleted(id) = result {
                // Emit MessageCompleted immediately to reset loading state
                eprintln!("[ORCHESTRATOR] Emitting MessageCompleted: {}", id);
                blade_event_scheduler::emit_blade_event(
                    &app_handle,
                    None,
                    blade_protocol::BladeEvent::Chat(blade_protocol::ChatEvent::MessageCompleted {
                        id: id.clone(),
                    }),
                );

                // Check if we should forward this message to Telegram
                let telegram_enabled = crate::telegram_service::has_active_interaction()
                    || !state.config.lock().unwrap().telegram_bot_token.is_empty();
                if telegram_enabled {
                    let app_handle_clone = app_handle.clone();
                    let id_clone = id.clone();
                    tauri::async_runtime::spawn(async move {
                        if !crate::telegram_service::complete_telegram_interaction(
                            &app_handle_clone,
                            &id_clone,
                        )
                        .await
                        {
                            let state = app_handle_clone.state::<AppState>();
                            let text_to_send = {
                                let conversation = state.conversation.lock().unwrap();
                                conversation
                                    .messages_ref()
                                    .iter()
                                    .rev()
                                    .find(|m| m.id.as_ref() == Some(&id_clone))
                                    .filter(|m| m.role == crate::protocol::ChatRole::Assistant)
                                    .map(|m| m.content.clone())
                            };

                            if let Some(text) = text_to_send {
                                if let Err(e) = crate::telegram_service::send_to_telegram(
                                    &app_handle_clone,
                                    &text,
                                )
                                .await
                                {
                                    eprintln!("[TELEGRAM] Failed to send response: {}", e);
                                }
                            }
                        }
                    });
                }
            } else if let DrainResult::ContextLengthExceeded {
                message,
                token_count,
                max_tokens,
                excess,
                recoverable,
                recovery_hint,
            } = result
            {
                // RFC: Context Length Recovery - emit context-length-exceeded event to frontend
                eprintln!(
                    "[LIB] Context length exceeded: {} (tokens: {:?}/{:?})",
                    message, token_count, max_tokens
                );
                crate::telegram_service::cancel_telegram_interaction();
                save_conversation_if_generation_matches(&app_handle, orchestration_generation)
                    .await;
                blade_event_scheduler::flush_now_async().await;
                if is_turn_active(&state, orchestration_generation) {
                    let _ = window.emit(
                        "context-length-exceeded",
                        crate::events::ContextLengthExceededPayload {
                            message,
                            token_count,
                            max_tokens,
                            excess,
                            recoverable,
                            recovery_hint,
                            title_key: Some("chat.system.contextLimitReachedTitle".to_string()),
                            recoverable_hint_key: Some(
                                "chat.system.contextLimitRecoverable".to_string(),
                            ),
                            non_recoverable_hint_key: Some(
                                "chat.system.contextLimitRestart".to_string(),
                            ),
                        },
                    );
                }
                break;
            } else if let DrainResult::MessageTooLarge {
                message,
                recovery_hint,
            } = result
            {
                // Message size limit exceeded - emit as chat-error (reliable) + store recovery hint
                eprintln!(
                    "[LIB] Message too large: {} (hint: {})",
                    message, recovery_hint
                );
                crate::telegram_service::cancel_telegram_interaction();
                save_conversation_if_generation_matches(&app_handle, orchestration_generation)
                    .await;
                blade_event_scheduler::flush_now_async().await;
                if is_turn_active(&state, orchestration_generation) {
                    window
                        .emit(
                            crate::events::event_names::CHAT_ERROR,
                            crate::events::ChatErrorPayload {
                                code: "response_too_large".to_string(),
                                error: Some("Response too large".to_string()),
                                message: Some(message.clone()),
                                detail: Some(recovery_hint.clone()),
                                i18n_key: Some("chat.system.responseTooLargeTitle".to_string()),
                                i18n_params: None,
                            },
                        )
                        .unwrap_or_default();
                    window
                        .emit(
                            "message-too-large",
                            crate::events::MessageTooLargePayload {
                                message,
                                recovery_hint: recovery_hint.clone(),
                                title_key: Some("chat.system.responseTooLargeTitle".to_string()),
                                recovery_hint_label_key: Some(
                                    "chat.system.recoveryHintLabel".to_string(),
                                ),
                            },
                        )
                        .unwrap_or_default();
                    // Store recovery hint so it gets prepended to the next user message
                    let state = app_handle.state::<AppState>();
                    *state.pending_error_feedback.lock().unwrap() = Some(recovery_hint);
                }
                break;
            } else if let DrainResult::ToolCalls(calls, content) = result {
                println!("Tools requested: {:?}. Executing...", calls.len());
                let state = app_handle.state::<AppState>();
                let ws_root = {
                    let ws = state.workspace.lock().unwrap();
                    ws.workspace
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_string())
                };

                // Get editor state from AppState
                let active_file = state.active_file.lock().unwrap().clone();
                let open_files = state.open_files.lock().unwrap().clone();
                let cursor_line = *state.cursor_line.lock().unwrap();
                let cursor_column = *state.cursor_column.lock().unwrap();
                let selection_start_line = *state.selection_start_line.lock().unwrap();
                let selection_end_line = *state.selection_end_line.lock().unwrap();

                let context = crate::tool_execution::ToolExecutionContext::new(
                    ws_root.clone(),
                    active_file,
                    open_files,
                    0,
                    cursor_line,
                    cursor_column,
                    selection_start_line,
                    selection_end_line,
                    Some(app_handle.clone()),
                );

                let all_calls = calls.clone();
                let (external, calls): (Vec<_>, Vec<_>) = calls
                    .into_iter()
                    .partition(|call| call.function.name.starts_with("mcp_"));
                let native_turn = state.chat_manager.lock().unwrap().native_mcp.clone();
                let mut external_results = Vec::new();
                for call in external {
                    let result = match &native_turn {
                        Some(turn) => turn.execute(&call).await,
                        None => crate::tools::ToolResult { success: false, content: serde_json::json!({"mcp_result_version":1,"alias":call.function.name,"result":{"error":"permission_denied","outcome":"not_started","retry":false}}).to_string(), error: None, skipped: false },
                    };
                    external_results.push((call, result));
                }
                {
                    let mut mgr = state.chat_manager.lock().unwrap();
                    if mgr.turn_generation != orchestration_generation {
                        break;
                    }
                    let mut conversation = state.conversation.lock().unwrap();
                    if native_turn.as_ref().is_some_and(|turn| {
                        turn.conversation.to_string() != conversation.metadata.id
                    }) {
                        break;
                    }
                    // Persist external outcomes before other tools or approvals can
                    // block. Continuation deduplicates these tool messages.
                    if !external_results.is_empty() {
                        mgr.record_tool_results(&external_results, &mut conversation, true);
                    }
                    if mgr.stop_requested()
                        || native_turn.as_ref().is_some_and(|turn| !turn.is_current())
                    {
                        mgr.request_stop();
                        continue;
                    }
                }

                let blocking_app_handle = app_handle.clone();
                let blocking_ws_root = ws_root.clone();
                let batch_opt = tokio::task::spawn_blocking(move || {
                    let state = blocking_app_handle.state::<AppState>();
                    let mut workflow = state.workflow.lock().unwrap();
                    workflow.handle_tool_calls(
                        blocking_ws_root
                            .as_ref()
                            .map(std::path::Path::new)
                            .unwrap_or_else(|| std::path::Path::new(".")),
                        calls,
                        content,
                        &context,
                    )
                })
                .await
                .unwrap_or_else(|e| {
                    eprintln!("[ORCHESTRATOR] handle_tool_calls task failed: {}", e);
                    None
                });

                // Re-verify generation + stop_requested after blocking tool execution
                // so a stopped/replaced turn never installs phantom confirmation dialogs.
                if !is_turn_active(&state, orchestration_generation) {
                    let mut workflow = state.workflow.lock().unwrap();
                    let _ = workflow.take_pending();
                    break;
                }

                // Auto-execute commands (CHECK PENDING)
                let pending_opt = {
                    let mut workflow = state.workflow.lock().unwrap();
                    let has_cmds = workflow.has_pending_commands();
                    let has_changes = workflow.has_pending_changes();
                    let has_confirms = workflow.has_pending_confirms();

                    if has_cmds || has_changes || has_confirms {
                        workflow.take_pending()
                    } else {
                        None
                    }
                };

                let mut batch_to_run = None;
                let mut pending = pending_opt.or(batch_opt);
                if !external_results.is_empty() {
                    let batch =
                        pending.get_or_insert_with(|| crate::ai_workflow::PendingToolBatch {
                            calls: Vec::new(),
                            file_results: Vec::new(),
                            commands: Vec::new(),
                            changes: Vec::new(),
                            confirms: Vec::new(),
                            loop_detected: false,
                        });
                    batch.calls = all_calls;
                    batch.file_results.extend(external_results);
                }

                if let Some(batch) = pending {
                    // Check if there are actions requiring approval (commands, confirms)
                    // Note: File edits (changes) are now applied immediately and not buffered here.
                    let has_pending_actions =
                        !batch.commands.is_empty() || !batch.confirms.is_empty();

                    if !has_pending_actions {
                        // No approval needed - set batch to run and let it fall through
                        batch_to_run = Some(batch);
                    } else {
                        // If we reach here, there ARE pending items that need approval
                        // MUST go through the approval flow

                        let mut actions = Vec::new();
                        for cmd in &batch.commands {
                            if batch.file_results.iter().any(|(c, _)| c.id == cmd.call.id) {
                                continue;
                            }
                            let root_command = extract_root_command(&cmd.command);
                            let cwd_outside_workspace = is_cwd_outside_workspace(
                                ws_root.as_deref(),
                                cmd.cwd.as_deref(),
                            );
                            actions.push(crate::events::StructuredAction {
                                id: cmd.call.id.clone(),
                                command: cmd.command.clone(),
                                description: format!("Run command: {}", cmd.command),
                                action_kind: crate::events::StructuredActionKind::Command,
                                description_key: Some(
                                    "approval.runCommandDescription".to_string(),
                                ),
                                description_params: Some(std::collections::BTreeMap::from([(
                                    "command".to_string(),
                                    cmd.command.clone(),
                                )])),
                                cwd: cmd.cwd.clone(),
                                root_command,
                                cwd_outside_workspace,
                                is_generic_tool: false,
                            });
                        }
                        for conf in &batch.confirms {
                            if batch.file_results.iter().any(|(c, _)| c.id == conf.call.id) {
                                continue;
                            }
                            actions.push(crate::events::StructuredAction {
                                id: conf.call.id.clone(),
                                command: conf.tool_name.clone(),
                                description: conf.description.clone(),
                                action_kind: crate::events::StructuredActionKind::GenericTool,
                                description_key: None,
                                description_params: None,
                                cwd: None,
                                root_command: None,
                                cwd_outside_workspace: None,
                                is_generic_tool: true,
                            });
                        }

                        // Flush queued deltas before showing the confirmation dialog
                        blade_event_scheduler::flush_now_async().await;

                        // UNIFIED BLOCKING SYSTEM
                        // 1. Atomically verify this turn is still active, then install
                        //    generation-tagged pending_batch and pending_approval BEFORE
                        //    emitting REQUEST_CONFIRMATION so fast approvals never race.
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        {
                            let mgr = state.chat_manager.lock().unwrap();
                            if mgr.turn_generation != orchestration_generation
                                || mgr.stop_requested()
                            {
                                break;
                            }
                            {
                                let mut batch_guard = state.pending_batch.lock().unwrap();
                                *batch_guard = Some(crate::app_state::PendingToolBatchState {
                                    turn_generation: orchestration_generation,
                                    batch: batch.clone(),
                                });
                            }
                            {
                                let mut guard = state.pending_approval.lock().unwrap();
                                *guard = Some(crate::app_state::PendingApprovalState {
                                    turn_generation: orchestration_generation,
                                    tx,
                                });
                            }
                        }

                        // 2. Emit UI confirmation event
                        if !actions.is_empty() {
                            eprintln!(
                                "[ORCHESTRATOR] Emitting request-confirmation with {} actions",
                                actions.len()
                            );
                            for action in &actions {
                                eprintln!(
                                    "[ORCHESTRATOR]   - action: {} (id={})",
                                    action.command, action.id
                                );
                            }
                            window
                                .emit(
                                    crate::events::event_names::REQUEST_CONFIRMATION,
                                    crate::events::RequestConfirmationPayload { actions },
                                )
                                .unwrap_or_default();
                        }

                        // 3. Block until user addresses ALL items in this batch (or turn stops)
                        let _ = rx.await.unwrap_or(false);

                        // 4. Re-verify generation + stop_requested before taking the batch,
                        //    and only take a batch tagged with our own orchestration_generation.
                        if !is_turn_active(&state, orchestration_generation) {
                            let mut batch_guard = state.pending_batch.lock().unwrap();
                            if batch_guard
                                .as_ref()
                                .is_some_and(|e| e.turn_generation == orchestration_generation)
                            {
                                batch_guard.take();
                            }
                            break;
                        }

                        let updated_batch = {
                            let mut batch_guard = state.pending_batch.lock().unwrap();
                            if batch_guard
                                .as_ref()
                                .is_some_and(|e| e.turn_generation == orchestration_generation)
                            {
                                batch_guard.take().map(|e| e.batch)
                            } else {
                                None
                            }
                        };

                        batch_to_run = updated_batch;
                    }
                }

                if let Some(mut batch) = batch_to_run {
                    if !is_turn_active(&state, orchestration_generation) {
                        break;
                    }

                    post_edit_validation::augment_batch_with_validation_feedback(
                        &app_handle,
                        &mut batch,
                    )
                    .await;

                    if !is_turn_active(&state, orchestration_generation) {
                        break;
                    }

                    // Auto-open files in editor when file-modifying tools are called
                    // (read_file operations don't auto-open to avoid disruptive UX)
                    for (call, result) in &batch.file_results {
                        // Only auto-open files when the operation was successful
                        if !result.success {
                            continue;
                        }

                        let is_file_modifying_tool = matches!(
                            call.function.name.as_str(),
                            "write_file"
                                | "write_file_validated"
                                | "create_file"
                                | "replace_file_content"
                                | "apply_edit"
                                | "apply_patch"
                                | "apply_patch_validated"
                                | "edit_file"
                                | "multi_replace_file_content"
                        );

                        if is_file_modifying_tool {
                            // Extract path from tool arguments
                            if let Ok(args) = serde_json::from_str::<
                                std::collections::HashMap<String, serde_json::Value>,
                            >(&call.function.arguments)
                            {
                                if let Some(path_value) = args
                                    .get("path")
                                    .or_else(|| args.get("file_path"))
                                    .or_else(|| args.get("filepath"))
                                    .or_else(|| args.get("filename"))
                                    .or_else(|| args.get("TargetFile")) // For replace_file_content
                                    .or_else(|| args.get("target_file"))
                                {
                                    if let Some(path) = path_value.as_str() {
                                        // Convert to absolute path if relative
                                        let abs_path = if std::path::Path::new(path).is_absolute() {
                                            path.to_string()
                                        } else {
                                            let ws = state.workspace.lock().unwrap();
                                            if let Some(workspace) = &ws.workspace {
                                                workspace.join(path).to_string_lossy().to_string()
                                            } else {
                                                path.to_string()
                                            }
                                        };
                                        eprintln!(
                                            "[AUTO OPEN] Opening file in editor: {}",
                                            abs_path
                                        );
                                        window.emit("open-file", &abs_path).unwrap_or_default();
                                    }
                                }
                            }
                        }
                    }

                    // Check if user requested stop or turn was replaced — if so, don't start a new stream.
                    let (user_stopped, stale_turn) = {
                        let mgr = state.chat_manager.lock().unwrap();
                        (
                            mgr.stop_requested(),
                            mgr.turn_generation != orchestration_generation,
                        )
                    };
                    if stale_turn {
                        break;
                    } else if user_stopped {
                        eprintln!(
                            "[ORCHESTRATOR] User requested stop — skipping continue_tool_batch"
                        );
                        // Fall through to let the loop break naturally on next iteration
                    } else {
                        let stop_loop = batch.loop_detected;
                        if stop_loop {
                            eprintln!("[AGENTIC LOOP] Stopping due to loop detection");
                        }
                        match resume_after_tool_batch(
                            &state,
                            batch,
                            orchestration_generation,
                            stop_loop,
                        )
                        .await
                        {
                            Ok(true) => {
                                if !stop_loop {
                                    continue;
                                }
                            }
                            Ok(false) => break,
                            Err(err) => {
                                eprintln!("[ORCHESTRATOR] continue_tool_batch failed: {}", err);
                                crate::telegram_service::cancel_telegram_interaction();
                                save_conversation_if_generation_matches(
                                    &app_handle,
                                    orchestration_generation,
                                )
                                .await;
                                blade_event_scheduler::flush_now_async().await;
                                if is_turn_active(&state, orchestration_generation) {
                                    window
                                        .emit(
                                            crate::events::event_names::CHAT_ERROR,
                                            crate::events::ChatErrorPayload {
                                                code: "request_failed".to_string(),
                                                error: Some("Request failed".to_string()),
                                                message: Some(err.clone()),
                                                detail: Some(err),
                                                i18n_key: Some(
                                                    "chat.system.requestFailed".to_string(),
                                                ),
                                                i18n_params: None,
                                            },
                                        )
                                        .unwrap_or_default();
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    });

    Ok(())
}

fn is_turn_active(state: &AppState, orchestration_generation: uuid::Uuid) -> bool {
    let mgr = state.chat_manager.lock().unwrap();
    mgr.turn_generation == orchestration_generation && !mgr.stop_requested()
}

async fn save_conversation_if_generation_matches<R: tauri::Runtime>(
    app_handle: &tauri::AppHandle<R>,
    orchestration_generation: uuid::Uuid,
) {
    let expected_id = {
        let state = app_handle.state::<AppState>();
        let mgr = state.chat_manager.lock().unwrap();
        if mgr.turn_generation != orchestration_generation {
            return;
        }
        let conversation = state.conversation.lock().unwrap();
        conversation.metadata.id.clone()
    };
    let app_for_save = app_handle.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let state = app_for_save.state::<AppState>();
        let _ = state.with_conversation_store(|store| {
            let (delta, saved_dirty, saved_len) = {
                let conversation = state.conversation.lock().unwrap();
                if conversation.metadata.id != expected_id {
                    return Ok(());
                }
                if conversation.is_empty() && conversation.dirty_from_sequence().is_none() {
                    return Ok(());
                }
                let start = store.changed_tail_start_for_history(&conversation);
                (
                    crate::conversation_store::ConversationDelta::from_history(
                        &conversation,
                        start,
                    ),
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
            Ok(())
        });
    })
    .await;
}

async fn resume_after_tool_batch(
    state: &State<'_, AppState>,
    batch: crate::ai_workflow::PendingToolBatch,
    orchestration_generation: uuid::Uuid,
    stop_loop: bool,
) -> Result<bool, String> {
    let workspace_path = state.workspace_root();
    let pre_selection = state.selected_model.lock().unwrap().clone();
    let active_file = state.active_file.lock().unwrap().clone();
    let open_files = state.open_files.lock().unwrap().clone();

    let (is_local_mode, staged_turn_io) = tokio::task::spawn_blocking({
        let workspace_path = workspace_path.clone();
        let pre_selection = pre_selection.clone();
        move || {
            let is_local = workspace_path
                .as_ref()
                .map(|ws| {
                    let settings = project_settings::load_project_settings_or_default(ws);
                    matches!(settings.storage.mode, project_settings::StorageMode::Local)
                })
                .unwrap_or(true);
            let turn_io = pre_selection.as_ref().and_then(|sel| {
                matches!(
                    sel.provider,
                    crate::providers::ProviderId::Ollama
                        | crate::providers::ProviderId::OpenAiCompat
                )
                .then(|| {
                    crate::chat_manager::preload_turn_io(
                        sel.provider,
                        &sel.model_id_for_request,
                        workspace_path.as_ref(),
                        active_file.as_deref(),
                        Some(&open_files),
                    )
                })
            });
            (is_local, turn_io)
        }
    })
    .await
    .unwrap_or_else(|error| {
        eprintln!("[CHAT] continue batch mode task failed: {}", error);
        (true, None)
    });

    let http = state.http_client.clone();
    {
        let mut mgr = state.chat_manager.lock().unwrap();
        if mgr.turn_generation != orchestration_generation || mgr.stop_requested() {
            return Ok(false);
        }
        if stop_loop {
            mgr.agentic_loop.stop("loop detected");
        }
        let mut conversation = state.conversation.lock().unwrap();
        let config = state.config.lock().unwrap();
        let selection = state.selected_model.lock().unwrap().clone();
        if let Some(selected) = selection {
            mgr.stage_turn_io(staged_turn_io);
            if let Err(err) = mgr.continue_tool_batch(
                batch,
                &mut conversation,
                &config,
                &selected,
                workspace_path.as_ref(),
                is_local_mode,
                http,
            ) {
                mgr.abort_and_clear_turn_on_error();
                return Err(err);
            }
        } else {
            // Discovery lost every model. Let the event loop finish the turn normally.
            mgr.request_stop();
        }
    }

    // Clear approved command roots so each command batch requires fresh approval
    {
        let mut cache = state.approved_command_roots.lock().unwrap();
        cache.clear();
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::ensure_non_empty_image_prompt;

    #[test]
    fn image_only_turns_get_a_fallback_prompt() {
        let result = ensure_non_empty_image_prompt("", String::new(), 1);
        assert!(result.contains("attached 1 image"));
        assert!(result.contains("Do not treat this as an empty input"));
    }

    #[test]
    fn text_turns_do_not_get_image_only_fallback() {
        let result = ensure_non_empty_image_prompt(
            "Please inspect this",
            "Please inspect this".to_string(),
            1,
        );
        assert_eq!(result, "Please inspect this");
    }
}
