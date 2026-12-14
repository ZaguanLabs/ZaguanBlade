use crate::app_state::AppState;
use crate::commands::require_main_window;
use serde::Serialize;
use tauri::{Emitter, Manager};
use tokio::fs;

const MAX_BINARY_READ_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn resolve_path_under_workspace_root(
    workspace_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    crate::worktree::resolve_path_under_workspace_root(workspace_root, path)
}

fn workspace_root_path(state: &AppState) -> Result<std::path::PathBuf, String> {
    let ws = state.workspace.lock().unwrap();
    ws.workspace
        .clone()
        .ok_or_else(|| "No workspace open".to_string())
}

pub(crate) async fn resolve_path_under_workspace_async(
    state: &AppState,
    path: std::path::PathBuf,
) -> Result<std::path::PathBuf, String> {
    let workspace_root = workspace_root_path(state)?;

    tokio::task::spawn_blocking(move || resolve_path_under_workspace_root(&workspace_root, &path))
        .await
        .map_err(|e| format!("path resolution task failed: {}", e))?
}

pub(crate) async fn resolve_link_entry_under_workspace_async(
    state: &AppState,
    path: std::path::PathBuf,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let workspace_root = workspace_root_path(state)?;

    tokio::task::spawn_blocking(move || {
        let canonical_root = std::fs::canonicalize(&workspace_root)
            .map_err(|e| format!("cannot canonicalize workspace: {}", e))?;
        let resolved = crate::tools::resolve_link_entry_in_workspace(&workspace_root, &path)?;
        Ok((canonical_root, resolved))
    })
    .await
    .map_err(|e| format!("path resolution task failed: {}", e))?
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspacePathMatch {
    pub path: String,
    pub is_dir: bool,
}

pub fn search_workspace_paths_logic(
    query: String,
    limit: Option<usize>,
    state: &AppState,
) -> Result<Vec<WorkspacePathMatch>, String> {
    let store = state.worktree()?;
    Ok(store
        .search_paths(&query, limit)
        .into_iter()
        .map(|path_match| WorkspacePathMatch {
            path: path_match.path,
            is_dir: path_match.is_dir,
        })
        .collect())
}

pub async fn open_workspace_logic(
    path: String,
    state: &AppState,
    app_handle: &tauri::AppHandle,
) -> Result<(), String> {
    // End any active ACP session and flush its interrupted turn into the OLD
    // workspace store BEFORE switching workspace roots or resetting services.
    crate::commands::acp::end_agent_session_unless(app_handle, None).await;

    let blocking_app_handle = app_handle.clone();
    let blocking_path = path.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let state = blocking_app_handle.state::<AppState>();
        {
            let mut ws = state.workspace.lock().unwrap();
            ws.set_workspace(std::path::PathBuf::from(&blocking_path));
        }

        // Ensure project-local .zblade exists for workspace-scoped persistence
        let workspace_root = std::path::PathBuf::from(&blocking_path);
        crate::project_settings::init_zblade_dir(&workspace_root)?;
        state.reset_project_services()?;
        let _ = state.worktree()?;
        Ok(())
    })
    .await
    .map_err(|e| format!("failed to initialize workspace: {}", e))??;

    crate::fs_watcher::restart_fs_watcher(app_handle);
    crate::blade_event_scheduler::queue_refresh_explorer(app_handle);
    crate::startup::connect_remembered_integrations(app_handle);

    if state
        .startup_services_started
        .load(std::sync::atomic::Ordering::Acquire)
    {
        let blocking_app_handle = app_handle.clone();
        tokio::task::spawn_blocking(move || {
            let state = blocking_app_handle.state::<AppState>();
            if let Ok(language_service) = state.language_service() {
                let _ = language_service.index_directory(".");
            }
        });
    }

    Ok(())
}

#[tauri::command]
pub async fn open_workspace(
    path: String,
    state: tauri::State<'_, AppState>,
    window: tauri::Window,
) -> Result<(), String> {
    open_workspace_logic(path, &state, window.app_handle()).await
}

pub fn list_files_logic(
    path: Option<String>,
    state: &AppState,
) -> Result<Vec<crate::explorer::FileEntry>, String> {
    let workspace_root = workspace_root_path(state)?;
    let resolved_path = match path.as_ref() {
        Some(path) => {
            resolve_path_under_workspace_root(&workspace_root, std::path::Path::new(path))?
        }
        None => workspace_root,
    };

    Ok(crate::explorer::list_directory(&resolved_path))
}

#[tauri::command]
pub async fn list_files(
    path: Option<String>,
    _state: tauri::State<'_, AppState>,
    app_handle: tauri::AppHandle,
) -> Result<Vec<crate::explorer::FileEntry>, String> {
    tokio::task::spawn_blocking(move || {
        let state = app_handle.state::<AppState>();
        list_files_logic(path, &state)
    })
    .await
    .map_err(|e| format!("list files task failed: {}", e))?
}

#[tauri::command]
pub async fn search_workspace_paths(
    query: String,
    limit: Option<usize>,
    _state: tauri::State<'_, AppState>,
    app_handle: tauri::AppHandle,
) -> Result<Vec<WorkspacePathMatch>, String> {
    tokio::task::spawn_blocking(move || {
        let state = app_handle.state::<AppState>();
        search_workspace_paths_logic(query, limit, &state)
    })
    .await
    .map_err(|e| format!("search workspace paths task failed: {}", e))?
}

#[tauri::command]
pub async fn write_file_content(
    path: String,
    content: String,
    state: tauri::State<'_, AppState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let requested_path = std::path::PathBuf::from(&path);
    let resolved_path = resolve_path_under_workspace_async(&state, requested_path).await?;

    fs::write(&resolved_path, &content)
        .await
        .map_err(|e| e.to_string())?;
    let sync_app = app_handle.clone();
    let sync_path = resolved_path.clone();
    let _ = tokio::task::spawn_blocking(move || {
        crate::file_state_sync::sync_after_write(&sync_app, &sync_path, &content);
    })
    .await;
    crate::blade_event_scheduler::queue_refresh_explorer(&app_handle);
    Ok(())
}

#[tauri::command]
pub async fn open_file_in_editor(path: String, window: tauri::Window) -> Result<(), String> {
    // Emit the open-file event to trigger the frontend to open the file
    window.emit("open-file", &path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Workspace-contained binary file read (used by PdfViewer instead of broad `$HOME/**` plugin-fs scope).
#[tauri::command]
pub async fn read_workspace_binary_file(
    window: tauri::WebviewWindow,
    path: String,
    state: tauri::State<'_, AppState>,
) -> Result<tauri::ipc::Response, String> {
    require_main_window(&window)?;
    let resolved_path =
        resolve_path_under_workspace_async(&state, std::path::PathBuf::from(&path)).await?;
    let metadata = fs::metadata(&resolved_path)
        .await
        .map_err(|e| format!("Failed to read file metadata: {}", e))?;
    if !metadata.is_file() {
        return Err("Target path is not a regular file".to_string());
    }
    if metadata.len() > MAX_BINARY_READ_BYTES {
        return Err(format!(
            "File exceeds maximum readable size ({} bytes)",
            MAX_BINARY_READ_BYTES
        ));
    }
    let bytes = fs::read(&resolved_path)
        .await
        .map_err(|e| format!("Failed to read file: {}", e))?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Workspace-contained existence probe for open editor tabs (replaces `$HOME/**` plugin-fs `exists`).
#[tauri::command]
pub async fn workspace_paths_exist(
    window: tauri::WebviewWindow,
    paths: Vec<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<bool>, String> {
    require_main_window(&window)?;
    let workspace_root = workspace_root_path(&state)?;
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|raw| {
                resolve_path_under_workspace_root(&workspace_root, std::path::Path::new(&raw))
                    .map(|resolved| resolved.exists())
                    .unwrap_or(false)
            })
            .collect()
    })
    .await
    .map_err(|e| format!("workspace paths exist task failed: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_path_blocks_parent_traversal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let res =
            resolve_path_under_workspace_root(dir.path(), std::path::Path::new("../../etc/passwd"));
        assert!(res.is_err());
    }

    #[test]
    fn resolve_path_blocks_absolute_outside_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = std::env::temp_dir().join("outside-zblade-test.txt");
        let res = resolve_path_under_workspace_root(dir.path(), &outside);
        assert!(res.is_err());
    }

    #[test]
    fn resolve_path_allows_in_workspace_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let resolved =
            resolve_path_under_workspace_root(dir.path(), std::path::Path::new("src/main.rs"))
                .expect("path should resolve");
        assert!(resolved.starts_with(dir.path()));
        assert!(resolved.ends_with("src/main.rs"));
    }
}
