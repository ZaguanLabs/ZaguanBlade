//! Opt-in qualification against an installed, authenticated agent. This uses
//! the production transport, process supervisor, callbacks and session actor.
use super::{
    acp_files::{NoJournal, WorkspaceFiles},
    acp_session::{AcpEvent, AcpSession, ContentView, PromptPart, SessionSetup, TurnRecorder},
    acp_terminals::Terminals,
    config::{ConfigValue, ProcessConfig},
    credentials::SecretStore,
    process::{PreparedProcess, SupervisedProcess},
    RuntimeError,
};
use agent_client_protocol::schema::v1::{
    McpServer, McpServerStdio, PermissionOptionKind, StopReason,
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use uuid::Uuid;

struct TestSecrets {
    integration: Uuid,
    values: BTreeMap<String, String>,
}
impl SecretStore for TestSecrets {
    fn get(&self, integration: Uuid, name: &str) -> Result<Option<String>, RuntimeError> {
        Ok((integration == self.integration)
            .then(|| self.values.get(name).cloned())
            .flatten())
    }
}

#[tokio::test]
#[ignore = "requires ZBLADE_ACP_BINARY and an authenticated real agent; may use model credits"]
async fn installed_agent_live_qualification() {
    let binary = std::env::var("ZBLADE_ACP_BINARY").expect("explicit installed agent required");
    let args = std::env::var("ZBLADE_ACP_ARGS")
        .map(|value| serde_json::from_str(&value).expect("JSON argument array"))
        .unwrap_or_else(|_| vec!["acp".into()]);
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("fixture.txt"), "Blade ACP fixture\n").unwrap();
    let integration = Uuid::new_v4();
    let mut secrets = TestSecrets {
        integration,
        values: BTreeMap::new(),
    };
    let mut env = BTreeMap::new();
    // Explicitly selected credentials follow the production secret-reference
    // path, without changing the user's keyring or inheriting all shell secrets.
    for name in std::env::var("ZBLADE_ACP_ENV_NAMES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let value =
            std::env::var(name).unwrap_or_else(|_| panic!("selected credential unavailable"));
        secrets.values.insert(name.into(), value);
        env.insert(name.into(), ConfigValue::Secret { name: name.into() });
    }
    let process = PreparedProcess::resolve(
        &ProcessConfig {
            command: binary,
            args,
            cwd: None,
            env,
        },
        integration,
        root.path(),
        &secrets,
    )
    .unwrap();
    let documents = Arc::new(crate::document_service::DocumentService::new(
        root.path().into(),
    ));
    let mut setup: SessionSetup = root.path().to_owned().into();
    setup.files = Some(Arc::new(WorkspaceFiles::new(
        documents,
        Arc::new(NoJournal),
    )));
    setup.terminals = Some(Arc::new(Terminals::new(
        root.path().into(),
        process.environment(),
    )));
    setup.terminal_login = true;
    if let Ok(binary) = std::env::var("ZBLADE_BIT_LANTERN_BINARY") {
        std::fs::write(
            root.path().join("fixture.rs"),
            "pub fn blade_fixture_symbol() -> u32 { 42 }\n",
        )
        .unwrap();
        setup.mcp_servers.push(McpServer::Stdio(
            McpServerStdio::new("Bit Lantern", binary).args(vec![
                "mcp".into(),
                "--workspace".into(),
                root.path().to_string_lossy().into(),
                "--cache-dir".into(),
                root.path().join("index-cache").to_string_lossy().into(),
            ]),
        ));
    }
    let (owner, read, write) = SupervisedProcess::spawn(&process).unwrap();
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let start = AcpSession::start(
        read,
        write,
        setup.clone(),
        Arc::new(move |event| {
            let _ = tx.send(event);
        }),
    )
    .await;
    let started = match start {
        Ok(started) => started,
        Err(error) => {
            owner.shutdown().await;
            panic!("real agent startup: {error:?}");
        }
    };
    eprintln!(
        "agent capabilities: {}",
        serde_json::to_string(&*started.session.snapshot).unwrap()
    );
    eprintln!(
        "session setting categories: {:?}",
        started
            .session
            .config()
            .options
            .iter()
            .map(|option| &option.category)
            .collect::<Vec<_>>()
    );
    let session_id = started.session_id.clone();
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        if session_id.is_none() { return Err("agent requires interactive sign-in".to_owned()); }
        // Reapply a reported setting to exercise config negotiation without
        // changing the user's chosen model or permission mode.
        if let Some(option) = started.session.config().options.first() {
            use super::acp_config::{ConfigChange, ConfigKindView};
            let change = match &option.kind {
                ConfigKindView::Select { current_value, .. } => ConfigChange::Select { config_id: option.id.clone(), value: current_value.clone() },
                ConfigKindView::Boolean { current_value } => ConfigChange::Boolean { config_id: option.id.clone(), value: *current_value },
            };
            started.session.configure(change).await.map_err(|error| format!("configure: {error:?}"))?;
            eprintln!("session configuration accepted");
        }
        if let Ok(value) = std::env::var("ZBLADE_ACP_MODEL") {
            let config = started.session.config();
            let option = config.options.iter().find(|option| option.category.as_deref() == Some("model")).ok_or("agent offers no model option")?;
            started.session.configure(super::acp_config::ConfigChange::Select { config_id: option.id.clone(), value }).await.map_err(|error| format!("qualification model: {error:?}"))?;
            eprintln!("qualification session model accepted");
        }
        let prompt = std::env::var("ZBLADE_ACP_PROMPT").unwrap_or_else(|_| "Reply with exactly BLADE_ACP_OK. Do not run tools, read files or change anything.".into());
        let expected = std::env::var("ZBLADE_ACP_EXPECT").unwrap_or_else(|_| "BLADE_ACP_OK".into());
        let allow_tools = std::env::var("ZBLADE_ACP_ALLOW_ONCE").as_deref() == Ok("1");
        let mut parts = vec![PromptPart::Text(prompt)];
        if std::env::var("ZBLADE_ACP_IMAGE").as_deref() == Ok("1") {
            parts.push(PromptPart::Image { mime_type: "image/png".into(),
                data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC".into() });
        }
        let turn = started.session.prompt(parts).await.map_err(|error| format!("prompt: {error:?}"))?;
        let mut recorder = TurnRecorder::default();
        let mut text = String::new();
        let mut tools = 0;
        let mut permissions = 0;
        let mut terminals = 0;
        let mut writes = 0;
        while let Some(event) = events.recv().await {
            let finished = recorder.observe(&event, "Qualification agent");
            match event {
                AcpEvent::MessageChunk { content: ContentView::Text { text: part }, .. } => text.push_str(&part),
                AcpEvent::ToolCall { call, .. } => { tools += 1; eprintln!("tool: {} ({:?})", call.title, call.status); },
                AcpEvent::Terminal { .. } => terminals += 1,
                AcpEvent::FileWritten { .. } => writes += 1,
                AcpEvent::Permission { request, .. } => {
                    permissions += 1;
                    let choice = if allow_tools { request.options.iter().find(|option| option.kind == PermissionOptionKind::AllowOnce).map(|option| option.id.clone()) } else { None };
                    started.session.answer_permission(request.request_id, choice).await.map_err(|error| format!("permission: {error:?}"))?;
                }
                AcpEvent::TurnFailed { error, .. } | AcpEvent::Exited { error: Some(error) } => return Err(format!("agent turn: {error:?}")),
                AcpEvent::TurnEnded { turn: ended, stop_reason } if ended == turn => {
                    eprintln!("turn: {stop_reason:?}; text bytes: {}; tool updates: {tools}; permission requests: {permissions}; terminal updates: {terminals}; file callbacks: {writes}", text.len());
                    if stop_reason != StopReason::EndTurn { return Err(format!("unexpected stop: {stop_reason:?}")); }
                    if !text.contains(&expected) { return Err("expected reply marker missing".into()); }
                    if text.trim().is_empty() { return Err("no streamed reply".into()); }
                    if let Ok(expected_file) = std::env::var("ZBLADE_ACP_EXPECT_FILE") {
                        let actual = std::fs::read_to_string(root.path().join("fixture.txt")).map_err(|_| "fixture file missing")?;
                        if actual.trim() != expected_file { return Err("fixture edit did not match".into()); }
                    }
                    let stored = finished.ok_or("turn not recorded")?;
                    let json = serde_json::to_vec(&stored.activity).unwrap();
                    let _: super::acp_session::AgentActivity = serde_json::from_slice(&json).unwrap();
                    return Ok(());
                }
                _ => {}
            }
        }
        Err("agent stream ended before the turn".into())
    }).await;
    started.session.close();
    owner.shutdown().await;
    assert!(matches!(result, Ok(Ok(()))), "real-agent turn: {result:?}");

    // Continue the actual session using the production resume/load/new policy.
    setup.resume = session_id;
    let (owner, read, write) = SupervisedProcess::spawn(&process).unwrap();
    let reopened = AcpSession::start(read, write, setup, Arc::new(|_| {})).await;
    if let Ok(started) = &reopened {
        eprintln!("reconnect: {:?}", started.session.reopened());
        started.session.close();
    }
    owner.shutdown().await;
    assert!(
        reopened.is_ok_and(|started| started.session_id.is_some()),
        "real-agent reconnect failed"
    );
}
