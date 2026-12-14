use crate::commands::require_main_window;
use crate::AppState;
use std::path::{Component, Path};
use tauri::State;
use tokio::fs;

fn validate_ephemeral_filename(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Filename cannot be empty".to_string());
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err("Filename must be a plain file name without path separators".to_string());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Invalid filename".to_string());
    }
    let mut components = Path::new(trimmed).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(trimmed.to_string()),
        _ => Err("Filename must be a single file name inside the workspace root".to_string()),
    }
}

#[tauri::command]
pub fn close_ephemeral_document(
    window: tauri::WebviewWindow,
    id: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_main_window(&window)?;
    if state.ephemeral_docs.remove(&id) {
        Ok(())
    } else {
        Err("Document not found".to_string())
    }
}

#[tauri::command]
pub async fn save_ephemeral_document_to_workspace(
    window: tauri::WebviewWindow,
    id: String,
    filename: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    require_main_window(&window)?;
    let safe_filename = validate_ephemeral_filename(&filename)?;

    let doc = state
        .ephemeral_docs
        .get(&id)
        .ok_or_else(|| "Document not found".to_string())?;

    // Get workspace root
    let workspace_root = {
        let workspace = state
            .workspace
            .lock()
            .map_err(|e| format!("Failed to lock workspace: {}", e))?;
        workspace
            .workspace
            .clone()
            .ok_or_else(|| "No workspace open".to_string())?
    };

    // Add timestamp to validated basename
    let timestamp = chrono::Local::now().format("%Y-%m-%d-%H.%M.%S");
    let timestamped_filename = if let Some(dot_pos) = safe_filename.rfind('.') {
        let (base, ext) = safe_filename.split_at(dot_pos);
        if base.is_empty() {
            format!("{}-{}", safe_filename, timestamp)
        } else {
            format!("{}-{}{}", base, timestamp, ext)
        }
    } else {
        format!("{}-{}", safe_filename, timestamp)
    };

    // Resolve and verify strict workspace containment (including symlink checks)
    let ws_for_resolve = workspace_root.clone();
    let rel_for_resolve = timestamped_filename.clone();
    let resolved_path = tokio::task::spawn_blocking(move || {
        crate::tools::resolve_path_in_workspace(&ws_for_resolve, Path::new(&rel_for_resolve))
    })
    .await
    .map_err(|e| format!("resolve ephemeral path task failed: {}", e))??;

    // Write file
    fs::write(&resolved_path, &doc.content)
        .await
        .map_err(|e| e.to_string())?;

    println!(
        "[EPHEMERAL] Saved document to workspace: {}",
        resolved_path.display()
    );

    // Remove from ephemeral storage after successful save
    state.ephemeral_docs.remove(&id);

    // Return the relative path (just the filename since it's in root)
    Ok(timestamped_filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_ephemeral_filename_rejects_traversal_and_paths() {
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../evil.txt",
            "../../etc/passwd",
            "/etc/passwd",
            "sub/notes.md",
            r"sub\notes.md",
            "notes\0.md",
            "bad\nname.md",
        ] {
            assert!(
                validate_ephemeral_filename(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert_eq!(
            validate_ephemeral_filename("notes.md").unwrap(),
            "notes.md"
        );
        assert_eq!(
            validate_ephemeral_filename("  plan-v2.txt  ").unwrap(),
            "plan-v2.txt"
        );
    }
}
