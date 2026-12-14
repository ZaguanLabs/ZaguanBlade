use crate::ai_workflow::AiWorkflow;
use crate::chat_manager::ChatManager;
use crate::config::{self, ApiConfig};
use crate::conversation::ConversationHistory;
use crate::conversation_store;
use crate::ephemeral_documents;
use crate::feature_flags::FeatureFlags;
use crate::uncommitted_changes::UncommittedChangeTracker;
use crate::warmup;
use crate::workspace_manager::WorkspaceManager;
use crate::worktree::WorktreeStore;
use crate::ws_connection_manager::WsConnectionManager;
use notify::RecommendedWatcher;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU64},
    Arc, Mutex, RwLock,
};

fn project_data_root(workspace_root: Option<&PathBuf>) -> PathBuf {
    workspace_root
        .cloned()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".zblade")
}

fn get_or_try_init_arc<T>(
    slot: &RwLock<Option<Arc<T>>>,
    resource_name: &str,
    initialize: impl FnOnce() -> Result<T, String>,
) -> Result<Arc<T>, String> {
    if let Some(value) = slot
        .read()
        .map_err(|error| format!("Failed to lock {}: {}", resource_name, error))?
        .clone()
    {
        return Ok(value);
    }

    // Initialization must happen while the write lock is held. Creating the
    // value before taking this lock allows concurrent callers to both observe
    // `None` and run side-effectful initialization against the same resource.
    let mut guard = slot
        .write()
        .map_err(|error| format!("Failed to write {}: {}", resource_name, error))?;
    if let Some(value) = guard.clone() {
        return Ok(value);
    }

    let value = Arc::new(initialize()?);
    *guard = Some(value.clone());
    Ok(value)
}

pub struct PendingToolBatchState {
    pub turn_generation: uuid::Uuid,
    pub batch: crate::ai_workflow::PendingToolBatch,
}

pub struct PendingApprovalState {
    pub turn_generation: uuid::Uuid,
    pub tx: tokio::sync::oneshot::Sender<bool>,
}

pub struct AppState {
    pub integrations: Arc<crate::integrations::runtime::IntegrationRuntime>,
    pub http_client: reqwest::Client,
    pub chat_manager: Mutex<ChatManager>,
    pub conversation: Mutex<ConversationHistory>,
    pub conversation_store: Mutex<Option<conversation_store::ConversationStore>>,
    pub workspace: Mutex<WorkspaceManager>,
    pub config: Mutex<ApiConfig>,
    pub config_write_lock: tokio::sync::Mutex<()>,
    pub api_key_from_env: AtomicBool,
    pub workflow: Mutex<AiWorkflow>,

    pub pending_approval: Mutex<Option<PendingApprovalState>>,
    pub sso_cancel: Mutex<Option<(u64, tokio_util::sync::CancellationToken)>>,
    pub sso_generation: AtomicU64,
    pub pending_batch: Mutex<Option<PendingToolBatchState>>,
    pub selected_model: Mutex<Option<crate::providers::ModelSelection>>,
    pub ephemeral_docs: ephemeral_documents::EphemeralDocumentStore,
    pub active_file: Mutex<Option<String>>,
    pub open_files: Mutex<Vec<String>>,
    pub cursor_line: Mutex<Option<usize>>,
    pub cursor_column: Mutex<Option<usize>>,
    pub selection_start_line: Mutex<Option<usize>>,
    pub selection_end_line: Mutex<Option<usize>>,
    pub executing_commands: std::sync::Arc<
        Mutex<std::collections::HashMap<String, std::sync::Arc<crate::terminal::ExecutingCommandHandle>>>,
    >,
    pub warmup_client: warmup::WarmupClient, // v2.1: Cache warmup
    pub user_id: Mutex<Option<String>>, // Authenticated user ID from WebSocket
    pub protocol_version_emitted: AtomicBool, // Track protocol version broadcast
    pub startup_services_started: AtomicBool, // Delay heavy startup work until frontend is ready
    pub fs_watcher: Mutex<Option<RecommendedWatcher>>, // Workspace file watcher
    pub history_service: RwLock<Option<std::sync::Arc<crate::history::HistoryService>>>, // File history service
    pub documents: RwLock<Option<Arc<crate::document_service::DocumentService>>>,
    pub language_service: RwLock<Option<std::sync::Arc<crate::language_service::LanguageService>>>, // v1.3: Unified Language Service
    language_service_init: Mutex<()>,
    pub worktree: RwLock<Option<std::sync::Arc<WorktreeStore>>>, // Shared workspace snapshot/index
    pub uncommitted_changes: UncommittedChangeTracker, // Track AI changes pending accept/reject
    pub feature_flags: FeatureFlags,                   // Headless migration feature flags
    pub tabs: Mutex<Vec<crate::core_state::TabInfo>>,  // Headless: tab state
    pub active_tab_id: Mutex<Option<String>>,          // Headless: active tab ID
    pub ws_connection: Arc<WsConnectionManager>,       // Persistent WebSocket connection to zcoderd
    pub pending_error_feedback: Mutex<Option<String>>, // Recovery hint to prepend to next user message
    pub remote_control: crate::remote_control::RemoteControlService,
    pub active_artifact_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    keyring_hydrated_tx: tokio::sync::watch::Sender<bool>,
    keyring_hydrated_rx: tokio::sync::watch::Receiver<bool>,
}

impl AppState {
    pub fn new(initial_path: Option<String>) -> Self {
        // Fast JSON-only config read so OS keyring IPC never blocks WebView creation.
        // Keyring hydration runs concurrently in setup() while the WebView boots.
        let config_path = config::default_api_config_path();
        let mut config = config::load_api_config_without_keyring(&config_path);

        // Blade URL is never read from config: the hardcoded endpoints in
        // blade_endpoint.rs are the only source of truth.
        let blade_url = config::default_blade_url();

        // Fallback for api_key from environment variable (runtime override only; never persisted)
        let mut api_key_from_env = false;
        if config.api_key.trim().is_empty() {
            if let Ok(key) = std::env::var("BLADE_API_KEY") {
                if !key.trim().is_empty() {
                    config.api_key = key;
                    api_key_from_env = true;
                }
            }
        }

        // Always wait for startup keyring hydration so Telegram and Ollama Cloud
        // credentials are hydrated too (even when BLADE_API_KEY is set).
        let (keyring_hydrated_tx, keyring_hydrated_rx) = tokio::sync::watch::channel(false);

        let mut workspace_manager = WorkspaceManager::new();
        // Override workspace if provided via CLI
        if let Some(path_str) = &initial_path {
            workspace_manager.set_workspace(std::path::PathBuf::from(path_str));
        }

        // Reuse user_id directly from the already-loaded config (no redundant disk/keyring read).
        let user_id = config.user_id.clone();
        let user_id_state = if user_id.trim().is_empty() {
            None
        } else {
            Some(user_id.clone())
        };

        // Initialize warmup client with config values
        let warmup_client =
            warmup::WarmupClient::new(blade_url.clone(), config.api_key.clone(), user_id.clone());

        // Initialize WebSocket connection manager before config is moved
        let ws_connection = Arc::new(WsConnectionManager::new(blade_url, config.api_key.clone()));

        Self {
            http_client: reqwest::Client::new(),
            chat_manager: Mutex::new(ChatManager::new(50)),
            integrations: Arc::new(crate::integrations::runtime::IntegrationRuntime::new(
                config::default_global_config_dir(),
                Arc::new(crate::integrations::credentials::OsSecrets),
            )),
            conversation: Mutex::new(ConversationHistory::new()),
            conversation_store: Mutex::new(None),
            workspace: Mutex::new(workspace_manager),
            config: Mutex::new(config),
            config_write_lock: tokio::sync::Mutex::new(()),
            api_key_from_env: AtomicBool::new(api_key_from_env),
            workflow: Mutex::new(AiWorkflow::new()),
            pending_approval: Mutex::new(None),
            sso_cancel: Mutex::new(None),
            sso_generation: AtomicU64::new(0),
            pending_batch: Mutex::new(None),
            selected_model: Mutex::new(None),
            ephemeral_docs: ephemeral_documents::EphemeralDocumentStore::new(),
            active_file: Mutex::new(None),
            open_files: Mutex::new(Vec::new()),
            cursor_line: Mutex::new(None),
            cursor_column: Mutex::new(None),
            user_id: Mutex::new(user_id_state),
            selection_start_line: Mutex::new(None),
            selection_end_line: Mutex::new(None),
            executing_commands: std::sync::Arc::new(Mutex::new(std::collections::HashMap::new())),
            warmup_client, // v2.1: Cache warmup
            fs_watcher: Mutex::new(None),
            protocol_version_emitted: AtomicBool::new(false),
            startup_services_started: AtomicBool::new(false),
            history_service: RwLock::new(None),
            documents: RwLock::new(None),
            language_service: RwLock::new(None),
            language_service_init: Mutex::new(()),
            worktree: RwLock::new(None),
            uncommitted_changes: UncommittedChangeTracker::new(),
            feature_flags: FeatureFlags::new(),
            tabs: Mutex::new(Vec::new()),
            active_tab_id: Mutex::new(None),
            ws_connection,
            pending_error_feedback: Mutex::new(None),
            remote_control: crate::remote_control::RemoteControlService::new(),
            active_artifact_tasks: Mutex::new(Vec::new()),
            keyring_hydrated_tx,
            keyring_hydrated_rx,
        }
    }

    pub fn mark_keyring_hydrated(&self) {
        let _ = self.keyring_hydrated_tx.send(true);
    }

    pub async fn wait_for_keyring_hydrated(&self) {
        let mut rx = self.keyring_hydrated_rx.clone();
        if *rx.borrow() {
            return;
        }
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            rx.wait_for(|ready| *ready),
        )
        .await;
    }

    pub fn workspace_root(&self) -> Option<PathBuf> {
        self.workspace
            .lock()
            .ok()
            .and_then(|workspace| workspace.workspace.clone())
    }

    fn ensure_project_data_dir(&self) -> Result<PathBuf, String> {
        let workspace_root = self.workspace_root();
        if let Some(ws_root) = workspace_root.as_ref() {
            crate::project_settings::init_zblade_dir(ws_root)?;
        } else {
            std::fs::create_dir_all(project_data_root(None)).map_err(|e| e.to_string())?;
        }
        Ok(project_data_root(workspace_root.as_ref()))
    }

    fn create_conversation_store(
        project_data_dir: &Path,
    ) -> Result<conversation_store::ConversationStore, String> {
        // Canonical UI conversations must never share files with searchable
        // local artifacts: the schemas and write lifecycles are different.
        let storage_path = project_data_dir.join("conversations");
        conversation_store::ConversationStore::new(storage_path)
    }

    pub fn with_conversation_store<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&mut conversation_store::ConversationStore) -> Result<T, String>,
    {
        let mut guard = self
            .conversation_store
            .lock()
            .map_err(|e| format!("Failed to lock conversation store: {}", e))?;
        if guard.is_none() {
            let project_data_dir = self.ensure_project_data_dir()?;
            *guard = Some(Self::create_conversation_store(&project_data_dir)?);
        }

        let store = guard
            .as_mut()
            .ok_or_else(|| "Conversation store failed to initialize".to_string())?;
        f(store)
    }

    pub fn history_service(&self) -> Result<Arc<crate::history::HistoryService>, String> {
        get_or_try_init_arc(&self.history_service, "history service", || {
            let project_data_dir = self.ensure_project_data_dir()?;
            Ok(crate::history::HistoryService::new(&project_data_dir))
        })
    }

    pub fn worktree(&self) -> Result<Arc<WorktreeStore>, String> {
        get_or_try_init_arc(&self.worktree, "worktree store", || {
            let workspace_root = self
                .workspace_root()
                .ok_or_else(|| "No workspace open".to_string())?;
            WorktreeStore::new(workspace_root)
        })
    }

    /// Live documents have no dependency on the symbol database or index workers.
    pub fn document_service(
        &self,
    ) -> Result<Arc<crate::document_service::DocumentService>, String> {
        get_or_try_init_arc(&self.documents, "workspace documents", || {
            let root = self
                .workspace_root()
                .ok_or_else(|| "No workspace open".to_string())?;
            Ok(crate::document_service::DocumentService::new(root))
        })
    }

    /// Return only an already-started index attached to this exact document set.
    /// Delayed editor work must not initialize services for a different workspace.
    pub(crate) fn language_service_for_documents(
        &self,
        documents: &Arc<crate::document_service::DocumentService>,
    ) -> Result<Option<Arc<crate::language_service::LanguageService>>, String> {
        if !crate::index_policy::enabled(documents.workspace_root())? {
            crate::index_policy::refresh();
            return Ok(None);
        }
        Ok(self
            .language_service
            .read()
            .map_err(|_| "Language service lock is unavailable".to_string())?
            .as_ref()
            .filter(|service| service.uses_documents(documents) && !service.lifetime.is_cancelled())
            .cloned())
    }

    pub fn language_service(
        &self,
    ) -> Result<Arc<crate::language_service::LanguageService>, String> {
        // Fast path: allow concurrent read-only symbol/index callers to share the
        // existing LanguageService without taking any write or init lock.
        let documents = self.document_service()?;
        if let Ok(slot) = self.language_service.read() {
            if let Some(service) = slot.as_ref() {
                if service.uses_documents(&documents)
                    && !service.lifetime.is_cancelled()
                    && crate::index_policy::enabled(documents.workspace_root())?
                {
                    return Ok(service.clone());
                }
            }
        }

        // Serialize cold initialization with a dedicated init mutex so readers
        // (get_symbols_index_status, SyncDocument) are NEVER blocked behind
        // slow SymbolStore::new or WorktreeStore disk I/O.
        let _init_guard = self
            .language_service_init
            .lock()
            .map_err(|_| "Symbols Index init lock is unavailable")?;

        let documents = self.document_service()?;
        if !crate::index_policy::enabled(documents.workspace_root())? {
            if let Ok(mut slot) = self.language_service.write() {
                if let Some(service) = slot.take() {
                    service.lifetime.cancel();
                }
            }
            crate::index_policy::refresh();
            return Err(crate::index_policy::DISABLED.into());
        }

        {
            let mut slot = self
                .language_service
                .write()
                .map_err(|_| "Symbols Index lock is unavailable")?;
            if slot.as_ref().is_some_and(|service| {
                service.lifetime.is_cancelled() || !service.uses_documents(&documents)
            }) {
                if let Some(service) = slot.take() {
                    service.lifetime.cancel();
                }
            }
            if let Some(service) = slot.as_ref() {
                return Ok(service.clone());
            }
        }

        if crate::index_policy::stopping(documents.workspace_root()) {
            return Err(crate::index_policy::STOPPING.into());
        }
        let lifetime = crate::index_policy::register(documents.workspace_root())?;
        let _creating = lifetime.enter().map_err(|error| error.to_string())?;
        let db_path = documents.workspace_root().join(".zblade/index/symbols.db");
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let symbol_store = Arc::new(
            crate::symbol_index::store::SymbolStore::new(&db_path)
                .map_err(|error| error.to_string())?,
        );
        let service = Arc::new(
            crate::language_service::LanguageService::with_lifetime(
                documents.clone(),
                symbol_store,
                lifetime.clone(),
            )
            .map_err(|error| error.to_string())?,
        );
        if let Ok(worktree) = self.worktree() {
            service.set_worktree_store(worktree);
        }

        // Publish only if the workspace documents did not switch while we were initializing.
        if documents.cancellation().is_cancelled()
            || !crate::index_policy::enabled(documents.workspace_root()).unwrap_or(false)
        {
            service.lifetime.cancel();
            return Err(crate::index_policy::DISABLED.into());
        }
        let mut slot = self
            .language_service
            .write()
            .map_err(|_| "Symbols Index lock is unavailable")?;
        *slot = Some(service.clone());
        Ok(service)
    }

    pub fn language_handler(&self) -> Result<crate::language_service::LanguageHandler, String> {
        Ok(crate::language_service::LanguageHandler::new(
            self.language_service()?,
        ))
    }

    pub fn reset_project_services(&self) -> Result<(), String> {
        // Cancel integration work before potentially slow service teardown.
        if let Some(documents) = self
            .documents
            .read()
            .map_err(|e| format!("Failed to read workspace documents: {}", e))?
            .as_ref()
        {
            documents.retire();
            crate::index_policy::cancel_workspace(documents.workspace_root());
        }
        *self
            .conversation_store
            .lock()
            .map_err(|e| format!("Failed to lock conversation store: {}", e))? = None;
        *self
            .history_service
            .write()
            .map_err(|e| format!("Failed to write history service: {}", e))? = None;
        if let Some(service) = self
            .language_service
            .write()
            .map_err(|e| format!("Failed to write language service: {}", e))?
            .take()
        {
            service.lifetime.cancel();
        }
        if let Some(documents) = self
            .documents
            .write()
            .map_err(|e| format!("Failed to write workspace documents: {}", e))?
            .take()
        {
            documents.retire();
            crate::index_policy::cancel_workspace(documents.workspace_root());
        }
        *self
            .worktree
            .write()
            .map_err(|e| format!("Failed to write worktree store: {}", e))? = None;
        Ok(())
    }

    pub fn track_artifact_task(&self, handle: tokio::task::JoinHandle<()>) {
        if let Ok(mut tasks) = self.active_artifact_tasks.lock() {
            tasks.retain(|existing| !existing.is_finished());
            tasks.push(handle);
        }
    }

    pub async fn drain_artifact_tasks(&self) {
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            match self.active_artifact_tasks.lock() {
                Ok(mut tasks) => std::mem::take(&mut *tasks),
                Err(_) => Vec::new(),
            }
        };
        if handles.is_empty() {
            return;
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            for handle in handles {
                let _ = handle.await;
            }
        })
        .await;
    }

    pub async fn is_local_model_active(&self) -> bool {
        self.wait_for_keyring_hydrated().await;
        if let Some(selected) = self.selected_model.lock().unwrap().as_ref() {
            return selected.is_local();
        }
        let config = self.config.lock().unwrap().clone();
        let models = crate::models::catalog::list_all_models(&config).await;
        crate::models::catalog::select_model(&models, None, &config.hidden_local_models)
            .is_some_and(|model| crate::providers::ModelSelection::from_model(model).is_local())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn shared_initializer_runs_once_under_concurrent_access() {
        const THREAD_COUNT: usize = 8;

        let slot = Arc::new(RwLock::new(None));
        let start = Arc::new(Barrier::new(THREAD_COUNT));
        let initialization_count = Arc::new(AtomicUsize::new(0));

        let handles = (0..THREAD_COUNT)
            .map(|_| {
                let slot = slot.clone();
                let start = start.clone();
                let initialization_count = initialization_count.clone();
                thread::spawn(move || {
                    start.wait();
                    get_or_try_init_arc(&slot, "test resource", || {
                        initialization_count.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(25));
                        Ok(42)
                    })
                    .expect("shared initialization should succeed")
                })
            })
            .collect::<Vec<_>>();

        let values = handles
            .into_iter()
            .map(|handle| handle.join().expect("worker should not panic"))
            .collect::<Vec<_>>();

        assert_eq!(initialization_count.load(Ordering::SeqCst), 1);
        assert!(values.iter().all(|value| Arc::ptr_eq(value, &values[0])));
    }

    #[test]
    fn failed_shared_initialization_can_be_retried() {
        let slot = RwLock::new(None);

        let error = get_or_try_init_arc::<usize>(&slot, "test resource", || {
            Err("initialization failed".to_string())
        })
        .expect_err("first initialization should fail");
        assert_eq!(error, "initialization failed");

        let value = get_or_try_init_arc(&slot, "test resource", || Ok(42))
            .expect("second initialization should succeed");
        assert_eq!(*value, 42);
    }
}
