//! Request-scoped, one-use launch approvals. Saving/enabling a definition never
//! grants trust. Probe and live-connection tickets have distinct purposes.
use super::{
    acp_forward::{self, Forwarding, ForwardingView},
    config::ConnectionConfig,
    config::IntegrationDefinition,
    connections::{self, ConnectionRegistry, ConnectionStatus},
    credentials::SecretStore,
    identity::WorkspaceIdentity,
    launch::PreparedTransport,
    launch_trust::{LaunchTrust, TrustRecord},
    probe::{self, ProbeResult},
    process::SupervisedProcess,
    store::IntegrationStore,
    RuntimeError,
};
use crate::document_service::DocumentService;
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const APPROVAL_TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Serialize)]
pub struct LaunchReview {
    pub ticket_id: Uuid,
    #[serde(flatten)]
    pub target: ReviewTarget,
    /// For an agent: the MCP servers it is given, and those it is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarding: Option<ForwardingView>,
}

/// What the user approves. Header values and environment values are never shown.
#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    Process {
        executable: PathBuf,
        cwd: PathBuf,
        args: Vec<String>,
    },
    Http {
        url: String,
        header_names: Vec<String>,
        insecure: bool,
        /// Requests carry the user's OAuth sign-in for this server.
        oauth: bool,
    },
}

impl From<&PreparedTransport> for ReviewTarget {
    fn from(prepared: &PreparedTransport) -> Self {
        match prepared {
            PreparedTransport::Process(process) => Self::Process {
                executable: process.executable.clone(),
                cwd: process.cwd.clone(),
                args: process.args.clone(),
            },
            PreparedTransport::Http(http) => Self::Http {
                url: http.url.clone(),
                header_names: http.header_names.clone(),
                insecure: http.insecure,
                oauth: http.oauth.is_some(),
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Probe,
    Connection,
    Agent,
}

struct Ticket {
    purpose: Purpose,
    integration: Uuid,
    revision: String,
    workspace: WorkspaceIdentity,
    fingerprint: String,
    expires: Instant,
    cancel: CancellationToken,
    workspace_cancel: CancellationToken,
}

#[derive(Default)]
struct Requests {
    pending: HashMap<Uuid, Ticket>,
    running: HashMap<Uuid, (Uuid, CancellationToken)>,
}

pub struct IntegrationRuntime {
    pub(super) directory: PathBuf,
    pub(super) secrets: Arc<dyn SecretStore>,
    requests: Mutex<Requests>,
    preparing: Arc<tokio::sync::Semaphore>,
    pub connections: ConnectionRegistry,
    pub(super) shutting_down: AtomicBool,
    pub(super) permissions: super::permissions::PermissionRegistry,
    pub(super) invoking: Arc<tokio::sync::Semaphore>,
    /// The one interactive OAuth sign-in that may run at a time: (attempt, integration, cancel).
    signing_in: Mutex<Option<(Uuid, Uuid, CancellationToken)>>,
    pub agents: Arc<super::agent_sessions::AgentSessions>,
    trust: LaunchTrust,
    /// Signalled whenever in-app credentials or integration settings change so
    /// agent policy watchers wake immediately without 1Hz OS keyring polling.
    policy_notify: Arc<tokio::sync::Notify>,
}

impl IntegrationRuntime {
    pub fn new(directory: PathBuf, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            trust: LaunchTrust::new(directory.clone()),
            directory,
            secrets,
            requests: Mutex::new(Requests::default()),
            preparing: Arc::new(tokio::sync::Semaphore::new(4)),
            connections: ConnectionRegistry::default(),
            shutting_down: AtomicBool::new(false),
            permissions: Default::default(),
            invoking: Arc::new(tokio::sync::Semaphore::new(4)),
            signing_in: Mutex::new(None),
            agents: Default::default(),
            policy_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// The saved URL, OAuth settings, and non-auth configured headers of a
    /// Streamable HTTP server that signs in.
    fn oauth_target(
        &self,
        integration: Uuid,
        revision: Option<&str>,
    ) -> Result<
        (
            String,
            super::config::OAuthSettings,
            Vec<(reqwest::header::HeaderName, reqwest::header::HeaderValue)>,
        ),
        RuntimeError,
    > {
        let snapshot = IntegrationStore::new(self.directory.clone())
            .load()
            .map_err(|_| RuntimeError::ConfigChanged)?;
        if revision.is_some_and(|revision| revision != snapshot.revision) {
            return Err(RuntimeError::ConfigChanged);
        }
        match snapshot
            .config
            .entries
            .into_iter()
            .find(|entry| entry.id == integration)
            .map(|entry| entry.connection)
        {
            Some(ConnectionConfig::Mcp {
                transport:
                    super::config::McpTransport::StreamableHttp {
                        url,
                        headers,
                        oauth: Some(settings),
                    },
            }) => {
                let mut extra_headers = Vec::new();
                for (name, value) in &headers {
                    if super::http::reserved_header(name)
                        || name.eq_ignore_ascii_case("authorization")
                    {
                        continue;
                    }
                    let Ok(header_name) = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                    else {
                        continue;
                    };
                    let raw = match value {
                        super::config::ConfigValue::Text { value } => Some(value.clone()),
                        super::config::ConfigValue::Secret { name } => {
                            self.secrets.get(integration, name).ok().flatten()
                        }
                    };
                    if let Some(raw) = raw {
                        if let Ok(mut header_value) = reqwest::header::HeaderValue::from_str(&raw) {
                            header_value.set_sensitive(true);
                            extra_headers.push((header_name, header_value));
                        }
                    }
                }
                Ok((url, settings, extra_headers))
            }
            Some(_) => Err(RuntimeError::OAuthUnsupported),
            None => Err(RuntimeError::ConfigChanged),
        }
    }

    /// Interactive sign-in against the saved configuration `revision`. On
    /// success, live connections and pending approvals for this server stop so
    /// the next connection uses the new sign-in.
    pub async fn sign_in(
        &self,
        integration: Uuid,
        revision: String,
        open: impl FnOnce(&str) -> Result<(), RuntimeError>,
        texts: super::oauth::CallbackPage,
    ) -> Result<(), RuntimeError> {
        struct SignInGuard<'a> {
            slot: &'a Mutex<Option<(Uuid, Uuid, CancellationToken)>>,
            attempt: Uuid,
            cancel: CancellationToken,
        }
        impl Drop for SignInGuard<'_> {
            fn drop(&mut self) {
                self.cancel.cancel();
                if let Ok(mut active) = self.slot.lock() {
                    if active.as_ref().is_some_and(|(id, _, _)| *id == self.attempt) {
                        *active = None;
                    }
                }
            }
        }

        if self.shutting_down.load(Ordering::Acquire) {
            return Err(RuntimeError::Cancelled);
        }
        if !IntegrationStore::new(self.directory.clone())
            .load()
            .map_err(|_| RuntimeError::PolicyUnavailable)?
            .config
            .mcp_enabled
        {
            return Err(RuntimeError::IntegrationDisabled);
        }
        let (url, settings, extra_headers) = self.oauth_target(integration, Some(&revision))?;
        let cancel = CancellationToken::new();
        let attempt = Uuid::new_v4();
        {
            let mut active = self.signing_in.lock().map_err(|_| RuntimeError::Busy)?;
            if active
                .as_ref()
                .is_some_and(|(_, _, active)| !active.is_cancelled())
            {
                return Err(RuntimeError::Busy);
            }
            *active = Some((attempt, integration, cancel.clone()));
        }
        let _guard = SignInGuard {
            slot: &self.signing_in,
            attempt,
            cancel: cancel.clone(),
        };
        let result = super::oauth::sign_in(
            &url,
            &settings,
            &extra_headers,
            integration,
            self.secrets.clone(),
            open,
            &texts,
            &cancel,
        )
        .await;
        drop(_guard);
        if result.is_ok() {
            self.credentials_changed(integration);
        }
        result
    }

    pub fn cancel_sign_in(&self) {
        if let Some((_, _, cancel)) = self
            .signing_in
            .lock()
            .ok()
            .and_then(|mut active| active.take())
        {
            cancel.cancel();
        }
    }

    pub async fn sign_out(&self, integration: Uuid) -> Result<(), RuntimeError> {
        // Cancel any in-flight sign-in for this integration before erasing so
        // its token exchange cannot write credentials back after sign-out.
        if let Ok(mut active) = self.signing_in.lock() {
            if active
                .as_ref()
                .is_some_and(|(_, active_integration, _)| *active_integration == integration)
            {
                if let Some((_, _, cancel)) = active.take() {
                    cancel.cancel();
                }
            }
        }
        super::oauth::sign_out(self.secrets.clone(), integration).await?;
        self.credentials_changed(integration);
        Ok(())
    }

    /// Whether the saved server has stored tokens for its current URL.
    pub fn signed_in(&self, integration: Uuid) -> Result<bool, RuntimeError> {
        match self.oauth_target(integration, None) {
            Ok((url, _, _)) => super::oauth::signed_in(self.secrets.as_ref(), integration, &url),
            Err(RuntimeError::OAuthUnsupported) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn resolve_from_snapshot(
        &self,
        snapshot: &super::store::ConfigSnapshot,
        integration: Uuid,
        revision: &str,
        documents: &DocumentService,
    ) -> Result<(PreparedTransport, bool), RuntimeError> {
        if documents.cancellation().is_cancelled() {
            return Err(RuntimeError::WorkspaceChanged);
        }
        if snapshot.revision != revision {
            return Err(RuntimeError::ConfigChanged);
        }
        let entry = snapshot
            .config
            .entries
            .iter()
            .find(|entry| entry.id == integration)
            .ok_or(RuntimeError::ConfigChanged)?;
        if !snapshot.config.protocol_enabled(&entry.connection) {
            return Err(RuntimeError::IntegrationDisabled);
        }
        Ok((
            PreparedTransport::resolve(
                &entry.connection,
                integration,
                documents.workspace_root(),
                &self.secrets,
            )?,
            matches!(entry.connection, ConnectionConfig::Acp { .. }),
        ))
    }

    fn resolve(
        &self,
        integration: Uuid,
        revision: &str,
        documents: &DocumentService,
    ) -> Result<(PreparedTransport, bool), RuntimeError> {
        if documents.cancellation().is_cancelled() {
            return Err(RuntimeError::WorkspaceChanged);
        }
        let snapshot = IntegrationStore::new(self.directory.clone())
            .load()
            .map_err(|_| RuntimeError::ConfigChanged)?;
        self.resolve_from_snapshot(&snapshot, integration, revision, documents)
    }

    fn forwarding_from_snapshot(
        &self,
        snapshot: &super::store::ConfigSnapshot,
        workspace: &super::config::WorkspaceIntegrationSettings,
        integration: Uuid,
        revision: &str,
        documents: &DocumentService,
    ) -> Result<Forwarding, RuntimeError> {
        if snapshot.revision != revision {
            return Err(RuntimeError::ConfigChanged);
        }
        let agent = snapshot
            .config
            .entries
            .iter()
            .find(|entry| entry.id == integration)
            .ok_or(RuntimeError::ConfigChanged)?;
        Ok(acp_forward::plan(
            &snapshot.config,
            agent,
            workspace,
            documents.workspace_root(),
            &self.secrets,
        ))
    }

    /// The MCP servers the agent is given, from the configuration at
    /// `revision` and this workspace's overrides.
    fn forwarding(
        &self,
        integration: Uuid,
        revision: &str,
        documents: &DocumentService,
    ) -> Result<Forwarding, RuntimeError> {
        let snapshot = IntegrationStore::new(self.directory.clone())
            .load()
            .map_err(|_| RuntimeError::ConfigChanged)?;
        let workspace = connections::read_workspace_settings(documents)?;
        self.forwarding_from_snapshot(&snapshot, &workspace, integration, revision, documents)
    }

    pub fn prepare(
        &self,
        integration: Uuid,
        revision: String,
        documents: &DocumentService,
    ) -> Result<LaunchReview, RuntimeError> {
        self.prepare_for(integration, revision, documents, Purpose::Probe)
    }

    /// A launch review for an ACP agent conversation.
    pub fn prepare_agent(
        &self,
        integration: Uuid,
        revision: String,
        documents: &DocumentService,
    ) -> Result<LaunchReview, RuntimeError> {
        self.prepare_for(integration, revision, documents, Purpose::Agent)
    }

    /// Starts the approved agent program. The ticket is used up either way.
    pub async fn launch_agent(
        self: &Arc<Self>,
        ticket_id: Uuid,
        documents: Arc<DocumentService>,
    ) -> Result<LaunchedAgent, RuntimeError> {
        let ticket = self.take_ticket(ticket_id, Purpose::Agent, &documents)?;
        let approval = AgentApproval {
            integration: ticket.integration,
            revision: ticket.revision.clone(),
            workspace: ticket.workspace.clone(),
            fingerprint: ticket.fingerprint.clone(),
            workspace_cancel: ticket.workspace_cancel.clone(),
        };
        self.start_agent(
            ticket_id,
            approval,
            ticket.cancel,
            Some(ticket.expires),
            documents,
        )
        .await
    }

    /// Starts an agent's program again under the approval it was launched
    /// with, as long as its configuration and workspace are unchanged.
    pub async fn relaunch_agent(
        self: &Arc<Self>,
        approval: &AgentApproval,
        documents: Arc<DocumentService>,
    ) -> Result<LaunchedAgent, RuntimeError> {
        let id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        {
            let mut requests = self.requests.lock().map_err(|_| RuntimeError::Busy)?;
            if self.shutting_down.load(Ordering::Acquire) {
                return Err(RuntimeError::Cancelled);
            }
            if approval.workspace != *documents.identity()
                || approval.workspace_cancel.is_cancelled()
            {
                return Err(RuntimeError::WorkspaceChanged);
            }
            if requests.running.len() >= 4 {
                return Err(RuntimeError::Busy);
            }
            requests
                .running
                .insert(id, (approval.integration, cancel.clone()));
        }
        self.start_agent(id, approval.clone(), cancel, None, documents)
            .await
    }

    async fn start_agent(
        self: &Arc<Self>,
        request_id: Uuid,
        approval: AgentApproval,
        cancel: CancellationToken,
        expires: Option<Instant>,
        documents: Arc<DocumentService>,
    ) -> Result<LaunchedAgent, RuntimeError> {
        let _running = RunningRequest {
            runtime: self.clone(),
            id: request_id,
        };
        let runtime = self.clone();
        let resolve_documents = documents.clone();
        let integration = approval.integration;
        let revision = approval.revision.clone();
        let preparation = tokio::task::spawn_blocking(move || {
            let definition = agent_policy(&runtime.directory, &resolve_documents, integration)?;
            let (prepared, _) = runtime.resolve(integration, &revision, &resolve_documents)?;
            let forwarding = runtime.forwarding(integration, &revision, &resolve_documents)?;
            Ok::<_, RuntimeError>((prepared, definition, forwarding))
        });
        let workspace_cancel = approval.workspace_cancel.clone();
        let work = async {
            let (prepared, definition, forwarding) = preparation
                .await
                .map_err(|_| RuntimeError::LaunchFailed)??;
            if agent_fingerprint(&prepared, &forwarding) != approval.fingerprint {
                return Err(RuntimeError::ConfigChanged);
            }
            let _ = expires;
            if cancel.is_cancelled() {
                return Err(RuntimeError::Cancelled);
            }
            if workspace_cancel.is_cancelled() {
                return Err(RuntimeError::WorkspaceChanged);
            }
            let PreparedTransport::Process(prepared) = prepared else {
                return Err(RuntimeError::UnsupportedTransport);
            };
            let (process, read, write) = SupervisedProcess::spawn(&prepared)?;
            Ok(LaunchedAgent {
                integration,
                name: definition.name,
                workspace: approval.workspace.clone(),
                workspace_cancel: workspace_cancel.clone(),
                cancel: cancel.clone(),
                _startup: _running,
                process,
                read: Box::new(read),
                write: Box::new(write),
                forwarding,
                command: AgentCommand {
                    executable: prepared.executable.clone(),
                    args: prepared.args.clone(),
                    cwd: prepared.cwd.clone(),
                },
                environment: prepared.environment(),
                approval: approval.clone(),
            })
        };
        tokio::select! {
            biased;
            _ = workspace_cancel.cancelled() => Err(RuntimeError::WorkspaceChanged),
            _ = cancel.cancelled() => Err(RuntimeError::Cancelled),
            result = tokio::time::timeout(PROBE_TIMEOUT, work) => result.unwrap_or(Err(RuntimeError::TimedOut)),
        }
    }

    pub fn prepare_connection(
        &self,
        integration: Uuid,
        revision: String,
        documents: &DocumentService,
    ) -> Result<LaunchReview, RuntimeError> {
        self.prepare_for(integration, revision, documents, Purpose::Connection)
    }

    fn prepare_for(
        &self,
        integration: Uuid,
        revision: String,
        documents: &DocumentService,
        purpose: Purpose,
    ) -> Result<LaunchReview, RuntimeError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(RuntimeError::Cancelled);
        }
        let _slot = self
            .preparing
            .clone()
            .try_acquire_owned()
            .map_err(|_| RuntimeError::Busy)?;
        match purpose {
            Purpose::Connection => {
                connections::read_policy(&self.directory, documents, integration)?;
            }
            Purpose::Agent => {
                agent_policy(&self.directory, documents, integration)?;
            }
            Purpose::Probe => {}
        }
        let (prepared, _) = self.resolve(integration, &revision, documents)?;
        let (fingerprint, forwarding) = match purpose {
            Purpose::Agent => {
                let forwarding = self.forwarding(integration, &revision, documents)?;
                (
                    agent_fingerprint(&prepared, &forwarding),
                    Some(forwarding.view),
                )
            }
            _ => (prepared.fingerprint().to_owned(), None),
        };
        let review = LaunchReview {
            ticket_id: Uuid::new_v4(),
            target: ReviewTarget::from(&prepared),
            forwarding,
        };
        let mut requests = self.requests.lock().map_err(|_| RuntimeError::Busy)?;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(RuntimeError::Cancelled);
        }
        requests.pending.retain(|_, ticket| {
            ticket.expires > Instant::now() && !ticket.workspace_cancel.is_cancelled()
        });
        if requests.pending.len() + requests.running.len() >= 32 {
            return Err(RuntimeError::Busy);
        }
        requests.pending.insert(
            review.ticket_id,
            Ticket {
                purpose,
                integration,
                revision,
                workspace: documents.identity().clone(),
                fingerprint,
                expires: Instant::now() + APPROVAL_TTL,
                cancel: CancellationToken::new(),
                workspace_cancel: documents.cancellation(),
            },
        );
        Ok(review)
    }

    /// Called from the final Tauri Exit event while the async runtime is alive.
    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.cancel_sign_in();
        self.agents.close_all();
        self.permissions.clear();
        if let Ok(mut requests) = self.requests.lock() {
            for (_, ticket) in requests.pending.drain() {
                ticket.cancel.cancel();
            }
            for (_, cancel) in requests.running.values() {
                cancel.cancel();
            }
        }
        self.connections.stop_all();
        let drained = async {
            loop {
                let requests_done = self
                    .requests
                    .lock()
                    .map(|requests| requests.running.is_empty())
                    .unwrap_or(false);
                if requests_done && self.connections.is_quiet() && self.agents.is_quiet() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(5), drained)
            .await
            .is_err()
        {
            self.connections.abort_remaining();
            self.agents.abort_remaining();
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                while !self.connections.is_quiet() || !self.agents.is_quiet() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
        }
    }

    pub fn credentials_changed(&self, integration: Uuid) {
        self.policy_notify.notify_waiters();
        if let Ok(mut requests) = self.requests.lock() {
            requests.pending.retain(|_, ticket| {
                if ticket.integration == integration {
                    ticket.cancel.cancel();
                    false
                } else {
                    true
                }
            });
            for (id, cancel) in requests.running.values() {
                if *id == integration {
                    cancel.cancel();
                }
            }
        }
        self.connections.invalidate_secret(integration);
        if let Some(live) = self.agents.current() {
            if live.integration == integration
                || live
                    .forwarding
                    .shared
                    .iter()
                    .any(|server| server.id == integration)
            {
                live.close_with_error(RuntimeError::ConfigChanged);
            }
        }
    }

    pub fn reconcile_connections(&self) {
        self.policy_notify.notify_waiters();
        self.connections.reconcile(&self.directory);
        if let Some(live) = self.agents.current() {
            if let Err(error) = self.check_agent_policy(&live) {
                live.close_with_error(error);
            }
        }
        // Tests, pending approvals and OAuth flows are also revoked when their
        // protocol is disabled. Revoking a ticket cannot start anything.
        let config = IntegrationStore::new(self.directory.clone())
            .load()
            .ok()
            .map(|saved| saved.config);
        let allowed = |id: &Uuid| {
            config.as_ref().is_some_and(|config| {
                config
                    .entries
                    .iter()
                    .any(|entry| entry.id == *id && config.protocol_enabled(&entry.connection))
            })
        };
        if let Ok(mut requests) = self.requests.lock() {
            requests.pending.retain(|_, ticket| {
                if allowed(&ticket.integration) {
                    true
                } else {
                    ticket.cancel.cancel();
                    false
                }
            });
            for (id, cancel) in requests.running.values() {
                if !allowed(id) {
                    cancel.cancel();
                }
            }
        }
        if config.as_ref().is_none_or(|config| !config.mcp_enabled) {
            self.cancel_sign_in();
        }
    }

    pub(crate) fn check_agent_policy(
        &self,
        live: &super::agent_sessions::LiveAgent,
    ) -> Result<(), RuntimeError> {
        let Some(launch) = &live.launch else {
            return Ok(());
        };
        let documents = &launch.documents;
        if documents.cancellation().is_cancelled() {
            return Err(RuntimeError::WorkspaceChanged);
        }
        // Load integrations.json and workspace settings ONCE per check.
        let saved = IntegrationStore::new(self.directory.clone())
            .load()
            .map_err(|_| RuntimeError::PolicyUnavailable)?;
        let workspace = connections::read_workspace_settings(documents)?;
        let entry = saved
            .config
            .entries
            .iter()
            .find(|entry| entry.id == live.integration)
            .ok_or(RuntimeError::ConfigChanged)?;
        if !matches!(entry.connection, ConnectionConfig::Acp { .. }) {
            return Err(RuntimeError::UnsupportedTransport);
        }
        if !saved.config.protocol_enabled(&entry.connection) || !workspace.allows(entry) {
            return Err(RuntimeError::IntegrationDisabled);
        }
        let (prepared, _) =
            self.resolve_from_snapshot(&saved, live.integration, &saved.revision, documents)?;
        let forwarding = self.forwarding_from_snapshot(
            &saved,
            &workspace,
            live.integration,
            &saved.revision,
            documents,
        )?;
        if agent_fingerprint(&prepared, &forwarding) != launch.approval.fingerprint {
            return Err(RuntimeError::ConfigChanged);
        }
        Ok(())
    }

    /// Filesystem and keyring checks must not block a UI or protocol task.
    pub(crate) async fn verify_agent_policy(
        self: &Arc<Self>,
        live: Arc<super::agent_sessions::LiveAgent>,
    ) -> Result<(), RuntimeError> {
        let runtime = self.clone();
        let checked = tokio::task::spawn_blocking(move || runtime.check_agent_policy(&live));
        tokio::time::timeout(PROBE_TIMEOUT, checked)
            .await
            .map_err(|_| RuntimeError::TimedOut)?
            .map_err(|_| RuntimeError::PolicyUnavailable)?
    }

    pub(crate) fn watch_agent_policy(
        self: &Arc<Self>,
        live: Arc<super::agent_sessions::LiveAgent>,
    ) {
        const AGENT_KEYRING_FALLBACK_INTERVAL: Duration = Duration::from_secs(30);
        let runtime = self.clone();
        tokio::spawn(async move {
            let Some(workspace_root) = live
                .launch
                .as_ref()
                .map(|launch| launch.documents.workspace_root().to_path_buf())
            else {
                return;
            };
            let mut last_stamp =
                connections::policy_files_stamp(&runtime.directory, &workspace_root);
            // Perform one initial verification when the watcher starts so changes
            // saved between launch and watcher attach are caught immediately.
            if let Err(error) = runtime.verify_agent_policy(live.clone()).await {
                live.close_with_error(error);
                return;
            }
            let mut last_full_check = Instant::now();
            loop {
                let notified = runtime.policy_notify.notified();
                let triggered_by_notify = tokio::select! {
                    _ = live.session.finished() => break,
                    _ = notified => true,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => false,
                };
                let current_stamp =
                    connections::policy_files_stamp(&runtime.directory, &workspace_root);
                let should_check = triggered_by_notify
                    || current_stamp != last_stamp
                    || last_full_check.elapsed() >= AGENT_KEYRING_FALLBACK_INTERVAL;
                if !should_check {
                    continue;
                }
                last_stamp = current_stamp;
                last_full_check = Instant::now();
                if let Err(error) = runtime.verify_agent_policy(live.clone()).await {
                    live.close_with_error(error);
                    break;
                }
            }
        });
    }

    pub fn cancel(&self, ticket_id: Uuid) {
        if let Ok(mut requests) = self.requests.lock() {
            if let Some(ticket) = requests.pending.remove(&ticket_id) {
                ticket.cancel.cancel();
            }
            if let Some((_, cancel)) = requests.running.get(&ticket_id) {
                cancel.cancel();
            }
        }
        self.connections.cancel_request(ticket_id);
    }

    fn take_ticket(
        &self,
        ticket_id: Uuid,
        purpose: Purpose,
        documents: &DocumentService,
    ) -> Result<Ticket, RuntimeError> {
        let mut requests = self.requests.lock().map_err(|_| RuntimeError::Busy)?;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(RuntimeError::Cancelled);
        }
        if requests
            .pending
            .get(&ticket_id)
            .is_some_and(|ticket| ticket.purpose != purpose)
        {
            return Err(RuntimeError::ApprovalExpired);
        }
        let ticket = requests
            .pending
            .remove(&ticket_id)
            .ok_or(RuntimeError::ApprovalExpired)?;
        if ticket.expires <= Instant::now() {
            return Err(RuntimeError::ApprovalExpired);
        }
        if ticket.workspace != *documents.identity() || ticket.workspace_cancel.is_cancelled() {
            return Err(RuntimeError::WorkspaceChanged);
        }
        if requests.running.len() >= 4 {
            return Err(RuntimeError::Busy);
        }
        requests
            .running
            .insert(ticket_id, (ticket.integration, ticket.cancel.clone()));
        Ok(ticket)
    }

    pub async fn connect(
        self: &Arc<Self>,
        ticket_id: Uuid,
        documents: Arc<DocumentService>,
    ) -> Result<ConnectionStatus, RuntimeError> {
        self.connect_inner(ticket_id, documents)
            .await
            .map(|(status, _)| status)
    }

    /// Connects, then remembers this exact launch for the workspace, or
    /// forgets an earlier one when `remember` is off.
    pub async fn connect_remembering(
        self: &Arc<Self>,
        ticket_id: Uuid,
        documents: Arc<DocumentService>,
        remember: bool,
    ) -> Result<ConnectionStatus, RuntimeError> {
        let workspace_id = documents.identity().workspace_id.clone();
        let (status, fingerprint) = self.connect_inner(ticket_id, documents).await?;
        let integration = status.integration_id;
        let trust = self.clone();
        let stored = tokio::task::spawn_blocking(move || {
            if remember {
                trust.trust.remember(TrustRecord {
                    integration,
                    workspace_id,
                    fingerprint,
                })
            } else {
                trust.trust.forget(integration, &workspace_id)
            }
        })
        .await;
        if !matches!(stored, Ok(Ok(()))) {
            eprintln!(
                "[MCP] Could not update the remembered launch for {}",
                status.name
            );
        }
        Ok(status)
    }

    pub fn forget_launch(
        &self,
        integration: Uuid,
        documents: &DocumentService,
    ) -> Result<(), RuntimeError> {
        self.trust
            .forget(integration, &documents.identity().workspace_id)
    }

    /// Integrations that start automatically in this workspace.
    pub fn remembered_launches(&self, documents: &DocumentService) -> Vec<Uuid> {
        self.trust
            .for_workspace(&documents.identity().workspace_id)
            .into_iter()
            .map(|record| record.integration)
            .collect()
    }

    /// Starts every remembered, enabled MCP server whose launch still matches
    /// what the user approved. A changed launch loses its record, so it needs
    /// a fresh review; one that cannot resolve now is skipped and kept.
    pub async fn connect_remembered(self: &Arc<Self>, documents: Arc<DocumentService>) {
        let runtime = self.clone();
        let resolve_documents = documents.clone();
        let launches =
            tokio::task::spawn_blocking(move || runtime.remembered_to_start(&resolve_documents))
                .await
                .unwrap_or_default();
        for (definition, prepared) in launches {
            if self.shutting_down.load(Ordering::Acquire) || documents.cancellation().is_cancelled()
            {
                return;
            }
            let name = definition.name.clone();
            match self.connections.start(
                Uuid::new_v4(),
                self.directory.clone(),
                definition,
                documents.clone(),
                CancellationToken::new(),
                prepared,
                Instant::now() + APPROVAL_TTL,
            ) {
                Ok(_) => eprintln!("[MCP] Connecting {name} with its remembered approval"),
                Err(error) => eprintln!("[MCP] Did not reconnect {name}: {error:?}"),
            }
        }
    }

    fn remembered_to_start(
        &self,
        documents: &DocumentService,
    ) -> Vec<(IntegrationDefinition, PreparedTransport)> {
        let workspace_id = &documents.identity().workspace_id;
        let records = self.trust.for_workspace(workspace_id);
        if records.is_empty() || self.shutting_down.load(Ordering::Acquire) {
            return Vec::new();
        }
        let Ok(snapshot) = IntegrationStore::new(self.directory.clone()).load() else {
            return Vec::new();
        };
        let mut launches = Vec::new();
        for record in records {
            if documents.cancellation().is_cancelled() {
                return Vec::new();
            }
            if !snapshot
                .config
                .entries
                .iter()
                .any(|entry| entry.id == record.integration)
            {
                let _ = self.trust.forget(record.integration, workspace_id);
                continue;
            }
            let Ok(definition) =
                connections::read_policy(&self.directory, documents, record.integration)
            else {
                continue;
            };
            match PreparedTransport::resolve(
                &definition.connection,
                record.integration,
                documents.workspace_root(),
                &self.secrets,
            ) {
                Ok(prepared) if prepared.trust_fingerprint() == record.fingerprint => {
                    launches.push((definition, prepared));
                }
                Ok(_) => {
                    eprintln!("[MCP] {} changed since it was approved; connect it again to review the launch", definition.name);
                    let _ = self.trust.forget(record.integration, workspace_id);
                }
                Err(_) => {}
            }
        }
        launches
    }

    async fn connect_inner(
        self: &Arc<Self>,
        ticket_id: Uuid,
        documents: Arc<DocumentService>,
    ) -> Result<(ConnectionStatus, String), RuntimeError> {
        let ticket = self.take_ticket(ticket_id, Purpose::Connection, &documents)?;
        let _running = RunningRequest {
            runtime: self.clone(),
            id: ticket_id,
        };
        let runtime = self.clone();
        let resolve_documents = documents.clone();
        let integration = ticket.integration;
        let revision = ticket.revision.clone();
        let preparation = tokio::task::spawn_blocking(move || {
            let definition =
                connections::read_policy(&runtime.directory, &resolve_documents, integration)?;
            let (prepared, is_acp) = runtime.resolve(integration, &revision, &resolve_documents)?;
            if is_acp {
                return Err(RuntimeError::UnsupportedTransport);
            }
            Ok::<_, RuntimeError>((prepared, definition))
        });
        let work = async {
            let (prepared, definition) = preparation
                .await
                .map_err(|_| RuntimeError::LaunchFailed)??;
            if prepared.fingerprint() != ticket.fingerprint {
                return Err(RuntimeError::ConfigChanged);
            }
            if ticket.cancel.is_cancelled() {
                return Err(RuntimeError::Cancelled);
            }
            if ticket.workspace_cancel.is_cancelled() {
                return Err(RuntimeError::WorkspaceChanged);
            }
            let fingerprint = prepared.trust_fingerprint().to_owned();
            self.connections
                .start(
                    ticket_id,
                    self.directory.clone(),
                    definition,
                    documents,
                    ticket.cancel.clone(),
                    prepared,
                    ticket.expires,
                )
                .map(|status| (status, fingerprint))
        };
        tokio::select! {
            biased;
            _ = ticket.workspace_cancel.cancelled() => Err(RuntimeError::WorkspaceChanged),
            _ = ticket.cancel.cancelled() => Err(RuntimeError::Cancelled),
            result = tokio::time::timeout(PROBE_TIMEOUT, work) => result.unwrap_or(Err(RuntimeError::TimedOut)),
        }
    }

    pub async fn run(
        self: &Arc<Self>,
        ticket_id: Uuid,
        documents: Arc<DocumentService>,
    ) -> Result<ProbeResult, RuntimeError> {
        let ticket = self.take_ticket(ticket_id, Purpose::Probe, &documents)?;
        let _running = RunningRequest {
            runtime: self.clone(),
            id: ticket_id,
        };
        let runtime = self.clone();
        let integration = ticket.integration;
        let revision = ticket.revision.clone();
        let preparation = tokio::task::spawn_blocking(move || {
            runtime.resolve(integration, &revision, &documents)
        });
        let work = async {
            let (prepared, is_acp) = preparation
                .await
                .map_err(|_| RuntimeError::LaunchFailed)??;
            if prepared.fingerprint() != ticket.fingerprint {
                return Err(RuntimeError::ConfigChanged);
            }
            if ticket.cancel.is_cancelled() {
                return Err(RuntimeError::Cancelled);
            }
            if ticket.workspace_cancel.is_cancelled() {
                return Err(RuntimeError::WorkspaceChanged);
            }
            let prepared = match prepared {
                PreparedTransport::Http(http) => return probe::mcp_http(integration, &http).await,
                PreparedTransport::Process(process) => process,
            };
            let (process, read, write) = SupervisedProcess::spawn(&prepared)?;
            let result = if is_acp {
                probe::acp(read, write).await
            } else {
                probe::mcp(integration, read, write).await
            };
            process.shutdown().await;
            result
        };
        tokio::select! {
            biased;
            _ = ticket.workspace_cancel.cancelled() => Err(RuntimeError::WorkspaceChanged),
            _ = ticket.cancel.cancelled() => Err(RuntimeError::Cancelled),
            result = tokio::time::timeout(PROBE_TIMEOUT, work) => result.unwrap_or(Err(RuntimeError::TimedOut)),
        }
    }
}

/// A started agent program, before the ACP handshake.
pub struct LaunchedAgent {
    pub integration: Uuid,
    pub name: String,
    pub workspace: WorkspaceIdentity,
    pub workspace_cancel: CancellationToken,
    /// Retain revocation through the ACP handshake and conversation binding.
    pub cancel: CancellationToken,
    pub(crate) _startup: RunningRequest,
    pub process: SupervisedProcess,
    pub read: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    pub write: Box<dyn tokio::io::AsyncWrite + Send + Unpin>,
    pub forwarding: Forwarding,
    /// The program as it was started, for a terminal sign-in.
    pub command: AgentCommand,
    /// The agent's own environment; terminals it runs through Blade start with it.
    pub environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    pub approval: AgentApproval,
}

#[derive(Clone, Debug)]
pub struct AgentCommand {
    pub executable: std::path::PathBuf,
    pub args: Vec<String>,
    pub cwd: std::path::PathBuf,
}

/// What an agent's launch approval covers. A terminal sign-in starts the same
/// program again under it while its configuration and workspace are unchanged.
#[derive(Clone)]
pub struct AgentApproval {
    integration: Uuid,
    revision: String,
    workspace: WorkspaceIdentity,
    fingerprint: String,
    workspace_cancel: CancellationToken,
}

/// An agent approval covers its own launch and every MCP launch it is given.
fn agent_fingerprint(prepared: &PreparedTransport, forwarding: &Forwarding) -> String {
    super::store::fingerprint(
        format!("{}:{}", prepared.fingerprint(), forwarding.fingerprint).as_bytes(),
    )
}

fn agent_policy(
    directory: &std::path::Path,
    documents: &DocumentService,
    integration: Uuid,
) -> Result<super::config::IntegrationDefinition, RuntimeError> {
    let entry = connections::read_entry_policy(directory, documents, integration)?;
    if !matches!(entry.connection, ConnectionConfig::Acp { .. }) {
        return Err(RuntimeError::UnsupportedTransport);
    }
    Ok(entry)
}

pub(crate) struct RunningRequest {
    runtime: Arc<IntegrationRuntime>,
    id: Uuid,
}
impl Drop for RunningRequest {
    fn drop(&mut self) {
        if let Ok(mut requests) = self.runtime.requests.lock() {
            requests.running.remove(&self.id);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::integrations::config::{
        ConfigValue, IntegrationConfig, IntegrationDefinition, ProcessConfig,
    };
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Secrets(Mutex<HashMap<(Uuid, String), String>>);
    impl SecretStore for Secrets {
        fn get(&self, id: Uuid, name: &str) -> Result<Option<String>, RuntimeError> {
            Ok(self.0.lock().unwrap().get(&(id, name.into())).cloned())
        }
    }
    struct Fixture {
        _root: tempfile::TempDir,
        runtime: Arc<IntegrationRuntime>,
        documents: Arc<DocumentService>,
        secrets: Arc<Secrets>,
        revision: String,
        id: Uuid,
    }
    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let id = Uuid::new_v4();
            let secrets = Arc::new(Secrets::default());
            secrets
                .0
                .lock()
                .unwrap()
                .insert((id, "key".into()), "fixture-secret".into());
            let config = IntegrationConfig {
                entries: vec![IntegrationDefinition {
                    id,
                    name: "Fixture".into(),
                    enabled: false,
                    connection: ConnectionConfig::Acp {
                        process: ProcessConfig {
                            command: "/bin/sh".into(),
                            args: vec!["-c".into(), "sleep 60".into()],
                            cwd: None,
                            env: BTreeMap::from([(
                                "TOKEN".into(),
                                ConfigValue::Secret { name: "key".into() },
                            )]),
                        },
                        mcp_servers: vec![],
                    },
                }],
                ..Default::default()
            };
            let revision = IntegrationStore::new(root.path().into())
                .save("missing", config)
                .unwrap()
                .revision;
            Self {
                runtime: Arc::new(IntegrationRuntime::new(root.path().into(), secrets.clone())),
                documents: Arc::new(DocumentService::new(root.path().into())),
                _root: root,
                secrets,
                revision,
                id,
            }
        }
        fn prepare(&self) -> LaunchReview {
            self.runtime
                .prepare(self.id, self.revision.clone(), &self.documents)
                .unwrap()
        }
    }

    #[tokio::test]
    async fn protocol_rollback_revokes_probes_and_prepared_approvals() {
        let fixture = Fixture::new();
        let review = fixture.prepare();
        let store = IntegrationStore::new(fixture.runtime.directory.clone());
        let mut saved = store.load().unwrap();
        saved.config.acp_enabled = false;
        let saved = store.save(&saved.revision, saved.config).unwrap();
        fixture.runtime.reconcile_connections();
        assert!(fixture.runtime.requests.lock().unwrap().pending.is_empty());
        assert_eq!(
            fixture
                .runtime
                .prepare(fixture.id, saved.revision, &fixture.documents)
                .err(),
            Some(RuntimeError::IntegrationDisabled)
        );
        assert_eq!(
            fixture
                .runtime
                .run(review.ticket_id, fixture.documents.clone())
                .await
                .err(),
            Some(RuntimeError::ApprovalExpired)
        );
    }

    #[tokio::test]
    async fn disabling_acp_revokes_a_process_still_starting_its_session() {
        let fixture = Fixture::new();
        let store = IntegrationStore::new(fixture.runtime.directory.clone());
        let mut saved = store.load().unwrap();
        saved.config.entries[0].enabled = true;
        let saved = store.save(&saved.revision, saved.config).unwrap();
        let review = fixture
            .runtime
            .prepare_agent(fixture.id, saved.revision, &fixture.documents)
            .unwrap();
        let launched = fixture
            .runtime
            .launch_agent(review.ticket_id, fixture.documents.clone())
            .await
            .unwrap();
        assert!(!launched.cancel.is_cancelled());
        assert_eq!(fixture.runtime.requests.lock().unwrap().running.len(), 1);
        let mut saved = store.load().unwrap();
        saved.config.acp_enabled = false;
        store.save(&saved.revision, saved.config).unwrap();
        fixture.runtime.reconcile_connections();
        assert!(
            launched.cancel.is_cancelled(),
            "revocation survives process spawn until the session is installed"
        );
        launched.process.shutdown().await;
        drop(launched._startup);
        assert!(fixture.runtime.requests.lock().unwrap().running.is_empty());
    }

    #[tokio::test]
    async fn active_agent_policy_tracks_only_its_approved_launch_and_workspace() {
        use crate::integrations::{
            acp_session::tests::ready,
            agent_sessions::{AgentLaunch, LiveAgent, TranscriptQueue},
        };
        let fixture = Fixture::new();
        let store = IntegrationStore::new(fixture.runtime.directory.clone());
        let mut saved = store.load().unwrap();
        saved.config.entries[0].enabled = true;
        let saved = store.save(&saved.revision, saved.config).unwrap();
        let review = fixture
            .runtime
            .prepare_agent(fixture.id, saved.revision, &fixture.documents)
            .unwrap();
        let launched = fixture
            .runtime
            .launch_agent(review.ticket_id, fixture.documents.clone())
            .await
            .unwrap();
        let (_wire, session, _events) = ready().await;
        let live = LiveAgent::new(
            "c1".into(),
            fixture.id,
            "Agent".into(),
            session,
            Some("s1".into()),
            Arc::default(),
            TranscriptQueue::new(),
            launched.forwarding.view,
            Some(AgentLaunch {
                documents: fixture.documents.clone(),
                command: launched.command,
                environment: launched.environment,
                approval: launched.approval,
            }),
        );
        fixture
            .runtime
            .agents
            .install(live.clone(), launched.process, launched.workspace_cancel);
        assert_eq!(fixture.runtime.check_agent_policy(&live), Ok(()));
        let mut saved = store.load().unwrap();
        saved.config.symbols_index_enabled = false;
        store.save(&saved.revision, saved.config).unwrap();
        assert_eq!(
            fixture.runtime.check_agent_policy(&live),
            Ok(()),
            "unrelated preferences preserve the session"
        );
        fixture
            .secrets
            .0
            .lock()
            .unwrap()
            .insert((fixture.id, "key".into()), "changed".into());
        assert_eq!(
            fixture.runtime.check_agent_policy(&live),
            Err(RuntimeError::ConfigChanged)
        );
        fixture
            .secrets
            .0
            .lock()
            .unwrap()
            .insert((fixture.id, "key".into()), "fixture-secret".into());
        let mut saved = store.load().unwrap();
        saved.config.acp_enabled = false;
        store.save(&saved.revision, saved.config).unwrap();
        assert_eq!(
            fixture.runtime.check_agent_policy(&live),
            Err(RuntimeError::IntegrationDisabled)
        );
        fixture.runtime.watch_agent_policy(live.clone());
        tokio::time::timeout(Duration::from_secs(5), live.session.finished())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn approvals_are_single_use_and_bound_to_configuration_and_workspace() {
        let fixture = Fixture::new();
        let review = fixture.prepare();
        let json = serde_json::to_string(&review).unwrap();
        assert!(!json.contains("fixture-secret"));
        fixture.runtime.cancel(review.ticket_id);
        assert!(matches!(
            fixture
                .runtime
                .run(review.ticket_id, fixture.documents.clone())
                .await,
            Err(RuntimeError::ApprovalExpired)
        ));
        let review = fixture.prepare();
        let reopened = Arc::new(DocumentService::new(
            fixture.documents.workspace_root().into(),
        ));
        assert!(matches!(
            fixture.runtime.run(review.ticket_id, reopened).await,
            Err(RuntimeError::WorkspaceChanged)
        ));
        let review = fixture.prepare();
        fixture
            .secrets
            .0
            .lock()
            .unwrap()
            .insert((fixture.id, "key".into()), "changed-secret".into());
        assert!(matches!(
            fixture
                .runtime
                .run(review.ticket_id, fixture.documents.clone())
                .await,
            Err(RuntimeError::ConfigChanged)
        ));
        assert!(fixture.runtime.requests.lock().unwrap().running.is_empty());
        let review = fixture.prepare();
        fixture
            .runtime
            .requests
            .lock()
            .unwrap()
            .pending
            .get_mut(&review.ticket_id)
            .unwrap()
            .expires = Instant::now();
        assert!(matches!(
            fixture
                .runtime
                .run(review.ticket_id, fixture.documents.clone())
                .await,
            Err(RuntimeError::ApprovalExpired)
        ));
    }

    #[tokio::test]
    async fn cancelling_one_request_never_cancels_another_and_retirement_cancels_both() {
        let fixture = Fixture::new();
        let first = fixture.prepare();
        let second = fixture.prepare();
        let mut a = Box::pin(
            fixture
                .runtime
                .run(first.ticket_id, fixture.documents.clone()),
        );
        let mut b = Box::pin(
            fixture
                .runtime
                .run(second.ticket_id, fixture.documents.clone()),
        );
        tokio::select! { _ = &mut a => panic!("hung fixture completed"), _ = &mut b => panic!("hung fixture completed"), _ = tokio::time::sleep(Duration::from_millis(50)) => {} }
        fixture.runtime.cancel(first.ticket_id);
        assert_eq!(a.await.unwrap_err(), RuntimeError::Cancelled);
        assert!(
            !fixture.runtime.requests.lock().unwrap().running[&second.ticket_id]
                .1
                .is_cancelled()
        );
        fixture.documents.retire();
        assert_eq!(b.await.unwrap_err(), RuntimeError::WorkspaceChanged);
        assert!(fixture.runtime.requests.lock().unwrap().running.is_empty());
    }

    #[test]
    fn credentials_are_scoped_by_integration_id() {
        let fixture = Fixture::new();
        assert_eq!(fixture.secrets.get(Uuid::new_v4(), "key").unwrap(), None);
        assert!(fixture.secrets.get(fixture.id, "key").unwrap().is_some());
    }

    #[tokio::test]
    async fn stalled_peer_hits_the_runtime_deadline_and_releases_its_request() {
        let fixture = Fixture::new();
        let review = fixture.prepare();
        let result = tokio::time::timeout(
            Duration::from_secs(25),
            fixture
                .runtime
                .run(review.ticket_id, fixture.documents.clone()),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), RuntimeError::TimedOut);
        assert!(fixture.runtime.requests.lock().unwrap().running.is_empty());
    }

    #[tokio::test]
    async fn agents_launch_only_from_an_agent_ticket_under_workspace_policy() {
        let mut fixture = Fixture::new();
        assert_eq!(
            fixture
                .runtime
                .prepare_agent(fixture.id, fixture.revision.clone(), &fixture.documents)
                .err(),
            Some(RuntimeError::IntegrationDisabled)
        );
        let store = IntegrationStore::new(fixture.runtime.directory.clone());
        let mut snapshot = store.load().unwrap();
        snapshot.config.entries[0].enabled = true;
        fixture.revision = store
            .save(&snapshot.revision, snapshot.config)
            .unwrap()
            .revision;
        assert_eq!(
            fixture
                .runtime
                .prepare_connection(fixture.id, fixture.revision.clone(), &fixture.documents)
                .err(),
            Some(RuntimeError::UnsupportedTransport),
            "an agent is not an MCP server"
        );
        let review = fixture
            .runtime
            .prepare_agent(fixture.id, fixture.revision.clone(), &fixture.documents)
            .unwrap();
        assert!(matches!(review.target, ReviewTarget::Process { .. }));
        assert_eq!(
            fixture
                .runtime
                .connect(review.ticket_id, fixture.documents.clone())
                .await
                .err(),
            Some(RuntimeError::ApprovalExpired),
            "an agent ticket does not start a connection"
        );
        let review = fixture
            .runtime
            .prepare_agent(fixture.id, fixture.revision.clone(), &fixture.documents)
            .unwrap();
        let launched = fixture
            .runtime
            .launch_agent(review.ticket_id, fixture.documents.clone())
            .await
            .unwrap();
        assert_eq!(launched.integration, fixture.id);
        assert_eq!(launched.name, "Fixture");
        assert_eq!(launched.workspace, *fixture.documents.identity());
        assert_eq!(launched.command.args, ["-c", "sleep 60"]);
        let approval = launched.approval.clone();
        launched.process.shutdown().await;
        drop(launched._startup);
        assert_eq!(
            fixture
                .runtime
                .launch_agent(review.ticket_id, fixture.documents.clone())
                .await
                .err(),
            Some(RuntimeError::ApprovalExpired),
            "tickets are single use"
        );
        let again = fixture
            .runtime
            .relaunch_agent(&approval, fixture.documents.clone())
            .await
            .unwrap();
        assert_eq!(again.integration, fixture.id);
        again.process.shutdown().await;
        drop(again._startup);
        let mut snapshot = store.load().unwrap();
        if let ConnectionConfig::Acp { process, .. } = &mut snapshot.config.entries[0].connection {
            process.args = vec!["-c".into(), "sleep 30".into()];
        }
        store.save(&snapshot.revision, snapshot.config).unwrap();
        assert_eq!(
            fixture
                .runtime
                .relaunch_agent(&approval, fixture.documents.clone())
                .await
                .err(),
            Some(RuntimeError::ConfigChanged),
            "an approval covers only the program it approved"
        );
        assert!(fixture.runtime.requests.lock().unwrap().running.is_empty());
    }

    #[tokio::test]
    async fn a_saved_revision_change_revokes_a_prepared_launch() {
        let fixture = Fixture::new();
        let review = fixture.prepare();
        let store = IntegrationStore::new(fixture.runtime.directory.clone());
        let mut snapshot = store.load().unwrap();
        snapshot.config.entries[0].name = "Renamed".into();
        store.save(&snapshot.revision, snapshot.config).unwrap();
        assert_eq!(
            fixture
                .runtime
                .run(review.ticket_id, fixture.documents.clone())
                .await
                .unwrap_err(),
            RuntimeError::ConfigChanged
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_shutdown_waits_for_and_terminates_installed_acp_agent_process() {
        use crate::integrations::{
            acp_session::tests::ready,
            agent_sessions::{AgentLaunch, LiveAgent, TranscriptQueue},
        };
        use tokio::io::AsyncReadExt;

        let fixture = Fixture::new();
        let store = IntegrationStore::new(fixture.runtime.directory.clone());
        let mut saved = store.load().unwrap();
        saved.config.entries[0].enabled = true;
        if let ConnectionConfig::Acp { process, .. } = &mut saved.config.entries[0].connection {
            process.command = "/bin/sh".into();
            process.args = vec!["-c".into(), "sleep 60 & printf ready; wait".into()];
        }
        let saved = store.save(&saved.revision, saved.config).unwrap();
        let review = fixture
            .runtime
            .prepare_agent(fixture.id, saved.revision, &fixture.documents)
            .unwrap();
        let mut launched = fixture
            .runtime
            .launch_agent(review.ticket_id, fixture.documents.clone())
            .await
            .unwrap();
        let mut ready_buf = [0u8; 5];
        launched.read.read_exact(&mut ready_buf).await.unwrap();
        let mut stdout = launched.read;

        let (_wire, session, _events) = ready().await;
        let live = LiveAgent::new(
            "c-shutdown".into(),
            fixture.id,
            "Agent".into(),
            session,
            Some("s1".into()),
            Arc::default(),
            TranscriptQueue::new(),
            launched.forwarding.view,
            Some(AgentLaunch {
                documents: fixture.documents.clone(),
                command: launched.command,
                environment: launched.environment,
                approval: launched.approval,
            }),
        );
        fixture
            .runtime
            .agents
            .install(live.clone(), launched.process, launched.workspace_cancel);
        drop(launched._startup);

        fixture.runtime.shutdown().await;
        assert!(fixture.runtime.agents.is_quiet());
        assert!(live.session.is_finished());
        let mut tail = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), stdout.read_to_end(&mut tail))
            .await
            .expect("agent process stdout must close during runtime shutdown")
            .unwrap();
    }
}
