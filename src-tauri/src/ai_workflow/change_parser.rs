use serde_json::Value;
use std::fs;
use std::path::Path;

use super::{ChangeType, PatchHunk, PendingChange};

pub fn parse_change_args(
    raw_args: &str,
    workspace_root: &Path,
    tool_name: &str,
) -> Result<PendingChange, String> {
    let v: Value =
        serde_json::from_str(raw_args).map_err(|e| format!("invalid tool args json: {}", e))?;

    let obj = v
        .as_object()
        .ok_or_else(|| "invalid args: expected object".to_string())?;

    // Get path
    let path = obj
        .get("path")
        .or_else(|| obj.get("file_path"))
        .or_else(|| obj.get("filepath"))
        .or_else(|| obj.get("filename"))
        .or_else(|| obj.get("TargetFile"))
        .or_else(|| obj.get("target_file"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing required arg: path".to_string())?
        .to_string();

    if path.trim().is_empty() {
        return Err("path cannot be empty".to_string());
    }

    // Validate path is under workspace, resolving symlinks (including final-component
    // and dangling symlinks) and non-existent parent traversals.
    let ws = fs::canonicalize(workspace_root).map_err(|e| e.to_string())?;
    let resolved_path = if tool_name == "delete_file" {
        crate::tools::resolve_link_entry_in_workspace(workspace_root, Path::new(&path))?
    } else {
        crate::tools::resolve_path_in_workspace(workspace_root, Path::new(&path))?
    };
    if resolved_path == ws {
        return Err("path cannot be the workspace root".to_string());
    }

    // Determine change type based on tool name and file existence
    let change_type = match tool_name {
        "delete_file" => ChangeType::DeleteFile {
            old_content: None,
            recursive: obj
                .get("recursive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        "write_file" | "write_file_validated" | "create_file" | "write_to_file" => {
            // Always a new file for these tools
            let content = obj
                .get("content")
                .or_else(|| obj.get("contents"))
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("data"))
                .or_else(|| obj.get("CodeContent"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing required arg: content".to_string())?
                .to_string();
            ChangeType::NewFile { content }
        }
        "edit_file"
        | "apply_edit"
        | "apply_patch"
        | "apply_patch_validated"
        | "replace_file_content"
        | "multi_replace_file_content" => {
            // Check for new multi-patch format FIRST
            if let Some(patches_value) = obj.get("patches") {
                let patches_arr = patches_value
                    .as_array()
                    .ok_or_else(|| "patches must be an array".to_string())?;
                if patches_arr.is_empty() {
                    return Err("patches array is empty".to_string());
                }

                let mut patches: Vec<PatchHunk> = Vec::with_capacity(patches_arr.len());
                for (idx, patch_value) in patches_arr.iter().enumerate() {
                    let patch_obj = patch_value
                        .as_object()
                        .ok_or_else(|| format!("Patch {} is not an object", idx + 1))?;
                    let old_text = patch_obj
                        .get("old_text")
                        .or_else(|| patch_obj.get("old_content"))
                        .or_else(|| patch_obj.get("old"))
                        .or_else(|| patch_obj.get("from"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| format!("Patch {} missing old_text", idx + 1))?;
                    let new_text = patch_obj
                        .get("new_text")
                        .or_else(|| patch_obj.get("new_content"))
                        .or_else(|| patch_obj.get("new"))
                        .or_else(|| patch_obj.get("to"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| format!("Patch {} missing new_text", idx + 1))?;
                    patches.push(PatchHunk {
                        old_text: old_text.to_string(),
                        new_text: new_text.to_string(),
                        start_line: patch_obj
                            .get("start_line")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as usize),
                        end_line: patch_obj
                            .get("end_line")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as usize),
                    });
                }

                return Ok(PendingChange {
                    call: crate::protocol::ToolCall {
                        id: String::new(), // Will be filled by caller
                        typ: "function".to_string(),
                        function: crate::protocol::ToolFunction {
                            name: String::new(),
                            arguments: String::new(),
                        },
                        status: Some("executing".to_string()),
                        result: None,
                    },
                    path,
                    resolved_path,
                    change_type: ChangeType::MultiPatch { patches },
                    applied: false,
                    error: None,
                });
            }

            // Fall back to legacy single-patch format
            let old_content = obj
                .get("old_content")
                .or_else(|| obj.get("old"))
                .or_else(|| obj.get("from"))
                .or_else(|| obj.get("old_text"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    "missing required arg: old_text (or old_content/old/from) or patches array"
                        .to_string()
                })?
                .to_string();

            let new_content = obj
                .get("new_content")
                .or_else(|| obj.get("new"))
                .or_else(|| obj.get("to"))
                .or_else(|| obj.get("new_text"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| "missing required arg: new_content (or patches array)".to_string())?
                .to_string();
            let start_line = obj
                .get("start_line")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            let end_line = obj
                .get("end_line")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);

            ChangeType::Patch {
                old_content,
                new_content,
                start_line,
                end_line,
            }
        }
        _ => {
            return Err(format!(
                "unsupported tool for change parsing: {}",
                tool_name
            ))
        }
    };

    Ok(PendingChange {
        call: crate::protocol::ToolCall {
            id: String::new(), // Will be filled by caller
            typ: "function".to_string(),
            function: crate::protocol::ToolFunction {
                name: String::new(),
                arguments: String::new(),
            },
            status: Some("executing".to_string()),
            result: None,
        },
        path,
        resolved_path,
        change_type,
        applied: false,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::parse_change_args;
    use crate::ai_workflow::ChangeType;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn parse_change_args_supports_write_to_file_aliases() {
        let workspace = tempdir().expect("tempdir");
        let raw_args = json!({
            "TargetFile": "nested/example.txt",
            "CodeContent": "hello"
        })
        .to_string();

        let change = parse_change_args(&raw_args, workspace.path(), "write_to_file")
            .expect("write_to_file alias should parse");

        assert_eq!(change.path, "nested/example.txt");
        match change.change_type {
            ChangeType::NewFile { content } => assert_eq!(content, "hello"),
            _ => panic!("expected NewFile change type"),
        }
    }

    #[test]
    fn parse_change_args_supports_replace_file_content_aliases() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        std::fs::write(&file_path, "before").expect("seed file");

        let raw_args = json!({
            "path": "example.txt",
            "old_content": "before",
            "new_content": "after"
        })
        .to_string();

        let change = parse_change_args(&raw_args, workspace.path(), "replace_file_content")
            .expect("replace_file_content alias should parse");

        assert_eq!(change.path, "example.txt");
        match change.change_type {
            ChangeType::Patch {
                old_content,
                new_content,
                start_line,
                end_line,
            } => {
                assert_eq!(old_content, "before");
                assert_eq!(new_content, "after");
                assert_eq!(start_line, None);
                assert_eq!(end_line, None);
            }
            _ => panic!("expected Patch change type"),
        }
    }

    #[test]
    fn parse_change_args_supports_multi_replace_file_content_alias() {
        let workspace = tempdir().expect("tempdir");
        let raw_args = json!({
            "path": "example.txt",
            "patches": [
                {
                    "old_text": "alpha",
                    "new_text": "beta"
                }
            ]
        })
        .to_string();

        let change = parse_change_args(&raw_args, workspace.path(), "multi_replace_file_content")
            .expect("multi_replace_file_content alias should parse");

        match change.change_type {
            ChangeType::MultiPatch { patches } => {
                assert_eq!(patches.len(), 1);
                assert_eq!(patches[0].old_text, "alpha");
                assert_eq!(patches[0].new_text, "beta");
            }
            _ => panic!("expected MultiPatch change type"),
        }
    }

    #[test]
    fn parse_change_args_supports_apply_patch_validated_alias() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        std::fs::write(&file_path, "before").expect("seed file");

        let raw_args = json!({
            "path": "example.txt",
            "old_text": "before",
            "new_text": "after"
        })
        .to_string();

        let change = parse_change_args(&raw_args, workspace.path(), "apply_patch_validated")
            .expect("apply_patch_validated alias should parse");

        match change.change_type {
            ChangeType::Patch {
                old_content,
                new_content,
                start_line,
                end_line,
            } => {
                assert_eq!(old_content, "before");
                assert_eq!(new_content, "after");
                assert_eq!(start_line, None);
                assert_eq!(end_line, None);
            }
            _ => panic!("expected Patch change type"),
        }
    }

    #[test]
    fn parse_change_args_rejects_invalid_multi_patch_hunk() {
        let workspace = tempdir().expect("tempdir");
        let raw_args = json!({
            "path": "example.txt",
            "patches": [
                {
                    "old_text": "alpha",
                    "new_text": "beta"
                },
                {
                    "old_text": "gamma"
                }
            ]
        })
        .to_string();

        let err = match parse_change_args(&raw_args, workspace.path(), "apply_patch") {
            Ok(_) => panic!("invalid hunk should not be silently dropped"),
            Err(err) => err,
        };

        assert!(err.contains("Patch 2 missing new_text"));
    }

    #[test]
    fn parse_change_args_rejects_nonexistent_parent_traversal() {
        let root = tempfile::tempdir().expect("tempdir");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");

        let rel_traversal = json!({
            "path": "../new_outside_dir/evil.txt",
            "content": "pwned"
        })
        .to_string();
        assert!(
            parse_change_args(&rel_traversal, &workspace, "write_file").is_err(),
            "non-existent parent traversal must be rejected"
        );

        let abs_traversal = json!({
            "path": root.path().join("nonexistent_parent/evil.txt"),
            "content": "pwned"
        })
        .to_string();
        assert!(
            parse_change_args(&abs_traversal, &workspace, "write_file").is_err(),
            "absolute path under non-existent outside parent must be rejected"
        );

        let root_target = json!({
            "path": ".",
            "content": "pwned"
        })
        .to_string();
        assert!(
            parse_change_args(&root_target, &workspace, "write_file").is_err(),
            "workspace root itself must be rejected"
        );
    }

    #[cfg(unix)]
    #[test]
    fn parse_change_args_rejects_final_component_and_dangling_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("tempdir");
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");

        let outside_existing = root.path().join("bashrc");
        std::fs::write(&outside_existing, "safe").expect("seed outside file");
        symlink(&outside_existing, workspace.join("link_existing")).expect("symlink existing");

        let outside_missing = root.path().join("autostart/pwn.desktop");
        symlink(&outside_missing, workspace.join("link_dangling")).expect("symlink dangling");

        let inside_real = workspace.join("real.txt");
        std::fs::write(&inside_real, "before").expect("seed inside file");
        symlink(&inside_real, workspace.join("link_internal")).expect("symlink internal");

        let write_existing = json!({
            "path": "link_existing",
            "content": "pwned"
        })
        .to_string();
        assert!(parse_change_args(&write_existing, &workspace, "write_file").is_err());

        let edit_existing = json!({
            "path": "link_existing",
            "old_content": "safe",
            "new_content": "pwned"
        })
        .to_string();
        assert!(parse_change_args(&edit_existing, &workspace, "edit_file").is_err());
        assert!(parse_change_args(&edit_existing, &workspace, "apply_patch").is_err());

        let delete_existing = json!({
            "path": "link_existing"
        })
        .to_string();
        assert!(parse_change_args(&delete_existing, &workspace, "delete_file").is_err());

        let write_dangling = json!({
            "path": "link_dangling",
            "content": "pwned"
        })
        .to_string();
        assert!(parse_change_args(&write_dangling, &workspace, "write_file").is_err());

        // Internal symlinks inside the workspace resolve to their canonical target for writes,
        // and to the link entry itself for deletes.
        let edit_internal = json!({
            "path": "link_internal",
            "old_content": "before",
            "new_content": "after"
        })
        .to_string();
        let parsed_edit = parse_change_args(&edit_internal, &workspace, "edit_file")
            .expect("internal symlink edit should succeed");
        assert_eq!(
            parsed_edit.resolved_path,
            std::fs::canonicalize(&inside_real).expect("canonical real")
        );

        let delete_internal = json!({
            "path": "link_internal"
        })
        .to_string();
        let parsed_delete = parse_change_args(&delete_internal, &workspace, "delete_file")
            .expect("internal symlink delete should succeed");
        assert_eq!(
            parsed_delete.resolved_path,
            std::fs::canonicalize(&workspace)
                .expect("canonical ws")
                .join("link_internal")
        );
    }

    #[test]
    fn parse_change_args_rejects_missing_old_text_instead_of_wiping_file() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("main.rs");
        std::fs::write(&file_path, "fn important() { /* keep me */ }\n").expect("seed file");

        let raw_args = json!({
            "path": "main.rs",
            "new_text": "fn stub() {}"
        })
        .to_string();

        for tool in ["edit_file", "apply_patch", "apply_edit", "replace_file_content"] {
            let err = match parse_change_args(&raw_args, workspace.path(), tool) {
                Ok(_) => panic!("{tool} must reject missing old_text instead of replacing whole file"),
                Err(err) => err,
            };
            assert!(
                err.contains("old_text"),
                "expected missing old_text error for {tool}, got: {err}"
            );
        }
    }
}
