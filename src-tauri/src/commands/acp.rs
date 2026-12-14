//! Conversations run by a local ACP agent instead of Blade. Local main webview
//! only: do not add these operations to BladeIntent or the remote-control
//! dispatcher. The agent's turns never reach the native or cloud model loop.
use crate::{
    app_state::AppState,
    conversation::ConversationHistory,
    conversation_store::{ConversationDelta, ConversationExecution, StoredConversation},
    integrations::{
        acp_config::{ConfigChange, SessionConfig},
        acp_files::{WorkspaceFiles, WriteJournal},
        acp_session::{
            self, AcpEvent, AcpSession, FinishedTurn, PromptPart, SessionSetup, Sink, TurnRecorder,
        },
        acp_terminals::Terminals,
        agent_sessions::{AgentLaunch, AgentStatus, LiveAgent, TranscriptQueue},
        elicitation::ElicitationAnswer,
        runtime::{LaunchReview, LaunchedAgent},
        RuntimeError,
    },
    protocol::{ChatImage, ChatMessage, ChatRole},
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    ffi::OsString,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

const MAX_IMAGES: usize = 8;
const MAX_EARLY_EVENTS: usize = 1024;
/// How long a terminal sign-in may take.
const SIGN_IN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Records an agent's write like a native AI edit: a history snapshot first,
/// then a change the user can review and reject in the editor, which reloads.
struct AgentWriteJournal(AppHandle);

impl WriteJournal for AgentWriteJournal {
    fn record(
        &self,
        path: &std::path::Path,
        before: Option<&str>,
        write: &mut dyn FnMut() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let app = Some(&self.0);
        let tracking = crate::tools::prepare_tool_write_tracking(
            app,
            &Uuid::new_v4().to_string(),
            path,
            before.unwrap_or_default(),
        );
        let change_id = tracking
            .as_ref()
            .map(|tracking| tracking.change_id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        write()?;
        crate::tools::track_tool_write(app, path, tracking);
        crate::tools::sync_after_tool_write(app, &change_id, path, &path.to_string_lossy());
        Ok(())
    }
}

fn local_only(window: &tauri::WebviewWindow) -> Result<(), RuntimeError> {
    if window.label() != "main" {
        return Err(RuntimeError::DesktopOnly);
    }
    Ok(())
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AcpEventPayload<'a> {
    conversation_id: &'a str,
    event: &'a AcpEvent,
}

struct EventBufferState {
    conversation_id: Option<String>,
    queued: VecDeque<AcpEvent>,
    flushing: bool,
    dropped: bool,
}

/// Buffers early ACP events emitted between `AcpSession::start()` and binding
/// the conversation ID, then flushes them in strict FIFO order without holding
/// the mutex during delivery.
struct EventBuffer<F> {
    state: Mutex<EventBufferState>,
    deliver: F,
}

impl<F: Fn(&str, AcpEvent) + Send + Sync> EventBuffer<F> {
    fn new(deliver: F) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(EventBufferState {
                conversation_id: None,
                queued: VecDeque::new(),
                flushing: false,
                dropped: false,
            }),
            deliver,
        })
    }

    fn push(&self, event: AcpEvent) {
        let conversation_id = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if state.dropped {
                return;
            }
            if state.queued.len() < MAX_EARLY_EVENTS {
                state.queued.push_back(event);
            }
            if state.flushing {
                return;
            }
            let Some(id) = state.conversation_id.clone() else {
                return;
            };
            state.flushing = true;
            id
        };
        self.drain(&conversation_id);
    }

    fn bind(&self, conversation_id: String) {
        let should_drain = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if state.dropped {
                return;
            }
            state.conversation_id = Some(conversation_id.clone());
            if state.flushing || state.queued.is_empty() {
                false
            } else {
                state.flushing = true;
                true
            }
        };
        if should_drain {
            self.drain(&conversation_id);
        }
    }

    fn discard(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.dropped = true;
            state.queued.clear();
        }
    }

    fn drain(&self, conversation_id: &str) {
        loop {
            let next = {
                let Ok(mut state) = self.state.lock() else {
                    return;
                };
                if state.dropped {
                    state.queued.clear();
                    state.flushing = false;
                    return;
                }
                match state.queued.pop_front() {
                    Some(event) => event,
                    None => {
                        state.flushing = false;
                        return;
                    }
                }
            };
            (self.deliver)(conversation_id, next);
        }
    }
}

fn verify_workspace_current(
    state: &AppState,
    documents: Option<&crate::document_service::DocumentService>,
) -> Result<(), String> {
    let Some(documents) = documents else {
        return Ok(());
    };
    if documents.cancellation().is_cancelled() {
        return Err("Workspace changed".to_string());
    }
    let current = state
        .document_service()
        .map_err(|_| "Workspace changed".to_string())?;
    if current.identity() != documents.identity() {
        return Err("Workspace changed".to_string());
    }
    Ok(())
}

/// Appends to the conversation's transcript: through the live history when it
/// is the active conversation, otherwise straight to the store. When
/// `documents` is provided, refuses to persist if the workspace has retired.
fn record_for_workspace(
    app: &AppHandle,
    documents: Option<&crate::document_service::DocumentService>,
    conversation_id: &str,
    message: ChatMessage,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    verify_workspace_current(&state, documents)?;
    state.with_conversation_store(|store| {
        verify_workspace_current(&state, documents)?;
        let mut message = Some(message);
        let delta = {
            let mut conversation = state
                .conversation
                .lock()
                .map_err(|_| "Conversation unavailable".to_string())?;
            if conversation.metadata.id == conversation_id {
                conversation.push(message.take().expect("message"));
                let start = store.changed_tail_start_for_history(&conversation);
                Some(ConversationDelta::from_history(&conversation, start))
            } else {
                None
            }
        };
        match (delta, message) {
            (Some(delta), _) => store.save_delta(delta),
            (None, Some(message)) => store.append_message(conversation_id, &message.into()),
            (None, None) => Ok(()),
        }
    })
}

fn rollback_from_history(
    history: &mut ConversationHistory,
    conversation_id: &str,
    message_id: &str,
) -> bool {
    if history.metadata.id != conversation_id {
        return false;
    }
    let last_matches = history
        .messages_ref()
        .last()
        .and_then(|last| last.id.as_deref())
        == Some(message_id);
    if !last_matches {
        return false;
    }
    let len = history.len();
    history.truncate(len - 1);
    true
}

fn rollback_stored_conversation(
    store: &mut crate::conversation_store::ConversationStore,
    conversation_id: &str,
    message_id: &str,
) -> Result<bool, String> {
    let stored = store.load_conversation(conversation_id)?;
    let mut history = ConversationHistory::from_stored(stored);
    if !rollback_from_history(&mut history, conversation_id, message_id) {
        return Ok(false);
    }
    let start = store.changed_tail_start_for_history(&history);
    let delta = ConversationDelta::from_history(&history, start);
    store.save_delta(delta)?;
    Ok(true)
}

fn rollback_user_message(
    app: &AppHandle,
    documents: Option<&crate::document_service::DocumentService>,
    conversation_id: &str,
    message_id: &str,
) {
    let state = app.state::<AppState>();
    if verify_workspace_current(&state, documents).is_err() {
        return;
    }
    let _ = state.with_conversation_store(|store| {
        verify_workspace_current(&state, documents)?;
        let (is_active, delta) = {
            let mut conversation = state
                .conversation
                .lock()
                .map_err(|_| "Conversation unavailable".to_string())?;
            if conversation.metadata.id == conversation_id {
                let delta = if rollback_from_history(&mut conversation, conversation_id, message_id)
                {
                    let start = store.changed_tail_start_for_history(&conversation);
                    Some(ConversationDelta::from_history(&conversation, start))
                } else {
                    None
                };
                (true, delta)
            } else {
                (false, None)
            }
        };
        if let Some(delta) = delta {
            store.save_delta(delta)?;
        } else if !is_active {
            // The user switched conversations while `prompt()` failed; clean up
            // the trailing rejected message in the original conversation on disk
            // without touching the newly loaded active conversation.
            let _ = rollback_stored_conversation(store, conversation_id, message_id);
        }
        Ok(())
    });
}

fn finished_message(finished: FinishedTurn) -> ChatMessage {
    let mut message = ChatMessage::new(ChatRole::Assistant, finished.text);
    if !finished.reasoning.is_empty() {
        message.reasoning = Some(finished.reasoning);
    }
    message.agent_activity = Some(finished.activity);
    message
}

fn enqueue_record_turn(
    queue: &TranscriptQueue,
    app: &AppHandle,
    documents: Arc<crate::document_service::DocumentService>,
    conversation_id: String,
    finished: FinishedTurn,
) {
    let app = app.clone();
    queue.enqueue(move || {
        if let Err(error) = record_for_workspace(
            &app,
            Some(&documents),
            &conversation_id,
            finished_message(finished),
        ) {
            eprintln!("[ACP] Failed to save the agent's turn: {error}");
        }
    });
}

async fn abandon_live_agent(app: &AppHandle, live: Arc<LiveAgent>) {
    let abandoned = live
        .recorder
        .lock()
        .ok()
        .and_then(|mut recorder| recorder.abandon(&live.name));
    live.close();
    if let Some(finished) = abandoned {
        let app = app.clone();
        let conversation_id = live.conversation_id.clone();
        let documents = live.launch.as_ref().map(|launch| launch.documents.clone());
        let result = live
            .transcript_queue
            .run(move || {
                record_for_workspace(
                    &app,
                    documents.as_deref(),
                    &conversation_id,
                    finished_message(finished),
                )
            })
            .await;
        if let Ok(Err(error)) = result {
            eprintln!("[ACP] Failed to save the interrupted turn: {error}");
        }
    }
}

/// Ends the live agent session unless it belongs to `keep`. A turn still
/// running is saved as cancelled first, into its own conversation, on the
/// blocking pool via the session's ordered transcript queue.
pub(crate) async fn end_agent_session_unless(app: &AppHandle, keep: Option<&str>) {
    let state = app.state::<AppState>();
    let Some(live) = state.integrations.agents.take_unless(keep) else {
        return;
    };
    abandon_live_agent(app, live).await;
}

#[tauri::command]
pub async fn prepare_acp_conversation(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    integration_id: Uuid,
    expected_revision: String,
    workspace_path: String,
) -> Result<LaunchReview, RuntimeError> {
    local_only(&window)?;
    let documents = state
        .document_service()
        .map_err(|_| RuntimeError::WorkspaceChanged)?;
    let runtime = state.integrations.clone();
    let preparation = tokio::task::spawn_blocking(move || {
        let root =
            std::fs::canonicalize(workspace_path).map_err(|_| RuntimeError::WorkspaceChanged)?;
        if root != documents.workspace_root() {
            return Err(RuntimeError::WorkspaceChanged);
        }
        runtime.prepare_agent(integration_id, expected_revision, &documents)
    });
    tokio::time::timeout(std::time::Duration::from_secs(20), preparation)
        .await
        .map_err(|_| RuntimeError::TimedOut)?
        .map_err(|_| RuntimeError::LaunchFailed)?
}

/// Updates the active conversation's agent record and saves it, refusing to
/// persist if the originating workspace has retired.
fn save_execution(
    app: &AppHandle,
    documents: Option<&crate::document_service::DocumentService>,
    conversation_id: &str,
    update: impl FnOnce(&mut ConversationExecution),
) -> Result<(), RuntimeError> {
    let state = app.state::<AppState>();
    verify_workspace_current(&state, documents).map_err(|_| RuntimeError::WorkspaceChanged)?;
    state
        .with_conversation_store(|store| {
            verify_workspace_current(&state, documents)?;
            let delta = {
                let mut conversation = state
                    .conversation
                    .lock()
                    .map_err(|_| "Conversation unavailable".to_string())?;
                if conversation.metadata.id != conversation_id {
                    return Err("Conversation changed".to_string());
                }
                let Some(execution) = conversation.metadata.execution.as_mut() else {
                    return Err("Not an agent conversation".to_string());
                };
                update(execution);
                let start = store.changed_tail_start_for_history(&conversation);
                ConversationDelta::from_history(&conversation, start)
            };
            store.save_delta(delta)
        })
        .map_err(|_| RuntimeError::ConnectionNotReady)
}

fn apply_reconnect_execution(
    execution: &mut ConversationExecution,
    agent_name: String,
    session_id: Option<String>,
    snapshot: &acp_session::AgentSnapshot,
) {
    execution.agent_name = agent_name;
    // Preserve the existing stored `external_session_id` while awaiting auth
    // (`session_id.is_none()`) so completing sign-in can resume/load it.
    if let Some(session_id) = session_id {
        execution.external_session_id = Some(session_id);
    }
    execution.protocol_version = snapshot.protocol_version;
    execution.capabilities = serde_json::to_value(snapshot).unwrap_or_default();
}

/// The stored agent conversation to reconnect: the active one, run by an
/// agent and without a live session.
fn stored_execution(
    state: &AppState,
    conversation_id: &str,
) -> Result<ConversationExecution, RuntimeError> {
    if state.integrations.agents.bound(conversation_id).is_ok() {
        return Err(RuntimeError::Busy);
    }
    let conversation = state.conversation.lock().map_err(|_| RuntimeError::Busy)?;
    if conversation.metadata.id != conversation_id {
        return Err(RuntimeError::ConnectionNotReady);
    }
    conversation
        .metadata
        .execution
        .clone()
        .filter(|execution| execution.kind == "acp")
        .ok_or(RuntimeError::InvalidArguments)
}

/// Starts the approved agent and a new conversation that it owns; the
/// previous conversation is saved and any previous agent session ends. With
/// `conversation_id`, the agent instead reconnects to that stored conversation
/// and continues its earlier session when it can.
#[tauri::command]
pub async fn start_acp_conversation(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    ticket_id: Uuid,
    conversation_id: Option<String>,
) -> Result<AgentStatus, RuntimeError> {
    local_only(&window)?;
    let documents = state
        .document_service()
        .map_err(|_| RuntimeError::WorkspaceChanged)?;
    let stored = conversation_id
        .as_deref()
        .map(|id| stored_execution(&state, id))
        .transpose()?;
    let launched = state
        .integrations
        .launch_agent(ticket_id, documents.clone())
        .await?;
    if let Some(stored) = &stored {
        if stored.agent_id != launched.integration.to_string()
            || stored.workspace_id != launched.workspace.workspace_id
        {
            launched.process.shutdown().await;
            return Err(RuntimeError::InvalidArguments);
        }
    }
    let reconnect = conversation_id.map(|conversation_id| Reconnect {
        conversation_id,
        resume: stored.and_then(|stored| stored.external_session_id),
    });
    connect(&app, documents, launched, reconnect).await
}

/// The active stored conversation a started agent continues.
struct Reconnect {
    conversation_id: String,
    resume: Option<String>,
}

/// Opens the started agent's session and binds it to a new conversation, or
/// to the one it reconnects to. Any previous agent session ends.
async fn connect(
    app: &AppHandle,
    documents: Arc<crate::document_service::DocumentService>,
    launched: LaunchedAgent,
    reconnect: Option<Reconnect>,
) -> Result<AgentStatus, RuntimeError> {
    let state = app.state::<AppState>();
    // Serialize concurrent `connect()` attempts so overlapping launches never
    // race past teardown and overwrite each other.
    let _connecting = tokio::select! {
        biased;
        _ = launched.workspace_cancel.cancelled() => {
            launched.process.shutdown().await;
            return Err(RuntimeError::WorkspaceChanged);
        }
        _ = launched.cancel.cancelled() => {
            launched.process.shutdown().await;
            return Err(RuntimeError::Cancelled);
        }
        guard = state.integrations.agents.lock_connect() => guard,
    };

    let recorder: Arc<Mutex<TurnRecorder>> = Arc::default();
    let transcript_queue = TranscriptQueue::new();
    let event_buffer = {
        let app = app.clone();
        let recorder = recorder.clone();
        let transcript_queue = transcript_queue.clone();
        let documents = documents.clone();
        let name = launched.name.clone();
        EventBuffer::new(move |conversation_id: &str, event: AcpEvent| {
            let _ = app.emit(
                crate::events::event_names::ACP_EVENT,
                AcpEventPayload {
                    conversation_id,
                    event: &event,
                },
            );
            let finished = recorder
                .lock()
                .ok()
                .and_then(|mut recorder| recorder.observe(&event, &name));
            if let Some(finished) = finished {
                enqueue_record_turn(
                    &transcript_queue,
                    &app,
                    documents.clone(),
                    conversation_id.to_owned(),
                    finished,
                );
            }
        })
    };
    let sink: Sink = {
        let event_buffer = event_buffer.clone();
        Arc::new(move |event: AcpEvent| event_buffer.push(event))
    };
    let workspace_cancel = launched.workspace_cancel.clone();
    let started = tokio::select! {
        biased;
        _ = workspace_cancel.cancelled() => Err(RuntimeError::WorkspaceChanged),
        _ = launched.cancel.cancelled() => Err(RuntimeError::Cancelled),
        started = AcpSession::start(
            launched.read,
            launched.write,
            SessionSetup {
                cwd: documents.workspace_root().to_path_buf(),
                mcp_servers: launched.forwarding.servers.clone(),
                files: Some(Arc::new(WorkspaceFiles::new(
                    documents.clone(),
                    Arc::new(AgentWriteJournal(app.clone())),
                ))),
                terminals: Some(Arc::new(Terminals::new(
                    documents.workspace_root().to_path_buf(),
                    launched.environment.clone(),
                ))),
                resume: reconnect
                    .as_ref()
                    .and_then(|reconnect| reconnect.resume.clone()),
                terminal_login: true,
            },
            sink,
        ) => started,
    };
    let started = match started {
        Ok(started) => started,
        Err(error) => {
            event_buffer.discard();
            launched.process.shutdown().await;
            return Err(error);
        }
    };

    end_agent_session_unless(app, None).await;
    let saved = match reconnect.map(|reconnect| reconnect.conversation_id) {
        Some(conversation_id) => {
            let blocking_app = app.clone();
            let blocking_docs = documents.clone();
            let id = conversation_id.clone();
            let name = launched.name.clone();
            let session_id = started.session_id.clone();
            let snapshot = started.session.snapshot.clone();
            tokio::task::spawn_blocking(move || {
                save_execution(&blocking_app, Some(&blocking_docs), &id, |execution| {
                    apply_reconnect_execution(execution, name, session_id, &snapshot);
                })
            })
            .await
            .map_err(|_| RuntimeError::ProtocolFailed)
            .and_then(|saved| saved)
            .map(|()| conversation_id)
        }
        None => {
            crate::commands::chat::graceful_close_active_chat_session(state.inner()).await;
            create_conversation(
                app,
                documents.clone(),
                ConversationExecution {
                    kind: "acp".into(),
                    agent_id: launched.integration.to_string(),
                    agent_name: launched.name.clone(),
                    external_session_id: started.session_id.clone(),
                    workspace_id: launched.workspace.workspace_id.clone(),
                    protocol_version: started.session.snapshot.protocol_version,
                    capabilities: serde_json::to_value(&*started.session.snapshot)
                        .unwrap_or_default(),
                },
            )
            .await
        }
    };
    let conversation_id = match saved {
        Ok(conversation_id) => conversation_id,
        Err(error) => {
            event_buffer.discard();
            started.session.close();
            launched.process.shutdown().await;
            return Err(error);
        }
    };
    let forwarding = launched
        .forwarding
        .view_for(|server| acp_session::supports(&started.session.snapshot, server));
    let live = LiveAgent::new(
        conversation_id.clone(),
        launched.integration,
        launched.name,
        started.session,
        started.session_id,
        recorder,
        transcript_queue,
        forwarding,
        Some(AgentLaunch {
            documents,
            command: launched.command,
            environment: launched.environment,
            approval: launched.approval,
        }),
    );
    if let Err(error) = state.integrations.verify_agent_policy(live.clone()).await {
        event_buffer.discard();
        live.close();
        launched.process.shutdown().await;
        return Err(error);
    }
    if launched.cancel.is_cancelled() {
        event_buffer.discard();
        live.close();
        launched.process.shutdown().await;
        return Err(RuntimeError::Cancelled);
    }
    let status = live.status();
    state.integrations.watch_agent_policy(live.clone());
    if let Some(previous) =
        state
            .integrations
            .agents
            .install(live, launched.process, workspace_cancel)
    {
        abandon_live_agent(app, previous).await;
    }
    // Bind and flush any early events (e.g. TitleChanged / Usage / Permission /
    // Elicitation) emitted during `session/load` or right after `session/new`.
    event_buffer.bind(conversation_id);
    Ok(status)
}

/// Saves the active conversation and makes a new one the agent owns.
async fn create_conversation(
    app: &AppHandle,
    documents: Arc<crate::document_service::DocumentService>,
    execution: ConversationExecution,
) -> Result<String, RuntimeError> {
    let model_id = format!("acp:{}", execution.agent_id);
    let blocking_app = app.clone();
    let blocking_docs = documents.clone();
    let metadata = tokio::task::spawn_blocking(move || {
        let state = blocking_app.state::<AppState>();
        verify_workspace_current(&state, Some(&blocking_docs))?;
        state.with_conversation_store(|store| {
            verify_workspace_current(&state, Some(&blocking_docs))?;
            let delta = {
                let conversation = state.conversation.lock().unwrap();
                (!conversation.is_empty()).then(|| {
                    let start = store.changed_tail_start_for_history(&conversation);
                    ConversationDelta::from_history(&conversation, start)
                })
            };
            if let Some(delta) = delta {
                store.save_delta(delta)?;
            }
            store.create_conversation(model_id, Some(execution))
        })
    })
    .await
    .map_err(|_| RuntimeError::ProtocolFailed)
    .and_then(|created| created.map_err(|_| RuntimeError::ProtocolFailed))?;
    let state = app.state::<AppState>();
    verify_workspace_current(&state, Some(&documents))
        .map_err(|_| RuntimeError::WorkspaceChanged)?;
    let conversation_id = metadata.id.clone();
    *state.conversation.lock().map_err(|_| RuntimeError::Busy)? =
        ConversationHistory::from_stored(StoredConversation {
            metadata,
            messages: Vec::new(),
        });
    Ok(conversation_id)
}

/// The live agent session of a conversation, if it has one.
#[tauri::command]
pub fn get_acp_conversation(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
) -> Result<Option<AgentStatus>, RuntimeError> {
    local_only(&window)?;
    Ok(state
        .integrations
        .agents
        .bound(&conversation_id)
        .ok()
        .map(|live| live.status()))
}

async fn active(state: &AppState, conversation_id: &str) -> Result<Arc<LiveAgent>, RuntimeError> {
    let is_active = state
        .conversation
        .lock()
        .map_err(|_| RuntimeError::Busy)?
        .metadata
        .id
        == conversation_id;
    if !is_active {
        return Err(RuntimeError::ConnectionNotReady);
    }
    let live = state.integrations.agents.bound(conversation_id)?;
    if let Err(error) = state.integrations.verify_agent_policy(live.clone()).await {
        live.close_with_error(error);
        return Err(error);
    }
    Ok(live)
}

/// Sends the user's message to the agent and returns the turn number.
#[tauri::command]
pub async fn send_acp_prompt(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
    text: String,
    images: Option<Vec<ChatImage>>,
) -> Result<u64, RuntimeError> {
    local_only(&window)?;
    let live = active(&state, &conversation_id).await?;
    let _sending = live.prompt_lock.try_lock().map_err(|_| RuntimeError::Busy)?;
    if !live.status().ready {
        return Err(RuntimeError::AuthenticationRequired);
    }
    if live.session.is_prompting() {
        return Err(RuntimeError::Busy);
    }
    let images = images.unwrap_or_default();
    if text.trim().is_empty() || images.len() > MAX_IMAGES {
        return Err(RuntimeError::InvalidArguments);
    }
    let mut parts = vec![PromptPart::Text(text.clone())];
    parts.extend(images.iter().map(|image| PromptPart::Image {
        mime_type: image.mime_type.clone(),
        data: image.data.clone(),
    }));
    // Validate capabilities and payload limits before persisting the user message.
    acp_session::validate_prompt(&parts, &live.session.snapshot)?;
    let prompt_text = text.clone();
    let prompt_images = images.clone();
    let mut message = ChatMessage::new(ChatRole::User, text);
    if !images.is_empty() {
        message.images = Some(images);
    }
    let message_id = message.id.clone();
    let documents = live.launch.as_ref().map(|launch| launch.documents.clone());
    let record_app = app.clone();
    let record_docs = documents.clone();
    let record_id = conversation_id.clone();
    live.transcript_queue
        .run(move || record_for_workspace(&record_app, record_docs.as_deref(), &record_id, message))
        .await?
        .map_err(|_| RuntimeError::Busy)?;
    match live.session.prompt(parts).await {
        Ok(turn) => {
            if let Ok(mut recorder) = live.recorder.lock() {
                recorder.record_prompt(turn, prompt_text, prompt_images);
            }
            Ok(turn)
        }
        Err(error) => {
            // The agent never saw it; take it back out of the transcript through
            // the same ordered queue so rollbacks never race other writes or
            // touch a newly switched conversation.
            if let Some(message_id) = message_id {
                let rollback_app = app.clone();
                let rollback_docs = documents;
                let rollback_id = conversation_id;
                let _ = live
                    .transcript_queue
                    .run(move || {
                        rollback_user_message(
                            &rollback_app,
                            rollback_docs.as_deref(),
                            &rollback_id,
                            &message_id,
                        );
                    })
                    .await;
            }
            Err(error)
        }
    }
}

#[tauri::command]
pub async fn cancel_acp_turn(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
) -> Result<(), RuntimeError> {
    local_only(&window)?;
    let live = state.integrations.agents.bound(&conversation_id)?;
    live.session.cancel().await
}

/// The user's choice for one of the agent's permission requests: one of the
/// agent's own option IDs, or `None` to cancel the request.
#[tauri::command]
pub async fn respond_acp_permission(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
    request_id: Uuid,
    option_id: Option<String>,
) -> Result<(), RuntimeError> {
    local_only(&window)?;
    if state.remote_control.is_configured().await && option_id.is_some() {
        return Err(RuntimeError::PermissionDenied);
    }
    let live = active(&state, &conversation_id).await?;
    live.session.answer_permission(request_id, option_id).await
}

/// Changes one of the session settings the agent offered (model, effort,
/// mode…) and returns the agent's full new state.
#[tauri::command]
pub async fn set_acp_config(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
    change: ConfigChange,
) -> Result<SessionConfig, RuntimeError> {
    local_only(&window)?;
    let live = active(&state, &conversation_id).await?;
    live.session.configure(change).await
}

/// Runs one of the agent's own sign-in methods, then creates its session.
#[tauri::command]
pub async fn authenticate_acp_agent(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
    method_id: String,
) -> Result<AgentStatus, RuntimeError> {
    local_only(&window)?;
    let live = active(&state, &conversation_id).await?;
    let _signing_in = live.begin_sign_in().ok_or(RuntimeError::Busy)?;
    let session_id = live.session.authenticate(method_id).await?;
    if let Ok(mut current) = live.session_id.lock() {
        *current = Some(session_id.clone());
    }
    let documents = live.launch.as_ref().map(|launch| launch.documents.clone());
    // The conversation keeps the session even if saving fails now; the
    // agent's next turn saves it again.
    let _ = tokio::task::spawn_blocking(move || {
        save_execution(&app, documents.as_deref(), &conversation_id, |execution| {
            execution.external_session_id = Some(session_id)
        })
    })
    .await;
    Ok(live.status())
}

/// The user's answer to the agent's request for input. Accepting a URL
/// request opens it in the browser first.
#[tauri::command]
pub async fn respond_acp_elicitation(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
    request_id: Uuid,
    answer: ElicitationAnswer,
    content: Option<serde_json::Value>,
) -> Result<(), RuntimeError> {
    use tauri_plugin_opener::OpenerExt;
    local_only(&window)?;
    if state.remote_control.is_configured().await && answer == ElicitationAnswer::Accept {
        return Err(RuntimeError::PermissionDenied);
    }
    let live = active(&state, &conversation_id).await?;
    live.session
        .answer_elicitation(request_id, answer, content, move |url| {
            app.opener()
                .open_url(url, None::<&str>)
                .map_err(|_| RuntimeError::LaunchFailed)
        })
        .await
}

/// One word of a command line as the terminal shows it: quoted when needed,
/// with control characters replaced.
fn shown_word(word: &str) -> String {
    let word: String = word
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+".contains(c))
    {
        word
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

fn merge_login_env(
    mut environment: Vec<(OsString, OsString)>,
    overrides: impl IntoIterator<Item = (String, String)>,
) -> Vec<(OsString, OsString)> {
    for (key, value) in overrides {
        #[cfg(windows)]
        environment.retain(|(name, _)| {
            !name
                .to_str()
                .is_some_and(|existing| existing.eq_ignore_ascii_case(&key))
        });
        #[cfg(not(windows))]
        environment.retain(|(name, _)| name.as_os_str() != std::ffi::OsStr::new(&key));
        environment.push((key.into(), value.into()));
    }
    environment
}

/// Ensures a login PTY and its process group are removed and terminated even
/// if the sign-in future is cancelled or dropped early.
struct LoginTerminalGuard<'a> {
    terminals: &'a crate::terminal::TerminalManager,
    id: String,
    armed: bool,
}

impl<'a> LoginTerminalGuard<'a> {
    fn new(terminals: &'a crate::terminal::TerminalManager, id: String) -> Self {
        Self {
            terminals,
            id,
            armed: true,
        }
    }

    fn close_now(mut self) {
        self.armed = false;
        crate::terminal::close_login_terminal(self.terminals, &self.id);
    }
}

impl Drop for LoginTerminalGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            crate::terminal::close_login_terminal(self.terminals, &self.id);
        }
    }
}

/// Signs in through the agent's own program, run in a terminal the agent view
/// shows as `terminal_id`. When it exits successfully the agent is started
/// again under the same approval, in the same conversation, and its new
/// status is returned.
#[tauri::command]
pub async fn sign_in_acp_agent_in_terminal(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    terminals: tauri::State<'_, crate::terminal::TerminalManager>,
    conversation_id: String,
    method_id: String,
    terminal_id: String,
) -> Result<AgentStatus, RuntimeError> {
    local_only(&window)?;
    if !terminal_id.starts_with("acp-sign-in-")
        || terminal_id.len() > 64
        || !terminal_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(RuntimeError::InvalidArguments);
    }
    let live = active(&state, &conversation_id).await?;
    if live.status().ready {
        return Err(RuntimeError::Busy);
    }
    let login = live
        .session
        .snapshot
        .auth_methods
        .iter()
        .find(|method| method.id == method_id)
        .and_then(|method| method.login.clone())
        .ok_or(RuntimeError::InvalidArguments)?;
    let launch = live
        .launch
        .as_ref()
        .ok_or(RuntimeError::UnsupportedTransport)?;
    let _signing_in = live.begin_sign_in().ok_or(RuntimeError::Busy)?;
    let documents = state
        .document_service()
        .map_err(|_| RuntimeError::WorkspaceChanged)?;
    let mut args = launch.command.args.clone();
    args.extend(login.args);
    let environment = merge_login_env(launch.environment.clone(), login.env);
    let line = std::iter::once(launch.command.executable.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|word| shown_word(&word))
        .collect::<Vec<_>>()
        .join(" ");
    let exited = crate::terminal::spawn_login_terminal(
        &app,
        &terminals,
        terminal_id.clone(),
        &launch.command.executable,
        &args,
        &launch.command.cwd,
        &environment,
        format!("\x1b[2m$ {line}\x1b[0m\r\n"),
    )
    .map_err(|_| RuntimeError::LaunchFailed)?;
    let guard = LoginTerminalGuard::new(&terminals, terminal_id);
    let signed_in = tokio::select! {
        exited = exited => exited.unwrap_or(false),
        _ = live.session.finished() => false,
        _ = tokio::time::sleep(SIGN_IN_TIMEOUT) => false,
    };
    guard.close_now();
    if !signed_in {
        return Err(RuntimeError::AuthorizationFailed);
    }
    let current = active(&state, &conversation_id).await?;
    if current.id != live.id {
        return Err(RuntimeError::ConnectionNotReady);
    }
    if current.status().ready {
        return Err(RuntimeError::Busy);
    }
    let resume = state
        .conversation
        .lock()
        .ok()
        .filter(|conversation| conversation.metadata.id == conversation_id)
        .and_then(|conversation| {
            conversation
                .metadata
                .execution
                .as_ref()
                .and_then(|execution| execution.external_session_id.clone())
        });
    let launched = state
        .integrations
        .relaunch_agent(&launch.approval, documents.clone())
        .await?;
    connect(
        &app,
        documents,
        launched,
        Some(Reconnect {
            conversation_id,
            resume,
        }),
    )
    .await
}

#[tauri::command]
pub async fn close_acp_conversation(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    conversation_id: String,
) -> Result<(), RuntimeError> {
    local_only(&window)?;
    if state.integrations.agents.bound(&conversation_id).is_ok() {
        end_agent_session_unless(&app, None).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation_store::ConversationStore;
    use crate::integrations::acp_session::AgentSnapshot;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn event_buffer_queues_early_events_and_flushes_in_fifo_order() {
        let delivered: Arc<Mutex<Vec<(String, AcpEvent)>>> = Arc::default();
        let seen = delivered.clone();
        let buffer = EventBuffer::new(move |conv_id: &str, event: AcpEvent| {
            seen.lock().unwrap().push((conv_id.to_owned(), event));
        });

        buffer.push(AcpEvent::TitleChanged {
            title: Some("First".into()),
        });
        buffer.push(AcpEvent::Usage {
            used: 10,
            size: 100,
        });
        assert!(delivered.lock().unwrap().is_empty());

        buffer.bind("conv-1".into());
        buffer.push(AcpEvent::TitleChanged {
            title: Some("After".into()),
        });

        let events = delivered.lock().unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].0, "conv-1");
        assert_eq!(
            events[0].1,
            AcpEvent::TitleChanged {
                title: Some("First".into())
            }
        );
        assert_eq!(
            events[1].1,
            AcpEvent::Usage {
                used: 10,
                size: 100
            }
        );
        assert_eq!(
            events[2].1,
            AcpEvent::TitleChanged {
                title: Some("After".into())
            }
        );

        // Discarded buffers drop queued and future events.
        let dropped_seen: Arc<AtomicUsize> = Arc::default();
        let dropped_count = dropped_seen.clone();
        let discarded = EventBuffer::new(move |_: &str, _: AcpEvent| {
            dropped_count.fetch_add(1, Ordering::AcqRel);
        });
        discarded.push(AcpEvent::Usage { used: 1, size: 2 });
        discarded.discard();
        discarded.bind("conv-2".into());
        discarded.push(AcpEvent::Usage { used: 3, size: 4 });
        assert_eq!(dropped_seen.load(Ordering::Acquire), 0);
    }

    #[test]
    fn reconnect_requiring_auth_preserves_stored_external_session_id() {
        let mut execution = ConversationExecution {
            kind: "acp".into(),
            agent_id: "agent-1".into(),
            agent_name: "Old".into(),
            external_session_id: Some("earlier-session".into()),
            workspace_id: "ws-1".into(),
            protocol_version: 1,
            capabilities: serde_json::Value::Null,
        };
        let snapshot = AgentSnapshot {
            protocol_version: 1,
            agent: None,
            load_session: true,
            resume_session: true,
            close_session: false,
            list_sessions: false,
            logout: false,
            prompt_image: true,
            prompt_audio: false,
            prompt_embedded_context: false,
            mcp_http: false,
            mcp_sse: false,
            auth_methods: Vec::new(),
        };

        // Reconnect hits AUTH_REQUIRED (`session_id == None`): must NOT wipe `external_session_id`.
        apply_reconnect_execution(&mut execution, "Agent".into(), None, &snapshot);
        assert_eq!(
            execution.external_session_id.as_deref(),
            Some("earlier-session")
        );
        assert_eq!(execution.agent_name, "Agent");

        // Once authenticated with a new/resumed session ID, update it.
        apply_reconnect_execution(
            &mut execution,
            "Agent".into(),
            Some("resumed-session".into()),
            &snapshot,
        );
        assert_eq!(
            execution.external_session_id.as_deref(),
            Some("resumed-session")
        );
    }

    #[tokio::test]
    async fn transcript_queue_serializes_turn_completion_before_next_prompt() {
        let queue = TranscriptQueue::new();
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::default();
        let l1 = log.clone();
        queue.enqueue(move || {
            // Simulate slow disk write for Turn 1 assistant reply.
            std::thread::sleep(Duration::from_millis(40));
            l1.lock().unwrap().push("A1");
        });
        let l2 = log.clone();
        queue
            .run(move || {
                l2.lock().unwrap().push("U2");
            })
            .await
            .unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["A1", "U2"]);
    }

    #[test]
    fn rollback_only_removes_matching_tail_and_cleans_inactive_conversation_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ConversationStore::new(dir.path().to_path_buf()).unwrap();
        let meta = store.create_conversation("acp:agent-1".into(), None).unwrap();
        let conv_id = meta.id.clone();

        let u1 = ChatMessage::new(ChatRole::User, "first".into());
        let u2 = ChatMessage::new(ChatRole::User, "failed".into());
        let u2_id = u2.id.clone().unwrap();

        let mut history = ConversationHistory::from_stored(StoredConversation {
            metadata: meta,
            messages: Vec::new(),
        });
        history.push(u1);
        history.push(u2);
        let delta = ConversationDelta::from_history(&history, 0);
        store.save_delta(delta).unwrap();

        // Rollback against a different conversation ID must NOT touch `history`.
        assert!(!rollback_from_history(&mut history, "other-conv", &u2_id));
        assert_eq!(history.len(), 2);

        // Inactive-conversation rollback removes the trailing failed message from disk.
        assert!(rollback_stored_conversation(&mut store, &conv_id, &u2_id).unwrap());
        let reloaded = store.load_conversation(&conv_id).unwrap();
        assert_eq!(reloaded.messages.len(), 1);
        assert_eq!(reloaded.messages[0].content, "first");

        // Active rollback pops only when the tail ID matches.
        assert!(rollback_from_history(&mut history, &conv_id, &u2_id));
        assert_eq!(history.len(), 1);
        assert!(!rollback_from_history(&mut history, &conv_id, &u2_id));
    }

    #[test]
    fn merge_login_env_replaces_existing_keys_without_duplicates() {
        let base = vec![
            (OsString::from("FOO"), OsString::from("old")),
            (OsString::from("KEEP"), OsString::from("1")),
        ];
        let merged = merge_login_env(
            base,
            vec![("FOO".into(), "new".into()), ("BAR".into(), "2".into())],
        );
        assert_eq!(merged.len(), 3);
        assert!(merged.contains(&(OsString::from("FOO"), OsString::from("new"))));
        assert!(merged.contains(&(OsString::from("KEEP"), OsString::from("1"))));
        assert!(merged.contains(&(OsString::from("BAR"), OsString::from("2"))));
    }
}
