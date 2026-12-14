//! Machine-local MCP artifacts; only UUID identifiers enter paths. Transcript
//! projections carry references, never binary payloads or repeated rich envelopes.
use super::{call_result::McpCallResult, RuntimeError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;
const MAX_ARTIFACT_BYTES: usize = 1024 * 1024 + 64 * 1024;
const MAX_TOTAL_ARTIFACTS_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ARTIFACT_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRef {
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub artifact_id: Uuid,
}
fn path(directory: &Path, workspace: &str, reference: &ArtifactRef) -> PathBuf {
    directory
        .join("mcp-results")
        .join(workspace)
        .join(reference.conversation_id.to_string())
        .join(reference.turn_id.to_string())
        .join(format!("{}.json", reference.artifact_id))
}
pub fn save(directory: &Path, result: &McpCallResult) -> Result<ArtifactRef, RuntimeError> {
    save_value(
        directory,
        &result.scope,
        &serde_json::to_value(result).map_err(|_| RuntimeError::OutputLimit)?,
    )
}
pub(super) fn save_value(
    directory: &Path,
    scope: &super::permissions::CallScope,
    value: &Value,
) -> Result<ArtifactRef, RuntimeError> {
    let reference = ArtifactRef {
        conversation_id: scope.conversation_id,
        turn_id: scope.turn_id,
        artifact_id: Uuid::new_v4(),
    };
    let path = path(directory, &scope.workspace.workspace_id, &reference);
    let bytes = serde_json::to_vec(value).map_err(|_| RuntimeError::OutputLimit)?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(RuntimeError::OutputLimit);
    }
    fs::create_dir_all(path.parent().ok_or(RuntimeError::ArtifactUnavailable)?)
        .map_err(|_| RuntimeError::ArtifactUnavailable)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|_| RuntimeError::ArtifactUnavailable)?;
    if file
        .write_all(&bytes)
        .and_then(|_| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(path);
        return Err(RuntimeError::ArtifactUnavailable);
    }
    prune(directory);
    Ok(reference)
}

/// Remove all MCP result artifacts belonging to a conversation.
/// If `workspace` is `None`, searches all workspace subdirectories under `mcp-results`.
pub fn delete_for_conversation(directory: &Path, workspace: Option<&str>, conversation_id: Uuid) {
    let root = directory.join("mcp-results");
    let conv_name = conversation_id.to_string();
    if let Some(ws) = workspace {
        let target = root.join(ws).join(&conv_name);
        if target.exists() {
            let _ = fs::remove_dir_all(&target);
        }
        return;
    }
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    for entry in entries.flatten() {
        let target = entry.path().join(&conv_name);
        if target.exists() {
            let _ = fs::remove_dir_all(&target);
        }
    }
}

/// Enforce disk size and age retention limits across `<directory>/mcp-results`.
pub fn prune(directory: &Path) {
    prune_with_limits(directory, MAX_TOTAL_ARTIFACTS_BYTES, MAX_ARTIFACT_AGE);
}

fn collect_artifacts(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            collect_artifacts(&path, out);
        } else if meta.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((path, meta.len(), modified));
        }
    }
}

fn remove_empty_ancestors(mut dir: Option<&Path>, stop_at: &Path) {
    while let Some(current) = dir {
        if current == stop_at || !current.starts_with(stop_at) {
            break;
        }
        if fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}

fn prune_with_limits(directory: &Path, max_total_bytes: u64, max_age: Duration) {
    let root = directory.join("mcp-results");
    if !root.is_dir() {
        return;
    }
    let mut files = Vec::new();
    collect_artifacts(&root, &mut files);
    if files.is_empty() {
        return;
    }
    let now = SystemTime::now();
    let mut kept = Vec::with_capacity(files.len());
    let mut total_bytes: u64 = 0;

    for (file_path, size, modified) in files {
        let expired = now
            .duration_since(modified)
            .is_ok_and(|age| age > max_age);
        if expired {
            if fs::remove_file(&file_path).is_ok() {
                remove_empty_ancestors(file_path.parent(), &root);
            }
        } else {
            total_bytes = total_bytes.saturating_add(size);
            kept.push((file_path, size, modified));
        }
    }

    if total_bytes > max_total_bytes {
        kept.sort_by_key(|(_, _, modified)| *modified);
        for (file_path, size, _) in kept {
            if total_bytes <= max_total_bytes {
                break;
            }
            if fs::remove_file(&file_path).is_ok() {
                total_bytes = total_bytes.saturating_sub(size);
                remove_empty_ancestors(file_path.parent(), &root);
            }
        }
    }
}

pub fn read(
    directory: &Path,
    workspace: &str,
    reference: &ArtifactRef,
) -> Result<Value, RuntimeError> {
    let file = fs::File::open(path(directory, workspace, reference))
        .map_err(|_| RuntimeError::ArtifactUnavailable)?;
    let mut bytes = Vec::new();
    file.take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| RuntimeError::ArtifactUnavailable)?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(RuntimeError::OutputLimit);
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| RuntimeError::ArtifactUnavailable)?;
    if value["schema_version"] != 1
        || value["scope"]["workspace"]["workspace_id"] != workspace
        || value["scope"]["conversation_id"] != reference.conversation_id.to_string()
        || value["scope"]["turn_id"] != reference.turn_id.to_string()
    {
        return Err(RuntimeError::ArtifactUnavailable);
    }
    Ok(value)
}

impl super::runtime::IntegrationRuntime {
    pub(crate) fn read_result_artifact(
        &self,
        workspace: &str,
        reference: &ArtifactRef,
    ) -> Result<Value, RuntimeError> {
        read(&self.directory, workspace, reference)
    }

    pub(crate) fn delete_conversation_artifacts(
        &self,
        workspace: Option<&str>,
        conversation_id: Uuid,
    ) {
        delete_for_conversation(&self.directory, workspace, conversation_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::{identity::WorkspaceIdentity, permissions::CallScope};

    fn scope(ws: &str, conv: Uuid) -> CallScope {
        CallScope {
            workspace: WorkspaceIdentity {
                workspace_id: ws.into(),
                generation: Uuid::new_v4(),
            },
            conversation_id: conv,
            turn_id: Uuid::new_v4(),
            call_id: "call-1".into(),
        }
    }

    #[test]
    fn delete_for_conversation_and_prune_enforce_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let conv_a = Uuid::new_v4();
        let conv_b = Uuid::new_v4();

        let payload = serde_json::json!({"schema_version": 1, "data": "x".repeat(500)});
        let ref_a = save_value(dir.path(), &scope("ws1", conv_a), &payload).unwrap();
        let ref_b1 = save_value(dir.path(), &scope("ws1", conv_b), &payload).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        let ref_b2 = save_value(dir.path(), &scope("ws1", conv_b), &payload).unwrap();

        assert!(path(dir.path(), "ws1", &ref_a).is_file());
        delete_for_conversation(dir.path(), None, conv_a);
        assert!(!path(dir.path(), "ws1", &ref_a).exists());
        assert!(path(dir.path(), "ws1", &ref_b1).is_file());
        assert!(path(dir.path(), "ws1", &ref_b2).is_file());

        // Cap total size so only the newest artifact fits
        prune_with_limits(dir.path(), 700, MAX_ARTIFACT_AGE);
        assert!(!path(dir.path(), "ws1", &ref_b1).exists());
        assert!(path(dir.path(), "ws1", &ref_b2).is_file());
    }
}
