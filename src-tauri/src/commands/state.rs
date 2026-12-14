//! State Commands
//!
//! Tauri commands for querying core state and feature flags.

use std::collections::HashMap;

use serde::Serialize;
use tauri::{Manager, State};

use crate::app_state::AppState;
use crate::blade_protocol::Version;
use crate::commands::require_main_window;
use crate::config::RemoteAiConfig;
use crate::core_state::{
    ChatStateSnapshot, CoreStateSnapshot, EditorStateSnapshot, PendingApproval, ProtocolInfo,
    TerminalStateSnapshot, WorkspaceStateSnapshot,
};
use crate::feature_flags::FeatureFlagsSnapshot;
use crate::project_state::ProjectState;

#[derive(Clone, Serialize)]
pub struct BootstrapState {
    pub core_state: CoreStateSnapshot,
    pub feature_flags: FeatureFlagsSnapshot,
    pub remote_settings: RemoteAiConfig,
    pub user_id: Option<String>,
    pub has_zblade_directory: Option<bool>,
    pub runtime_debug_flags: HashMap<String, String>,
    pub project_state: Option<ProjectState>,
    pub auto_approve_run_commands: bool,
}

fn build_core_state_snapshot(state: &AppState) -> CoreStateSnapshot {
    let workspace_root = state.workspace.lock().unwrap().workspace.clone();

    let project_id = workspace_root
        .as_ref()
        .and_then(|path| crate::project::get_existing_project_id(path));

    let workspace_snapshot = WorkspaceStateSnapshot {
        path: workspace_root
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        project_id,
    };

    let editor_snapshot = {
        let active_file = state.active_file.lock().unwrap();
        let open_files = state.open_files.lock().unwrap();
        let cursor_line = state.cursor_line.lock().unwrap();
        let cursor_column = state.cursor_column.lock().unwrap();
        let selection_start = state.selection_start_line.lock().unwrap();
        let selection_end = state.selection_end_line.lock().unwrap();

        EditorStateSnapshot {
            active_file: active_file.clone(),
            open_files: open_files.clone(),
            cursor_line: cursor_line.map(|line| line as u32),
            cursor_column: cursor_column.map(|column| column as u32),
            selection_start: selection_start.map(|line| line as u32),
            selection_end: selection_end.map(|line| line as u32),
        }
    };

    let chat_snapshot = {
        let chat_manager = state.chat_manager.lock().unwrap();
        let conversation = state.conversation.lock().unwrap();

        ChatStateSnapshot {
            session_id: chat_manager.session_id.clone(),
            message_count: conversation.absolute_len(),
            is_generating: chat_manager.streaming || chat_manager.rx.is_some(),
            selected_model: None,
        }
    };

    let terminals: Vec<TerminalStateSnapshot> = vec![];
    let pending_approvals: Vec<PendingApproval> = vec![];

    CoreStateSnapshot {
        protocol: ProtocolInfo {
            version: Version::CURRENT,
            capabilities: CoreStateSnapshot::default_capabilities(),
        },
        workspace: workspace_snapshot,
        editor: editor_snapshot,
        chat: chat_snapshot,
        terminals,
        pending_approvals,
    }
}

/// Returns the startup bootstrap payload used to hydrate the frontend shell
/// in a single atomic roundtrip (avoiding sequential post-mount waterfalls).
#[tauri::command]
pub async fn bootstrap_state(
    window: tauri::WebviewWindow,
    app_handle: tauri::AppHandle,
) -> Result<BootstrapState, String> {
    require_main_window(&window)?;
    tokio::task::spawn_blocking(move || {
        let state = app_handle.state::<AppState>();
        let workspace_root = state.workspace.lock().unwrap().workspace.clone();
        let has_zblade_directory = workspace_root
            .as_ref()
            .map(|path| crate::project_settings::has_zblade_dir(path));

        let (project_state, auto_approve_run_commands) = match workspace_root.as_ref() {
            Some(path) => {
                let path_str = path.to_string_lossy();
                let loaded_state = crate::project_state::load_project_state(&path_str);
                if let Some(ref ps) = loaded_state {
                    state
                        .uncommitted_changes
                        .replace_all(ps.uncommitted_changes.clone());
                } else {
                    state.uncommitted_changes.clear();
                }
                let auto_approve = crate::project_settings::load_project_settings(path)
                    .map(|settings| settings.auto_approve_run_commands)
                    .unwrap_or(false);
                (loaded_state, auto_approve)
            }
            None => (None, false),
        };

        let core_state = build_core_state_snapshot(&state);
        let feature_flags = state.feature_flags.snapshot();
        let remote_settings = state.config.lock().unwrap().remote_config();
        let user_id = state.user_id.lock().unwrap().clone();
        let runtime_debug_flags = crate::commands::misc::collect_runtime_debug_flags();

        BootstrapState {
            core_state,
            feature_flags,
            remote_settings,
            user_id,
            has_zblade_directory,
            runtime_debug_flags,
            project_state,
            auto_approve_run_commands,
        }
    })
    .await
    .map_err(|e| format!("bootstrap state task failed: {}", e))
}

/// Returns the current feature flags configuration.
#[tauri::command]
pub fn get_feature_flags(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<FeatureFlagsSnapshot, String> {
    require_main_window(&window)?;
    Ok(state.feature_flags.snapshot())
}
