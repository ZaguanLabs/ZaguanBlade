//! Native conversation owner for catalog snapshots, desktop permissions and calls.
use super::{
    call_result::{CallFailure, CallOutcome},
    connections::ConnectionPhase,
    elicitation::{ElicitationView, Prompt, Request},
    native_catalog::{ExcludedTool, NativeCatalog, MAX_NATIVE_TOOLS},
    permissions::{CallContext, CallReview},
    result_artifact,
    runtime::IntegrationRuntime,
    RuntimeError,
};
use crate::{document_service::DocumentService, protocol::ToolCall, tools::ToolResult};
use rmcp::model::{ElicitResult, ElicitationAction};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Decision {
    review: CallReview,
    context: CallContext,
    sender: oneshot::Sender<()>,
}
// Dropping a waiting invocation must remove its UI request and revoke its
// context even if its future is abandoned before normal cleanup runs.
struct PendingReviewGuard<'a> {
    turn: &'a NativeMcpTurn,
    id: Uuid,
    cancel: CancellationToken,
}
impl Drop for PendingReviewGuard<'_> {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Ok(mut pending) = self.turn.pending.lock() {
            pending.remove(&self.id);
        }
    }
}
struct PendingElicitation {
    call_id: String,
    view: ElicitationView,
    respond: oneshot::Sender<ElicitResult>,
}

pub use super::elicitation::ElicitationAnswer;

#[derive(Serialize)]
pub struct TurnState {
    pub turn_id: Uuid,
    pub conversation_id: Uuid,
    pub available: usize,
    pub limit: usize,
    pub excluded: Vec<ExcludedTool>,
    pub blocked: Option<&'static str>,
    pub pending: Vec<CallReview>,
    pub elicitations: Vec<ElicitationView>,
}
pub struct NativeMcpTurn {
    pub id: Uuid,
    pub conversation: Uuid,
    documents: Arc<DocumentService>,
    runtime: Arc<IntegrationRuntime>,
    pub cancel: CancellationToken,
    catalog: NativeCatalog,
    pending: Mutex<HashMap<Uuid, Decision>>,
    elicitations: Mutex<HashMap<Uuid, PendingElicitation>>,
    seen: Mutex<HashSet<String>>,
    blocked: Mutex<Option<&'static str>>,
    /// Tools a cloud request left out, by the name the model would call.
    withheld: Mutex<Vec<(String, ExcludedTool)>>,
    /// The project's YOLO mode: calls are allowed without asking.
    auto_approve: AtomicBool,
}
impl NativeMcpTurn {
    pub fn new(
        runtime: Arc<IntegrationRuntime>,
        documents: Arc<DocumentService>,
        conversation: Uuid,
        remote: bool,
    ) -> Result<Arc<Self>, RuntimeError> {
        let mut catalog = NativeCatalog::default();
        let statuses = runtime.connections.statuses(&documents)?;
        let remote = remote
            && statuses
                .iter()
                .any(|status| status.phase == ConnectionPhase::Connected && status.tools > 0);
        if !remote {
            for status in statuses {
                if status.phase != ConnectionPhase::Connected {
                    continue;
                }
                if let Ok(snapshot) = runtime
                    .connections
                    .catalog(status.connection_id, &documents)
                {
                    let binding = snapshot.tools().first().and_then(|tool| {
                        runtime
                            .connections
                            .call_binding(
                                &super::permissions::CallTarget {
                                    connection_id: status.connection_id,
                                    alias: tool.alias.clone(),
                                    catalog_revision: snapshot.revision().into(),
                                },
                                &documents,
                            )
                            .ok()
                    });
                    if let Some(binding) = binding {
                        catalog.add(
                            status.connection_id,
                            status.integration_id,
                            &binding.definition.name,
                            &snapshot,
                        );
                    }
                }
            }
        }
        Ok(Arc::new(Self {
            id: Uuid::new_v4(),
            conversation,
            documents,
            runtime,
            cancel: CancellationToken::new(),
            catalog,
            pending: Mutex::new(HashMap::new()),
            elicitations: Mutex::new(HashMap::new()),
            seen: Mutex::new(HashSet::new()),
            blocked: Mutex::new(remote.then_some("remote")),
            withheld: Mutex::new(Vec::new()),
            auto_approve: AtomicBool::new(false),
        }))
    }
    /// Allow every call in this turn without asking, as YOLO mode does for
    /// commands. Each call still goes through the same review and checks.
    pub fn set_auto_approve(&self, enabled: bool) {
        self.auto_approve.store(enabled, Ordering::Release);
    }
    pub fn has_tools(&self) -> bool {
        !self.catalog.tools.is_empty()
    }
    pub fn is_current(&self) -> bool {
        !self.cancel.is_cancelled() && !self.documents.cancellation().is_cancelled()
    }
    pub fn matches(&self, documents: &DocumentService, conversation: &str) -> bool {
        self.documents.identity() == documents.identity()
            && self.conversation.to_string() == conversation
    }
    pub fn state(&self) -> Result<TurnState, RuntimeError> {
        let closed = self.cancel.is_cancelled() || self.documents.cancellation().is_cancelled();
        let pending = if closed {
            Vec::new()
        } else {
            self.pending
                .lock()
                .map_err(|_| RuntimeError::Busy)?
                .values()
                .map(|entry| entry.review.clone())
                .collect()
        };
        let elicitations = if closed {
            Vec::new()
        } else {
            let mut guard = self.elicitations.lock().map_err(|_| RuntimeError::Busy)?;
            guard.retain(|_, pending| !pending.respond.is_closed());
            guard.values().map(|entry| entry.view.clone()).collect()
        };
        let withheld = self.withheld.lock().map_err(|_| RuntimeError::Busy)?;
        Ok(TurnState {
            turn_id: self.id,
            conversation_id: self.conversation,
            available: self.catalog.tools.len() - withheld.len(),
            limit: MAX_NATIVE_TOOLS,
            excluded: self
                .catalog
                .excluded
                .iter()
                .chain(withheld.iter().map(|(_, tool)| tool))
                .cloned()
                .collect(),
            blocked: *self.blocked.lock().map_err(|_| RuntimeError::Busy)?,
            pending,
            elicitations,
        })
    }
    pub fn schemas(&self) -> Vec<Value> {
        if self.cancel.is_cancelled() || self.documents.cancellation().is_cancelled() {
            return Vec::new();
        }
        if self
            .blocked
            .lock()
            .map(|reason| reason.is_some())
            .unwrap_or(true)
        {
            return Vec::new();
        }
        self.catalog
            .tools
            .values()
            .map(|tool| tool.schema.clone())
            .collect()
    }
    pub fn block(&self, reason: &'static str) {
        if let Ok(mut blocked) = self.blocked.lock() {
            *blocked = Some(reason);
        }
    }
    /// Blocks the turn unless it already is, keeping the first reason.
    fn block_if_open(&self, reason: &'static str) {
        if let Ok(mut blocked) = self.blocked.lock() {
            blocked.get_or_insert(reason);
        }
    }
    /// `tool_catalog.external` for a Zaguán cloud request. Tools zcoderd could
    /// not accept are withheld and shown as excluded.
    pub fn cloud_tools(&self) -> Vec<Value> {
        if !self.is_current() || self.blocked.lock().map(|b| b.is_some()).unwrap_or(true) {
            return Vec::new();
        }
        let (entries, excluded) = self.catalog.cloud_entries();
        if let Ok(mut withheld) = self.withheld.lock() {
            *withheld = excluded;
        }
        entries
    }
    /// The cloud server cannot take MCP tools, so this turn has none.
    pub fn cloud_unsupported(&self) {
        if self.has_tools() {
            self.block_if_open("cloud_unsupported");
        }
    }
    /// zcoderd's acknowledgement of the catalog sent with this turn. Without a
    /// matching revision the tools the model sees are unknown, so none are used.
    pub fn cloud_acknowledged(
        &self,
        acknowledged: bool,
        omitted: &[crate::blade_ws_client::OmittedTool],
    ) {
        if !acknowledged {
            self.block_if_open("cloud_unacknowledged");
            return;
        }
        let Ok(mut withheld) = self.withheld.lock() else {
            return;
        };
        for omission in omitted {
            let Some(tool) = self.catalog.tools.get(&omission.alias) else {
                continue;
            };
            if withheld.iter().any(|(name, _)| *name == omission.alias) {
                continue;
            }
            withheld.push((
                omission.alias.clone(),
                ExcludedTool {
                    server_name: tool.server_name.clone(),
                    tool_name: tool.original_name.clone(),
                    reason: if omission.reason == "tool_limit" {
                        "budget"
                    } else {
                        "schema"
                    },
                },
            ));
        }
    }
    pub fn respond(&self, request: Uuid, allow: bool) -> Result<(), RuntimeError> {
        if self.cancel.is_cancelled() || self.documents.cancellation().is_cancelled() {
            return Err(RuntimeError::Cancelled);
        }
        let mut pending = self.pending.lock().map_err(|_| RuntimeError::Busy)?;
        let decision = pending.get(&request).ok_or(RuntimeError::ApprovalExpired)?;
        self.runtime
            .decide_tool_call(&decision.context, request, allow)?;
        if let Some(decision) = pending.remove(&request) {
            let _ = decision.sender.send(());
        }
        Ok(())
    }
    /// Atomically validate liveness, cancellation, and form input, then claim
    /// the pending elicitation so concurrent callers cannot double-open a URL
    /// or send answers to an expired/cancelled prompt.
    pub fn claim_elicitation(
        &self,
        request: Uuid,
        answer: ElicitationAnswer,
        content: Option<Value>,
    ) -> Result<ClaimedElicitation, RuntimeError> {
        if self.cancel.is_cancelled() || self.documents.cancellation().is_cancelled() {
            return Err(RuntimeError::Cancelled);
        }
        let mut elicitations = self.elicitations.lock().map_err(|_| RuntimeError::Busy)?;
        elicitations.retain(|_, pending| !pending.respond.is_closed());
        let pending = elicitations
            .get(&request)
            .ok_or(RuntimeError::ApprovalExpired)?;
        if pending.respond.is_closed() {
            elicitations.remove(&request);
            return Err(RuntimeError::ApprovalExpired);
        }
        let (result, url_to_open) = match (answer, &pending.view.request) {
            (ElicitationAnswer::Accept, Request::Form { fields }) => {
                let content = super::elicitation::validate(
                    fields,
                    &content.ok_or(RuntimeError::InvalidArguments)?,
                )?;
                (
                    ElicitResult::new(ElicitationAction::Accept).with_content(content),
                    None,
                )
            }
            (ElicitationAnswer::Accept, Request::Url { url, .. }) => (
                ElicitResult::new(ElicitationAction::Accept),
                Some(url.clone()),
            ),
            (ElicitationAnswer::Decline, _) => {
                (ElicitResult::new(ElicitationAction::Decline), None)
            }
            (ElicitationAnswer::Cancel, _) => (ElicitResult::new(ElicitationAction::Cancel), None),
        };
        let pending = elicitations
            .remove(&request)
            .ok_or(RuntimeError::ApprovalExpired)?;
        Ok(ClaimedElicitation {
            url_to_open,
            respond: pending.respond,
            result,
        })
    }

    fn show(&self, prompt: Prompt, call_id: &str, server_name: &str, tool_name: &str) {
        const MAX_PENDING_ELICITATIONS: usize = 8;
        if self.cancel.is_cancelled() || self.documents.cancellation().is_cancelled() {
            let _ = prompt
                .respond
                .send(ElicitResult::new(ElicitationAction::Cancel));
            return;
        }
        let request_id = Uuid::new_v4();
        let view = ElicitationView {
            request_id,
            server_name: server_name.to_owned(),
            tool_name: tool_name.to_owned(),
            message: prompt.message,
            request: prompt.request,
        };
        if let Ok(mut elicitations) = self.elicitations.lock() {
            elicitations.retain(|_, pending| !pending.respond.is_closed());
            if elicitations.len() >= MAX_PENDING_ELICITATIONS {
                let _ = prompt
                    .respond
                    .send(ElicitResult::new(ElicitationAction::Decline));
                return;
            }
            elicitations.insert(
                request_id,
                PendingElicitation {
                    call_id: call_id.to_owned(),
                    view,
                    respond: prompt.respond,
                },
            );
        }
    }

    pub async fn execute(&self, call: &ToolCall) -> ToolResult {
        let tool = self.catalog.tools.get(&call.function.name);
        let outcome = self.execute_inner(call).await;
        let (success, payload) = match outcome {
            Ok(result) => {
                let directory = self.runtime.directory.clone();
                let projection = json!({"text":result.text,"truncated":result.text_truncated,"non_text_blocks":result.non_text_blocks,"is_error":result.is_error});
                let success = !result.is_error;
                let artifact =
                    tokio::task::spawn_blocking(move || result_artifact::save(&directory, &result))
                        .await
                        .ok()
                        .and_then(Result::ok);
                (
                    success,
                    json!({"projection":projection,"artifact":artifact,"artifact_unavailable":artifact.is_none(),"outcome":"completed"}),
                )
            }
            Err(error) if error.outcome == CallOutcome::NotStarted => (
                false,
                json!({"error":error.code,"outcome":error.outcome,"retry":false}),
            ),
            Err(error) => {
                // Retain uncertain outcomes even if the owning conversation or
                // workspace closes before the orchestrator can update history.
                let directory = self.runtime.directory.clone();
                let scope = super::permissions::CallScope {
                    workspace: self.documents.identity().clone(),
                    conversation_id: self.conversation,
                    turn_id: self.id,
                    call_id: call.id.clone(),
                };
                let value = json!({"schema_version":1,"scope":scope,"target":tool.map(|tool| &tool.target),"error":error.code,"outcome":error.outcome});
                let artifact = tokio::task::spawn_blocking(move || {
                    result_artifact::save_value(&directory, &scope, &value)
                })
                .await
                .ok()
                .and_then(Result::ok);
                (
                    false,
                    json!({"error":error.code,"outcome":error.outcome,"retry":false,"artifact":artifact,"artifact_unavailable":artifact.is_none()}),
                )
            }
        };
        let content = json!({"mcp_result_version":1,"server":tool.map(|t| t.server_name.as_str()),"tool":tool.map(|t| t.original_name.as_str()),
            "alias":call.function.name,"turn_id":self.id,"conversation_id":self.conversation,"result":payload}).to_string();
        ToolResult {
            success,
            content,
            error: None,
            skipped: false,
        }
    }
    async fn execute_inner(
        &self,
        call: &ToolCall,
    ) -> Result<super::call_result::McpCallResult, CallFailure> {
        if self
            .blocked
            .lock()
            .map_err(|_| RuntimeError::Busy)?
            .is_some()
        {
            return Err(RuntimeError::PermissionDenied.into());
        }
        let tool = self
            .catalog
            .tools
            .get(&call.function.name)
            .ok_or(RuntimeError::InvalidCatalog)?;
        if self
            .withheld
            .lock()
            .map_err(|_| RuntimeError::Busy)?
            .iter()
            .any(|(name, _)| *name == call.function.name)
        {
            return Err(RuntimeError::InvalidCatalog.into());
        }
        if call.id.is_empty() || call.id.len() > 256 || call.id.chars().any(char::is_control) {
            return Err(RuntimeError::InvalidArguments.into());
        }
        {
            let mut seen = self.seen.lock().map_err(|_| RuntimeError::Busy)?;
            if seen.len() >= 32 || !seen.insert(call.id.clone()) {
                return Err(RuntimeError::CallLimit.into());
            }
        }
        if call.function.arguments.len() > super::call_result::MAX_ARGUMENT_BYTES {
            return Err(RuntimeError::OutputLimit.into());
        }
        let arguments = serde_json::from_str(&call.function.arguments)
            .map_err(|_| RuntimeError::InvalidArguments)?;
        // Requests for input reach this conversation only while this call runs.
        let (sink, mut prompts) = mpsc::channel(4);
        let context = CallContext::new(
            &self.documents,
            self.conversation,
            self.id,
            call.id.clone(),
            self.cancel.child_token(),
        )?
        .with_elicitation(sink);
        let connection_cancel = self
            .runtime
            .connections
            .call_binding(&tool.target, &self.documents)?
            .cancel;
        let review = self.runtime.prepare_tool_call(
            &self.documents,
            &context,
            tool.target.clone(),
            arguments,
        )?;
        let id = review.request_id;
        let (server_name, tool_name) = (review.server_name.clone(), review.tool_name.clone());
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().map_err(|_| RuntimeError::Busy)?.insert(
            id,
            Decision {
                review,
                context: context.clone(),
                sender,
            },
        );
        let _pending_guard = PendingReviewGuard {
            turn: self,
            id,
            cancel: context.cancel.clone(),
        };
        if self.auto_approve.load(Ordering::Acquire) {
            self.respond(id, true)?;
            eprintln!("[MCP] Auto-approved {server_name} / {tool_name} (YOLO mode)");
        } else {
            eprintln!("[MCP] Waiting for approval of {server_name} / {tool_name} (request {id})");
        }
        let workspace_cancel = self.documents.cancellation();
        let decision = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Err(RuntimeError::Cancelled),
            _ = workspace_cancel.cancelled() => Err(RuntimeError::WorkspaceChanged),
            _ = connection_cancel.cancelled() => Err(RuntimeError::ConnectionNotReady),
            result = tokio::time::timeout(Duration::from_secs(60), receiver) => result.map_err(|_| RuntimeError::ApprovalExpired).and_then(|result| result.map_err(|_| RuntimeError::Cancelled)),
        };
        self.pending
            .lock()
            .map_err(|_| RuntimeError::Busy)?
            .remove(&id);
        if let Err(error) = &decision {
            eprintln!("[MCP] {server_name} / {tool_name} was not approved: {error:?}");
        }
        decision?;
        let _elicitations = ElicitationGuard {
            turn: self,
            call_id: &call.id,
        };
        let execution = self
            .runtime
            .execute_tool_call(self.documents.clone(), &context, id);
        tokio::pin!(execution);
        let result = loop {
            tokio::select! {
                result = &mut execution => break result,
                Some(prompt) = prompts.recv() => self.show(prompt, &call.id, &server_name, &tool_name),
            }
        };
        // Do not let the next model round retry an uncertain operation under a
        // fresh call ID. A new user turn is required before any more MCP work.
        if result
            .as_ref()
            .err()
            .is_some_and(|error| error.outcome == CallOutcome::Unknown)
        {
            self.block("uncertain");
        }
        result
    }
}
/// Longest `content` zcoderd accepts in an external tool result.
const MAX_CLOUD_RESULT_BYTES: usize = 16 * 1024;

/// What a Zaguán cloud model gets back for an MCP call: the text projection
/// or the error code, at most 16 KiB, and whether the call ran. Rich content
/// and the saved result stay on this machine.
pub fn cloud_result(result: &ToolResult) -> crate::blade_ws_client::ToolResult {
    let envelope: Value = serde_json::from_str(&result.content).unwrap_or(Value::Null);
    let payload = &envelope["result"];
    let error = payload["error"].as_str().map(str::to_owned);
    let outcome = payload["outcome"].as_str().unwrap_or("unknown").to_owned();
    let mut content = match &error {
        Some(code) => format!("The MCP call failed: {code}."),
        None => payload["projection"]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    let hidden = payload["projection"]["non_text_blocks"]
        .as_u64()
        .unwrap_or(0);
    let mut note = String::new();
    if hidden > 0 {
        note = format!("\n[{hidden} non-text blocks stayed on the user's machine]");
    }
    if payload["projection"]["truncated"].as_bool() == Some(true)
        || content.len() + note.len() > MAX_CLOUD_RESULT_BYTES
    {
        note.push_str("\n[truncated]");
    }
    let mut end = MAX_CLOUD_RESULT_BYTES
        .saturating_sub(note.len())
        .min(content.len());
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    content.truncate(end);
    content.push_str(&note);
    crate::blade_ws_client::ToolResult {
        success: result.success && error.is_none() && outcome == "completed",
        content,
        error,
        outcome: Some(outcome),
    }
}

/// An atomically claimed elicitation ready to open its URL (if accepted) and
/// deliver the answer to the waiting MCP tool call.
pub struct ClaimedElicitation {
    url_to_open: Option<String>,
    respond: oneshot::Sender<ElicitResult>,
    result: ElicitResult,
}

impl ClaimedElicitation {
    pub fn url_to_open(&self) -> Option<&str> {
        self.url_to_open.as_deref()
    }

    pub fn finish(self) -> Result<(), RuntimeError> {
        self.respond
            .send(self.result)
            .map_err(|_| RuntimeError::ApprovalExpired)
    }
}

/// Requests left unanswered when their call ends are withdrawn; dropping the
/// answer channel tells the server the user cancelled.
struct ElicitationGuard<'a> {
    turn: &'a NativeMcpTurn,
    call_id: &'a str,
}
impl Drop for ElicitationGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut elicitations) = self.turn.elicitations.lock() {
            elicitations.retain(|_, pending| pending.call_id != self.call_id);
        }
    }
}

impl Drop for NativeMcpTurn {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(result: Value) -> ToolResult {
        ToolResult {
            success: result["error"].is_null(),
            content: json!({"mcp_result_version":1,"result":result}).to_string(),
            error: None,
            skipped: false,
        }
    }

    #[test]
    fn cloud_results_are_bounded_text_with_their_outcome() {
        let long = envelope(json!({"outcome":"completed",
            "projection":{"text":"é".repeat(20_000),"truncated":false,"non_text_blocks":2,"is_error":false}}));
        let sent = cloud_result(&long);
        assert!(sent.success);
        assert!(sent.content.len() <= MAX_CLOUD_RESULT_BYTES);
        assert!(sent.content.ends_with("[truncated]"));
        assert!(sent.content.contains("2 non-text blocks"));
        assert_eq!(sent.outcome.as_deref(), Some("completed"));

        let tool_error = envelope(json!({"outcome":"completed",
            "projection":{"text":"no such file","truncated":false,"non_text_blocks":0,"is_error":true}}));
        let sent = cloud_result(&ToolResult {
            success: false,
            ..tool_error
        });
        assert!(!sent.success);
        assert_eq!(sent.content, "no such file");
        assert_eq!(sent.error, None);

        let unknown = cloud_result(&envelope(
            json!({"error":"timed_out","outcome":"unknown","retry":false}),
        ));
        assert!(!unknown.success);
        assert_eq!(unknown.error.as_deref(), Some("timed_out"));
        assert_eq!(unknown.outcome.as_deref(), Some("unknown"));
        assert!(unknown.content.contains("timed_out"));

        let garbled = cloud_result(&ToolResult {
            success: true,
            content: "not json".into(),
            error: None,
            skipped: false,
        });
        assert!(!garbled.success);
        assert_eq!(garbled.outcome.as_deref(), Some("unknown"));
    }
}
