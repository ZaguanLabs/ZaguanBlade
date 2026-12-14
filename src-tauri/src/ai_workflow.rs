mod change_parser;
mod tool_defs;

use change_parser::parse_change_args;

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

// use eframe::egui; // Removed for Tauri migration

use crate::protocol::ToolCall;
use crate::tool_execution::ToolExecutionContext;
use crate::tools;
use tauri::Emitter;

pub use tool_defs::{get_tool_definitions, get_tool_definitions_for_model};

fn is_parallel_read_only_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "get_editor_state"
            | "symbol_search"
            | "symbol_resolve"
            | "symbol_related"
            | "symbol_outline"
            | "read_file"
            | "read_file_range"
            | "read_many_files"
            | "grep_search"
            | "rg"
            | "codebase_search"
            | "list_dir"
            | "list_directory"
            | "get_workspace_structure"
            | "find_files"
            | "find_files_glob"
            | "glob"
            | "get_file_info"
            | "get_project_index_overview"
            | "get_project_index_chunk"
            | "codebase_investigator"
    )
}

#[derive(Clone, Debug)]
pub struct CommandSpec {
    pub command_line: Option<String>,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub shell: bool,
}

impl CommandSpec {
    fn display_command(&self) -> String {
        if let Some(command_line) = &self.command_line {
            return command_line.clone();
        }

        if let Some(program) = &self.program {
            if self.args.is_empty() {
                return program.clone();
            }
            return format!("{} {}", program, self.args.join(" "));
        }

        String::new()
    }
}

#[derive(Clone)]
pub struct PendingCommand {
    pub call: ToolCall,
    pub command: String,
    pub command_spec: CommandSpec,
    pub cwd: Option<String>,
    pub blocking: bool,
    pub wait_ms_before_async: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::{
        parse_run_command_args, resolve_authorized_command_directory,
        run_command_spec_in_workspace, CommandSpec,
    };
    use crate::protocol::{ToolCall, ToolFunction};
    use crate::tool_execution::ToolExecutionContext;
    use tempfile::tempdir;

    fn tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            typ: "function".to_string(),
            function: ToolFunction {
                name: name.to_string(),
                arguments: arguments.to_string(),
            },
            status: None,
            result: None,
        }
    }

    #[test]
    fn parse_run_command_defaults_to_blocking() {
        let parsed = parse_run_command_args(r#"{"command":"echo test","cwd":"/tmp"}"#)
            .expect("should parse run_command args");

        assert_eq!(parsed.command, "echo test");
        assert_eq!(parsed.spec.command_line.as_deref(), Some("echo test"));
        assert!(parsed.spec.shell);
        assert_eq!(parsed.cwd.as_deref(), Some("/tmp"));
        assert!(parsed.blocking);
        assert!(parsed.wait_ms_before_async.is_none());
    }

    #[test]
    fn parse_run_command_respects_explicit_non_blocking() {
        let parsed = parse_run_command_args(
            r#"{"command":"bun run dev","cwd":"/repo","Blocking":false,"WaitMsBeforeAsync":2500}"#,
        )
        .expect("should parse run_command args");

        assert!(!parsed.blocking);
        assert_eq!(parsed.wait_ms_before_async, Some(2500));
    }

    #[test]
    fn parse_run_command_program_args_defaults_non_shell() {
        let parsed =
            parse_run_command_args(r#"{"program":"echo","args":["hello","world"],"cwd":"/tmp"}"#)
                .expect("should parse program/args command");

        assert_eq!(parsed.command, "echo hello world");
        assert_eq!(parsed.spec.program.as_deref(), Some("echo"));
        assert_eq!(
            parsed.spec.args,
            vec!["hello".to_string(), "world".to_string()]
        );
        assert!(!parsed.spec.shell);
    }

    #[test]
    fn run_command_preserves_large_output() {
        let workspace = tempdir().expect("tempdir");
        let command_spec = CommandSpec {
            command_line: None,
            program: Some("python3".to_string()),
            args: vec![
                "-c".to_string(),
                "print('a' * 60000 + 'TAIL_MARKER')".to_string(),
            ],
            shell: false,
        };

        let result = run_command_spec_in_workspace(workspace.path(), &command_spec, None);

        assert!(result.success, "large output command should succeed");
        assert!(result.content.contains("TAIL_MARKER"));
        assert!(!result.content.contains("...truncated..."));
        assert!(result.content.len() > 60_000);
    }

    #[test]
    fn command_cwd_rejects_unrelated_external_directory() {
        let workspace = tempdir().unwrap();
        let external = tempdir().unwrap();

        assert!(
            resolve_authorized_command_directory(
                workspace.path(),
                external.path().to_str(),
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn command_cwd_rejects_external_workspace_symlink_skill_and_accepts_local_skill() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let external = tempdir().unwrap();
        let external_skill_dir = external.path().join("sample");
        fs::create_dir_all(external_skill_dir.join("scripts")).unwrap();
        fs::write(
            external_skill_dir.join("SKILL.md"),
            "---\nname: sample\ndescription: External linked skill\n---\nUse it.",
        )
        .unwrap();
        let skills_root = workspace.path().join(".agents/skills");
        fs::create_dir_all(&skills_root).unwrap();
        symlink(&external_skill_dir, skills_root.join("sample")).unwrap();

        // T5-01 security contract: a repository-controlled symlink in
        // `.agents/skills/` must NOT authorize command cwd outside the workspace.
        assert!(
            resolve_authorized_command_directory(
                workspace.path(),
                external_skill_dir.join("scripts").to_str(),
            )
            .is_err()
        );

        // An in-workspace skill directory remains authorized normally.
        let local_skill_scripts = skills_root.join("local-skill/scripts");
        fs::create_dir_all(&local_skill_scripts).unwrap();
        fs::write(
            skills_root.join("local-skill/SKILL.md"),
            "---\nname: local-skill\ndescription: Local workspace skill\n---\nUse it.",
        )
        .unwrap();
        let (_, resolved) = resolve_authorized_command_directory(
            workspace.path(),
            local_skill_scripts.to_str(),
        )
        .unwrap();
        assert_eq!(resolved, fs::canonicalize(&local_skill_scripts).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn skill_script_command_remains_pending_for_normal_approval() {
        use std::fs;

        let workspace = tempdir().unwrap();
        let skill_dir = workspace.path().join(".agents/skills/sample");
        let scripts_dir = skill_dir.join("scripts");
        fs::create_dir_all(&scripts_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: sample\ndescription: Test workflow\n---\nRun scripts/check.sh.",
        )
        .unwrap();
        fs::write(scripts_dir.join("check.sh"), "#!/bin/sh\nexit 0\n").unwrap();

        let context = ToolExecutionContext::<tauri::Wry>::new(
            Some(workspace.path().to_string_lossy().to_string()),
            None,
            Vec::new(),
            0,
            None,
            None,
            None,
            None,
            None,
        );
        let mut workflow = crate::ai_workflow::AiWorkflow::new();
        let arguments = serde_json::json!({
            "command": "./scripts/check.sh",
            "cwd": skill_dir,
        })
        .to_string();

        let batch = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call("skill-script", "run_command", &arguments)],
                None,
                &context,
            )
            .expect("command should await approval");

        assert_eq!(batch.commands.len(), 1);
        assert!(batch.file_results.is_empty());
    }

    #[test]
    fn apply_patch_invalidates_cached_read_file_results() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        std::fs::write(&file_path, "before\n").expect("seed file");

        let context = ToolExecutionContext::<tauri::Wry>::new(
            Some(workspace.path().to_string_lossy().to_string()),
            None,
            Vec::new(),
            0,
            None,
            None,
            None,
            None,
            None,
        );

        let mut workflow = crate::ai_workflow::AiWorkflow::new();

        let read_before = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call(
                    "read-1",
                    "read_file",
                    r#"{"path":"example.txt"}"#,
                )],
                Some("initial read".to_string()),
                &context,
            )
            .expect("batch for initial read");
        assert_eq!(read_before.file_results.len(), 1);
        assert!(read_before.file_results[0].1.content.contains("before"));

        let apply_batch = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call(
                    "patch-1",
                    "apply_patch",
                    r#"{"path":"example.txt","old_text":"before","new_text":"after"}"#,
                )],
                Some("apply patch".to_string()),
                &context,
            )
            .expect("batch for patch");
        assert_eq!(apply_batch.file_results.len(), 1);
        assert!(apply_batch.file_results[0].1.success);

        let read_after = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call(
                    "read-2",
                    "read_file",
                    r#"{"path":"example.txt"}"#,
                )],
                Some("read after patch".to_string()),
                &context,
            )
            .expect("batch for second read");
        assert_eq!(read_after.file_results.len(), 1);
        assert!(read_after.file_results[0].1.content.contains("after"));
        assert!(!read_after.file_results[0].1.content.contains("before\n"));
    }

    #[test]
    fn mixed_read_then_edit_and_delete_preserve_tool_order() {
        let workspace = tempdir().expect("tempdir");
        let file_a = workspace.path().join("a.rs");
        let file_b = workspace.path().join("b.rs");
        std::fs::write(&file_a, "const BEFORE: i32 = 1;\n").expect("seed a.rs");
        std::fs::write(&file_b, "const DELETE_ME: i32 = 2;\n").expect("seed b.rs");

        let context = ToolExecutionContext::<tauri::Wry>::new(
            Some(workspace.path().to_string_lossy().to_string()),
            None,
            Vec::new(),
            0,
            None,
            None,
            None,
            None,
            None,
        );

        let mut workflow = crate::ai_workflow::AiWorkflow::new();
        let batch = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![
                    tool_call("read-a", "read_file", r#"{"path":"a.rs"}"#),
                    tool_call(
                        "edit-a",
                        "edit_file",
                        r#"{"path":"a.rs","old_text":"BEFORE","new_text":"AFTER"}"#,
                    ),
                    tool_call("read-b", "read_file", r#"{"path":"b.rs"}"#),
                    tool_call("delete-b", "delete_file", r#"{"path":"b.rs"}"#),
                ],
                Some("read then mutate".to_string()),
                &context,
            )
            .expect("batch");

        let read_a = batch
            .file_results
            .iter()
            .find(|(c, _)| c.id == "read-a")
            .expect("read-a result");
        assert!(read_a.1.success);
        assert!(
            read_a.1.content.contains("BEFORE") && !read_a.1.content.contains("AFTER"),
            "read-a must observe pre-edit content, got: {}",
            read_a.1.content
        );

        let edit_a = batch
            .file_results
            .iter()
            .find(|(c, _)| c.id == "edit-a")
            .expect("edit-a result");
        assert!(edit_a.1.success);
        assert_eq!(
            std::fs::read_to_string(&file_a).expect("read a.rs"),
            "const AFTER: i32 = 1;\n"
        );

        let read_b = batch
            .file_results
            .iter()
            .find(|(c, _)| c.id == "read-b")
            .expect("read-b result");
        assert!(
            read_b.1.success && read_b.1.content.contains("DELETE_ME"),
            "read-b must observe pre-delete content, got: {:?} {:?}",
            read_b.1.content,
            read_b.1.error
        );
        assert!(!file_b.exists(), "b.rs must be deleted after read-b");
    }

    #[test]
    fn delete_file_honors_recursive_flag_for_directories() {
        let workspace = tempdir().expect("tempdir");
        let dir_path = workspace.path().join("nested_dir");
        std::fs::create_dir_all(&dir_path).expect("create dir");
        std::fs::write(dir_path.join("child.txt"), "hi").expect("seed child");

        let context = ToolExecutionContext::<tauri::Wry>::new(
            Some(workspace.path().to_string_lossy().to_string()),
            None,
            Vec::new(),
            0,
            None,
            None,
            None,
            None,
            None,
        );

        let mut workflow = crate::ai_workflow::AiWorkflow::new();
        let non_recursive = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call("del-1", "delete_file", r#"{"path":"nested_dir"}"#)],
                None,
                &context,
            )
            .expect("batch");
        assert!(!non_recursive.file_results[0].1.success);
        assert!(dir_path.exists());

        let recursive = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call(
                    "del-2",
                    "delete_file",
                    r#"{"path":"nested_dir","recursive":true}"#,
                )],
                None,
                &context,
            )
            .expect("batch");
        assert!(recursive.file_results[0].1.success);
        assert!(!dir_path.exists());
    }

    #[test]
    fn apply_patch_routes_semantic_patch_payload_instead_of_missing_path_error() {
        let workspace = tempdir().expect("tempdir");
        let context = ToolExecutionContext::<tauri::Wry>::new(
            Some(workspace.path().to_string_lossy().to_string()),
            None,
            Vec::new(),
            0,
            None,
            None,
            None,
            None,
            None,
        );
        let mut workflow = crate::ai_workflow::AiWorkflow::new();
        let batch = workflow
            .handle_tool_calls(
                workspace.path(),
                vec![tool_call(
                    "sem-1",
                    "apply_patch",
                    r#"{"semantic_patch":{"id":"p1","description":"d","file_path":"a.ts","operation":"replace","target":{"type":"file"},"content":"x","confidence":1.0}}"#,
                )],
                None,
                &context,
            )
            .expect("batch");
        let err = batch.file_results[0]
            .1
            .error
            .as_deref()
            .unwrap_or_default();
        assert!(
            !err.contains("missing required arg: path"),
            "semantic_patch must be routed to apply_edit_tool, got error: {err}"
        );
    }
}

#[derive(Clone, Debug)]
struct ParsedRunCommandArgs {
    command: String,
    spec: CommandSpec,
    cwd: Option<String>,
    blocking: bool,
    wait_ms_before_async: Option<u64>,
}

fn normalize_json_string(input: &str) -> String {
    // Parse JSON and produce a stable canonical string for loop detection/cache keys
    serde_json::from_str::<Value>(input)
        .unwrap_or(Value::Null)
        .to_string()
}

/// A single patch hunk within a multi-patch operation
#[derive(Clone, Debug, serde::Serialize)]
pub struct PatchHunk {
    pub old_text: String,
    pub new_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
}

#[derive(Clone, serde::Serialize)]
pub enum ChangeType {
    Patch {
        old_content: String,
        new_content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        start_line: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        end_line: Option<usize>,
    },
    /// Multi-hunk atomic patch (multiple changes applied together)
    MultiPatch {
        patches: Vec<PatchHunk>,
    },
    NewFile {
        content: String,
    },
    DeleteFile {
        old_content: Option<String>,
        recursive: bool,
    },
}

#[derive(Clone, serde::Serialize)]
pub struct PendingChange {
    pub call: ToolCall,
    pub path: String,
    #[serde(skip)]
    pub resolved_path: PathBuf,
    pub change_type: ChangeType,
    pub applied: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct PendingConfirm {
    pub call: ToolCall,
    pub tool_name: String,
    pub description: String,
}

#[derive(Default, Clone)]
pub struct PendingToolBatch {
    pub calls: Vec<ToolCall>,
    pub file_results: Vec<(ToolCall, tools::ToolResult)>,
    pub commands: Vec<PendingCommand>,
    pub changes: Vec<PendingChange>,
    pub confirms: Vec<PendingConfirm>,
    pub loop_detected: bool,
}

struct PendingParallelTool<R: tauri::Runtime> {
    call: ToolCall,
    context: crate::tool_execution::ToolExecutionContext<R>,
}

fn has_semantic_patch_payload(raw_args: &str) -> bool {
    let sanitized = if raw_args.starts_with("{}") && raw_args.len() > 2 {
        &raw_args[2..]
    } else {
        raw_args
    };
    serde_json::from_str::<Value>(sanitized)
        .ok()
        .and_then(|v| {
            v.as_object()
                .and_then(|obj| obj.get("semantic_patch"))
                .map(|val| !val.is_null())
        })
        .unwrap_or(false)
}

#[derive(Default)]
pub struct AiWorkflow {
    pending: Option<PendingToolBatch>,
    pub recent_history: VecDeque<(String, String)>, // (name, args)
    recent_file_tool_cache: VecDeque<((String, String), tools::ToolResult)>,
    last_assistant_content_fingerprint: Option<String>,
    stagnant_tool_turns: usize,
}

impl AiWorkflow {
    pub fn new() -> Self {
        Self {
            pending: None,
            recent_history: VecDeque::new(),
            recent_file_tool_cache: VecDeque::new(),
            last_assistant_content_fingerprint: None,
            stagnant_tool_turns: 0,
        }
    }

    fn flush_pending_parallel_tasks<R: tauri::Runtime>(
        &mut self,
        pending_parallel_tasks: &mut Vec<PendingParallelTool<R>>,
        file_results: &mut Vec<(ToolCall, tools::ToolResult)>,
    ) {
        if pending_parallel_tasks.is_empty() {
            return;
        }
        let tasks = std::mem::take(pending_parallel_tasks);
        let mut handles = Vec::with_capacity(tasks.len());
        for task in tasks {
            handles.push(std::thread::spawn(move || {
                let started_at = Instant::now();
                let call = task.call;
                eprintln!(
                    "[AI TOOL LATENCY] start parallel tool={} call_id={}",
                    call.function.name, call.id
                );
                let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::tool_execution::execute_tool_with_default_timeout(
                        &task.context,
                        &call.function.name,
                        &call.function.arguments,
                    )
                })) {
                    Ok(res) => res,
                    Err(_) => tools::ToolResult::err(format!(
                        "tool '{}' execution panicked before returning a result",
                        call.function.name
                    )),
                };
                eprintln!(
                    "[AI TOOL LATENCY] finish parallel tool={} call_id={} duration_ms={} success={}",
                    call.function.name,
                    call.id,
                    started_at.elapsed().as_millis(),
                    res.success
                );
                (call, res)
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok((call, res)) => {
                    file_results.push((call.clone(), res.clone()));
                    if res.success
                        && matches!(call.function.name.as_str(), "read_file" | "read_file_range")
                    {
                        self.recent_file_tool_cache.push_back((
                            (
                                call.function.name.clone(),
                                normalize_json_string(&call.function.arguments),
                            ),
                            res,
                        ));
                        if self.recent_file_tool_cache.len() > 10 {
                            self.recent_file_tool_cache.pop_front();
                        }
                    }
                }
                Err(_) => {
                    // Thread panicked outside catch_unwind; keep going safely.
                }
            }
        }
    }

    pub fn has_pending_commands(&self) -> bool {
        self.pending
            .as_ref()
            .map(|b| !b.commands.is_empty())
            .unwrap_or(false)
    }

    pub fn has_pending_changes(&self) -> bool {
        self.pending
            .as_ref()
            .map(|b| !b.changes.is_empty())
            .unwrap_or(false)
    }

    pub fn has_pending_confirms(&self) -> bool {
        self.pending
            .as_ref()
            .map(|b| !b.confirms.is_empty())
            .unwrap_or(false)
    }

    pub fn handle_tool_calls<R: tauri::Runtime>(
        &mut self,
        workspace_root: &Path,
        calls: Vec<ToolCall>,
        content: Option<String>,
        context: &ToolExecutionContext<R>,
    ) -> Option<PendingToolBatch> {
        // Tool-spam / no-progress guardrail:
        // If the assistant message content doesn't materially change across tool turns,
        // the model can get stuck in tool-only loops (especially with Qwen).
        // We stop early and force a response instead of burning through AgenticLoop max_turns.
        if !calls.is_empty() {
            let fingerprint = content.as_ref().map(|s| {
                s.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim()
                    .to_string()
            });

            if let Some(fp) = fingerprint {
                // Treat empty / whitespace-only assistant content as "no content" to avoid false spam
                if fp.is_empty() {
                    self.last_assistant_content_fingerprint = None;
                    self.stagnant_tool_turns = 0;
                } else {
                    if self
                        .last_assistant_content_fingerprint
                        .as_ref()
                        .is_some_and(|prev| prev == &fp)
                    {
                        self.stagnant_tool_turns += 1;
                    } else {
                        self.last_assistant_content_fingerprint = Some(fp);
                        self.stagnant_tool_turns = 1;
                    }

                    const STAGNANT_TOOL_TURN_LIMIT: usize = 4;
                    if self.stagnant_tool_turns >= STAGNANT_TOOL_TURN_LIMIT {
                        // Check if any of the calls are run_command - these must go through approval
                        let has_run_command =
                            calls.iter().any(|c| c.function.name == "run_command");

                        if has_run_command {
                            // Don't block run_command - let it go through normal interception
                            // Reset spam counter since we're allowing this through
                            self.stagnant_tool_turns = 0;
                        } else {
                            // Block other tools with error
                            let mut file_results = Vec::new();
                            for call in calls.iter().cloned() {
                                file_results.push((
                                    call,
                                    tools::ToolResult {
                                        success: false,
                                        content: String::new(),
                                        error: Some(
                                            "SYSTEM WARNING: NO PROGRESS DETECTED - You have been calling tools for multiple turns without making progress. DO NOT call any more tools. Answer the user's question NOW using the information you have gathered."
                                                .to_string(),
                                        ),
                                        skipped: false,
                                    },
                                ));
                            }

                            return Some(PendingToolBatch {
                                calls,
                                file_results,
                                commands: Vec::new(),
                                changes: Vec::new(),
                                confirms: Vec::new(),
                                loop_detected: true,
                            });
                        }
                    }
                }
            } else {
                // No content snapshot provided; avoid false positives.
                self.last_assistant_content_fingerprint = None;
                self.stagnant_tool_turns = 0;
            }
        }

        let mut file_results: Vec<(ToolCall, tools::ToolResult)> = Vec::new();
        let mut commands: Vec<PendingCommand> = Vec::new();
        let changes: Vec<PendingChange> = Vec::new();
        let mut confirms: Vec<PendingConfirm> = Vec::new();
        let mut loop_detected = false;
        let mut seen_in_batch: HashMap<(String, String), usize> = HashMap::new();

        let mut pending_parallel_tasks: Vec<PendingParallelTool<R>> = Vec::new();

        for call in &calls {
            // Normalize arguments for comparison
            let normalized_args = normalize_json_string(&call.function.arguments);

            // Loop Detection
            let call_sig = (call.function.name.clone(), normalized_args.clone());

            // Caching for read_file
            if matches!(call.function.name.as_str(), "read_file" | "read_file_range") {
                if let Some((_, cached)) = self
                    .recent_file_tool_cache
                    .iter()
                    .rev()
                    .find(|(sig, res)| sig == &call_sig && res.success)
                {
                    file_results.push((call.clone(), cached.clone()));
                    self.recent_history.push_back(call_sig);
                    if self.recent_history.len() > 10 {
                        self.recent_history.pop_front();
                    }
                    continue;
                }
            }

            // Loop Detection Exemption
            let is_exempt = matches!(
                call.function.name.as_str(),
                "get_editor_state" | "get_workspace_structure"
            );
            if !is_exempt {
                let recent_count = self
                    .recent_history
                    .iter()
                    .filter(|h| *h == &call_sig)
                    .count();
                let batch_count = *seen_in_batch.get(&call_sig).unwrap_or(&0);
                let total_seen = recent_count + batch_count;

                let limit = if matches!(
                    call.function.name.as_str(),
                    "read_file" | "read_file_range" | "grep_search"
                ) {
                    3
                } else {
                    2
                };

                if total_seen >= limit {
                    loop_detected = true;
                    file_results.push((
                        call.clone(),
                        tools::ToolResult {
                            success: false,
                            content: String::new(),
                            error: Some("SYSTEM WARNING: LOOP DETECTED - You called this tool with identical arguments before. DO NOT call any more tools. Use the information from your previous tool calls to answer the user's question NOW.".to_string()),
                            skipped: false,
                        },
                    ));
                    continue;
                }
            }

            *seen_in_batch.entry(call_sig.clone()).or_insert(0) += 1;
            self.recent_history.push_back(call_sig.clone());
            if self.recent_history.len() > 10 {
                self.recent_history.pop_front();
            }

            // INTERCEPTION LOGIC
            if call.function.name == "run_command" {
                match parse_run_command_args(&call.function.arguments) {
                    Ok(parsed) => {
                        if let Some(err) = should_block_irrelevant_language_scan(
                            &parsed.command,
                            workspace_root,
                            parsed.cwd.as_deref(),
                        ) {
                            file_results.push((call.clone(), tools::ToolResult::err(err)));
                            continue;
                        }
                        if let Err(error) = resolve_authorized_command_directory(
                            workspace_root,
                            parsed.cwd.as_deref(),
                        )
                        {
                            file_results.push((call.clone(), tools::ToolResult::err(error)));
                            continue;
                        }
                        commands.push(PendingCommand {
                            call: call.clone(),
                            command: parsed.command,
                            command_spec: parsed.spec,
                            cwd: parsed.cwd,
                            blocking: parsed.blocking,
                            wait_ms_before_async: parsed.wait_ms_before_async,
                        })
                    }
                    Err(e) => file_results.push((call.clone(), tools::ToolResult::err(e))),
                }
            } else if matches!(
                call.function.name.as_str(),
                "edit_file"
                    | "apply_edit"
                    | "apply_patch"
                    | "apply_patch_validated"
                    | "replace_file_content"
                    | "multi_replace_file_content"
                    | "write_file_validated"
                    | "write_file"
                    | "create_file"
                    | "write_to_file"
            ) {
                // Flush queued read-only tasks BEFORE mutating disk so reads ordered
                // prior to edits observe pre-mutation file state.
                self.flush_pending_parallel_tasks(&mut pending_parallel_tasks, &mut file_results);

                if has_semantic_patch_payload(&call.function.arguments) {
                    let res = crate::tool_execution::execute_tool_with_default_timeout(
                        context,
                        "apply_edit",
                        &call.function.arguments,
                    );
                    if res.success {
                        self.clear_recent_file_tool_cache();
                    }
                    file_results.push((call.clone(), res));
                    continue;
                }

                match parse_change_args(
                    &call.function.arguments,
                    workspace_root,
                    &call.function.name,
                ) {
                    Ok(change) => {
                        let full_path = change.resolved_path.clone();

                        // Validate and compute target file content BEFORE creating any
                        // history snapshot so failing patches never pollute history.
                        let prepared = (|| -> Result<(String, String), String> {
                            match &change.change_type {
                                ChangeType::Patch {
                                    old_content,
                                    new_content,
                                    start_line,
                                    end_line,
                                } => {
                                    let current_content = fs::read_to_string(&full_path)
                                        .map_err(|e| format!("Failed to read file: {}", e))?;
                                    let new_file_content =
                                        tools::apply_patch_to_string_with_line_hint(
                                            &current_content,
                                            old_content,
                                            new_content,
                                            *start_line,
                                            *end_line,
                                        )?;
                                    Ok((current_content, new_file_content))
                                }
                                ChangeType::MultiPatch { patches } => {
                                    let original_content = fs::read_to_string(&full_path)
                                        .map_err(|e| format!("Failed to read file: {}", e))?;
                                    let mut content = original_content.clone();
                                    for (idx, patch) in patches.iter().enumerate() {
                                        content = tools::apply_patch_to_string_with_line_hint(
                                            &content,
                                            &patch.old_text,
                                            &patch.new_text,
                                            patch.start_line,
                                            patch.end_line,
                                        )
                                        .map_err(|e| {
                                            format!(
                                                "Patch {} failed (no changes made): {}",
                                                idx + 1,
                                                e
                                            )
                                        })?;
                                    }
                                    Ok((original_content, content))
                                }
                                ChangeType::NewFile { content } => {
                                    let original_content =
                                        fs::read_to_string(&full_path).unwrap_or_default();
                                    if let Some(parent) = full_path.parent() {
                                        fs::create_dir_all(parent).map_err(|e| {
                                            format!("Failed to create parent directory: {}", e)
                                        })?;
                                    }
                                    Ok((original_content, content.clone()))
                                }
                                ChangeType::DeleteFile { .. } => Err(
                                    "Unexpected DeleteFile change in write/edit handler"
                                        .to_string(),
                                ),
                            }
                        })();

                        let apply_result = prepared.and_then(|(original_content, new_content)| {
                            let tracking = tools::prepare_tool_write_tracking(
                                context.app_handle.as_ref(),
                                &call.id,
                                &full_path,
                                &original_content,
                            );
                            fs::write(&full_path, new_content)
                                .map_err(|e| format!("Failed to write file: {}", e))?;
                            Ok(tracking)
                        });

                        match apply_result {
                            Ok(tracking) => {
                                self.clear_recent_file_tool_cache();
                                tools::track_tool_write(
                                    context.app_handle.as_ref(),
                                    &full_path,
                                    tracking,
                                );
                                if let Some(app) = &context.app_handle {
                                    crate::file_state_sync::sync_from_disk_after_write(
                                        app, &full_path,
                                    );
                                    let abs_path_str = full_path.to_string_lossy().to_string();
                                    crate::blade_event_scheduler::queue_refresh_explorer(app);
                                    // Emit open-file to open the file in editor
                                    let _ = app.emit("open-file", &abs_path_str);
                                    let _ = app.emit(
                                        crate::events::event_names::CHANGE_APPLIED,
                                        crate::events::ChangeAppliedPayload {
                                            change_id: call.id.clone(),
                                            file_path: abs_path_str.clone(),
                                            file_paths: vec![abs_path_str.clone()],
                                        },
                                    );
                                }
                                file_results.push((
                                    call.clone(),
                                    tools::ToolResult::ok(format!(
                                        "Change applied to {}",
                                        change.path
                                    )),
                                ));
                            }
                            Err(e) => {
                                file_results.push((
                                    call.clone(),
                                    tools::ToolResult::err(format!(
                                        "Failed to apply change: {}",
                                        e
                                    )),
                                ));
                            }
                        }
                    }
                    Err(e) => file_results.push((call.clone(), tools::ToolResult::err(e))),
                }
            } else if call.function.name == "delete_file" {
                // Flush queued read-only tasks BEFORE deleting files/directories so
                // reads ordered prior to delete observe the original file.
                self.flush_pending_parallel_tasks(&mut pending_parallel_tasks, &mut file_results);

                match parse_change_args(
                    &call.function.arguments,
                    workspace_root,
                    &call.function.name,
                ) {
                    Ok(change) => {
                        let full_path = change.resolved_path.clone();
                        let recursive = match &change.change_type {
                            ChangeType::DeleteFile { recursive, .. } => *recursive,
                            _ => false,
                        };

                        let metadata = match fs::symlink_metadata(&full_path) {
                            Ok(meta) => meta,
                            Err(e) => {
                                file_results.push((
                                    call.clone(),
                                    tools::ToolResult::err(format!(
                                        "Failed to delete file: {}",
                                        e
                                    )),
                                ));
                                continue;
                            }
                        };

                        if metadata.file_type().is_dir() {
                            if !recursive {
                                file_results.push((
                                    call.clone(),
                                    tools::ToolResult::err(
                                        "recursive flag required to delete directories",
                                    ),
                                ));
                                continue;
                            }
                            match fs::remove_dir_all(&full_path) {
                                Ok(_) => {
                                    self.clear_recent_file_tool_cache();
                                    if let Some(app) = &context.app_handle {
                                        use tauri::Manager;
                                        let state = app.state::<crate::app_state::AppState>();
                                        if let Ok(language_service) = state.language_service() {
                                            let _ = language_service
                                                .remove_directory(&full_path.to_string_lossy());
                                        }
                                        crate::file_state_sync::sync_after_delete(app, &full_path);
                                        crate::blade_event_scheduler::queue_refresh_explorer(app);
                                        let abs_path_str = full_path.to_string_lossy().to_string();
                                        let _ = app.emit(
                                            crate::events::event_names::CHANGE_APPLIED,
                                            crate::events::ChangeAppliedPayload {
                                                change_id: call.id.clone(),
                                                file_path: abs_path_str.clone(),
                                                file_paths: vec![abs_path_str],
                                            },
                                        );
                                    }
                                    file_results.push((
                                        call.clone(),
                                        tools::ToolResult::ok(format!(
                                            "Directory deleted: {}",
                                            change.path
                                        )),
                                    ));
                                }
                                Err(e) => {
                                    file_results.push((
                                        call.clone(),
                                        tools::ToolResult::err(format!(
                                            "Failed to delete directory: {}",
                                            e
                                        )),
                                    ));
                                }
                            }
                            continue;
                        }

                        // Capture original content and create snapshot/tracking BEFORE removing
                        // so AI file deletions are tracked and revertible in Uncommitted Changes.
                        let original_content =
                            fs::read_to_string(&full_path).unwrap_or_default();
                        let tracking = tools::prepare_tool_write_tracking(
                            context.app_handle.as_ref(),
                            &call.id,
                            &full_path,
                            &original_content,
                        );

                        match fs::remove_file(&full_path) {
                            Ok(_) => {
                                self.clear_recent_file_tool_cache();
                                tools::track_tool_write(
                                    context.app_handle.as_ref(),
                                    &full_path,
                                    tracking,
                                );
                                if let Some(app) = &context.app_handle {
                                    crate::file_state_sync::sync_after_delete(app, &full_path);
                                    crate::blade_event_scheduler::queue_refresh_explorer(app);
                                    let abs_path_str = full_path.to_string_lossy().to_string();
                                    let _ = app.emit(
                                        crate::events::event_names::CHANGE_APPLIED,
                                        crate::events::ChangeAppliedPayload {
                                            change_id: call.id.clone(),
                                            file_path: abs_path_str.clone(),
                                            file_paths: vec![abs_path_str],
                                        },
                                    );
                                }
                                file_results.push((
                                    call.clone(),
                                    tools::ToolResult::ok(format!("File deleted: {}", change.path)),
                                ));
                            }
                            Err(e) => {
                                let err_msg = e.to_string();
                                file_results.push((
                                    call.clone(),
                                    tools::ToolResult::err(format!(
                                        "Failed to delete file: {}",
                                        err_msg
                                    )),
                                ));
                            }
                        }
                    }
                    Err(e) => file_results.push((call.clone(), tools::ToolResult::err(e))),
                }
            } else if matches!(
                call.function.name.as_str(),
                "create_directory" | "move_file" | "copy_file"
            ) {
                let description = match call.function.name.as_str() {
                    "create_directory" => {
                        let path =
                            serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                                .ok()
                                .and_then(|v| {
                                    v.get("path")
                                        .and_then(|p| p.as_str())
                                        .map(|s| s.to_string())
                                })
                                .unwrap_or_else(|| "unknown path".to_string());
                        format!("Create directory: {}", path)
                    }
                    "delete_file" => {
                        let path =
                            serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                                .ok()
                                .and_then(|v| {
                                    v.get("path")
                                        .and_then(|p| p.as_str())
                                        .map(|s| s.to_string())
                                })
                                .unwrap_or_else(|| "unknown path".to_string());
                        format!("Delete file: {}", path)
                    }
                    "move_file" => {
                        let args =
                            serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                                .ok();
                        let src = args
                            .as_ref()
                            .and_then(|v| {
                                v.get("source")
                                    .or_else(|| v.get("src_path"))
                                    .or_else(|| v.get("from"))
                                    .and_then(|p| p.as_str())
                            })
                            .unwrap_or("unknown");
                        let dst = args
                            .as_ref()
                            .and_then(|v| {
                                v.get("destination")
                                    .or_else(|| v.get("dest_path"))
                                    .or_else(|| v.get("to"))
                                    .and_then(|p| p.as_str())
                            })
                            .unwrap_or("unknown");
                        format!("Move {} to {}", src, dst)
                    }
                    "copy_file" => {
                        let args =
                            serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                                .ok();
                        let src = args
                            .as_ref()
                            .and_then(|v| {
                                v.get("source")
                                    .or_else(|| v.get("src_path"))
                                    .or_else(|| v.get("from"))
                                    .and_then(|p| p.as_str())
                            })
                            .unwrap_or("unknown");
                        let dst = args
                            .as_ref()
                            .and_then(|v| {
                                v.get("destination")
                                    .or_else(|| v.get("dest_path"))
                                    .or_else(|| v.get("to"))
                                    .and_then(|p| p.as_str())
                            })
                            .unwrap_or("unknown");
                        format!("Copy {} to {}", src, dst)
                    }
                    _ => format!("Execute tool: {}", call.function.name),
                };

                confirms.push(PendingConfirm {
                    call: call.clone(),
                    tool_name: call.function.name.clone(),
                    description,
                });
            } else if is_parallel_read_only_tool(&call.function.name) {
                // Defer read-only tools to run in parallel outside the main loop.
                // zcoderd waits for the full client-side tool batch before continuing,
                // so serializing these calls creates large dead gaps between model turns.
                let ctx = crate::tool_execution::ToolExecutionContext {
                    workspace_root: context.workspace_root.clone(),
                    active_file: context.active_file.clone(),
                    open_files: context.open_files.clone(),
                    active_tab_index: context.active_tab_index,
                    cursor_line: context.cursor_line,
                    cursor_column: context.cursor_column,
                    selection_start_line: context.selection_start_line,
                    selection_end_line: context.selection_end_line,
                    app_handle: context.app_handle.clone(),
                };
                pending_parallel_tasks.push(PendingParallelTool {
                    call: call.clone(),
                    context: ctx,
                });
            } else {
                // Preserve tool-call ordering before executing any non-parallel tool.
                self.flush_pending_parallel_tasks(&mut pending_parallel_tasks, &mut file_results);

                let started_at = Instant::now();
                eprintln!(
                    "[AI TOOL LATENCY] start serial tool={} call_id={}",
                    call.function.name, call.id
                );
                let res = crate::tool_execution::execute_tool_with_default_timeout(
                    context,
                    &call.function.name,
                    &call.function.arguments,
                );
                eprintln!(
                    "[AI TOOL LATENCY] finish serial tool={} call_id={} duration_ms={} success={}",
                    call.function.name,
                    call.id,
                    started_at.elapsed().as_millis(),
                    res.success
                );

                if res.success
                    && matches!(call.function.name.as_str(), "read_file" | "read_file_range")
                {
                    self.recent_file_tool_cache
                        .push_back((call_sig.clone(), res.clone()));
                    if self.recent_file_tool_cache.len() > 10 {
                        self.recent_file_tool_cache.pop_front();
                    }
                }
                file_results.push((call.clone(), res));
            }
        }

        // Execute any trailing read-only tasks in parallel threads.
        self.flush_pending_parallel_tasks(&mut pending_parallel_tasks, &mut file_results);

        if !file_results.is_empty()
            || !commands.is_empty()
            || !changes.is_empty()
            || !confirms.is_empty()
        {
            return Some(PendingToolBatch {
                calls,
                file_results,
                commands,
                changes,
                confirms,
                loop_detected,
            });
        }
        self.pending = Some(PendingToolBatch {
            calls,
            file_results,
            commands,
            changes,
            confirms,
            loop_detected,
        });
        None
    }

    pub fn take_pending(&mut self) -> Option<PendingToolBatch> {
        self.pending.take()
    }

    pub fn clear_history(&mut self) {
        self.recent_history.clear();
        self.recent_file_tool_cache.clear();
        self.last_assistant_content_fingerprint = None;
        self.stagnant_tool_turns = 0;
    }

    pub fn clear_recent_file_tool_cache(&mut self) {
        self.recent_file_tool_cache.clear();
    }
}

fn parse_run_command_args(raw_args: &str) -> Result<ParsedRunCommandArgs, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw_args).map_err(|e| format!("invalid tool args json: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| "invalid args: expected object".to_string())?;

    let command_line = obj
        .get("command")
        .or_else(|| obj.get("Command"))
        .or_else(|| obj.get("command_line"))
        .or_else(|| obj.get("CommandLine"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let program = obj
        .get("program")
        .or_else(|| obj.get("Program"))
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let args = obj
        .get("args")
        .or_else(|| obj.get("Args"))
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(ToString::to_string))
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();

    let explicit_shell = obj
        .get("shell")
        .or_else(|| obj.get("Shell"))
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::String(s) => s.parse::<bool>().ok(),
            _ => None,
        });

    let spec = if program.is_some() {
        CommandSpec {
            command_line: None,
            program,
            args,
            shell: explicit_shell.unwrap_or(false),
        }
    } else if let Some(command_line) = command_line {
        CommandSpec {
            command_line: Some(command_line),
            program: None,
            args: Vec::new(),
            shell: true,
        }
    } else {
        return Err("missing required arg: command/CommandLine or program".to_string());
    };

    let command = spec.display_command();
    if command.trim().is_empty() {
        return Err("run_command resolved to an empty command".to_string());
    }

    let cwd = obj
        .get("cwd")
        .or_else(|| obj.get("Cwd"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut blocking = obj
        .get("blocking")
        .or_else(|| obj.get("Blocking"))
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::String(s) => s.parse::<bool>().ok(),
            _ => None,
        })
        .unwrap_or(true);

    // `background` is the model-facing alias (it's in the tool schema); it means
    // "don't block" == `blocking:false`. An explicit `background:false` never
    // forces blocking on, so it composes with the legacy `blocking` flag.
    if obj
        .get("background")
        .or_else(|| obj.get("Background"))
        .and_then(|v| match v {
            Value::Bool(b) => Some(*b),
            Value::String(s) => s.parse::<bool>().ok(),
            _ => None,
        })
        .unwrap_or(false)
    {
        blocking = false;
    }

    let wait_ms_before_async = obj
        .get("wait_ms")
        .or_else(|| obj.get("wait_ms_before_async"))
        .or_else(|| obj.get("WaitMsBeforeAsync"))
        .and_then(|v| match v {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse::<u64>().ok(),
            _ => None,
        })
        .map(|ms| ms.clamp(250, 30_000))
        // Documented default when backgrounding without an explicit wait.
        .or(if blocking { None } else { Some(10_000) });

    Ok(ParsedRunCommandArgs {
        command,
        spec,
        cwd,
        blocking,
        wait_ms_before_async,
    })
}

fn should_block_irrelevant_language_scan(
    command: &str,
    workspace_root: &Path,
    cwd: Option<&str>,
) -> Option<String> {
    // Only gate obvious Python-file hunts in a Rust workspace (Cargo.toml present) when
    // there are no Python signals. This avoids irrelevant cross-language searches.
    let is_py_find = command.contains("find")
        && (command.contains("*.py") || command.contains(".py ") || command.contains(".py\""));
    if !is_py_find {
        return None;
    }

    let workspace = if let Some(cwd_str) = cwd {
        // If cwd is absolute, use it; otherwise resolve relative to workspace_root.
        let cwd_path = Path::new(cwd_str);
        if cwd_path.is_absolute() {
            cwd_path.to_path_buf()
        } else {
            workspace_root.join(cwd_path)
        }
    } else {
        workspace_root.to_path_buf()
    };

    let cargo_present = workspace.join("Cargo.toml").exists();
    let python_signals = [
        "pyproject.toml",
        "requirements.txt",
        "Pipfile",
        "setup.py",
        ".python-version",
    ]
    .iter()
    .any(|f| workspace.join(f).exists());

    if cargo_present && !python_signals {
        return Some(
            "Blocked irrelevant language scan: Rust workspace (Cargo.toml) with no Python signals. Do not search for Python files here."
                .to_string(),
        );
    }

    None
}

fn resolve_authorized_command_directory(
    workspace_root: &Path,
    cwd: Option<&str>,
) -> Result<(PathBuf, PathBuf), String> {
    let workspace = fs::canonicalize(workspace_root)
        .map_err(|error| format!("cannot canonicalize workspace: {error}"))?;
    let Some(cwd) = cwd else {
        return Ok((workspace.clone(), workspace));
    };

    let requested = Path::new(cwd);
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        workspace.join(requested)
    };
    let candidate = fs::canonicalize(&candidate).map_err(|error| {
        format!(
            "cwd does not exist or is inaccessible: {} ({error})",
            candidate.display()
        )
    })?;
    if candidate.starts_with(&workspace)
        || crate::agent_skills::is_path_in_authorized_skill_directory(workspace_root, &candidate)
    {
        return Ok((workspace, candidate));
    }

    Err(format!(
        "cwd is outside the workspace and discovered skill directories (workspace: {}, cwd: {})",
        workspace.display(),
        candidate.display()
    ))
}

#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub fn run_command_spec_in_workspace(
    workspace_root: &Path,
    command_spec: &CommandSpec,
    cwd: Option<&str>,
) -> tools::ToolResult {
    let (_, dir) = match resolve_authorized_command_directory(workspace_root, cwd) {
        Ok(paths) => paths,
        Err(error) => {
            return tools::ToolResult {
                success: false,
                content: String::new(),
                error: Some(error),
                skipped: false,
            };
        }
    };

    let output = if !command_spec.shell {
        if let Some(program) = &command_spec.program {
            let mut cmd = std::process::Command::new(program);
            cmd.args(&command_spec.args)
                .current_dir(&dir)
                .env_remove("ARGV0")
                .env_remove("APPIMAGE")
                .env_remove("APPDIR")
                .env_remove("OWD")
                .output()
        } else {
            return tools::ToolResult {
                success: false,
                content: String::new(),
                error: Some("non-shell command requires 'program'".to_string()),
                skipped: false,
            };
        }
    } else if let Some(command_line) = &command_spec.command_line {
        std::process::Command::new("sh")
            .arg("-lc")
            .arg(command_line)
            .current_dir(&dir)
            .env_remove("ARGV0")
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env_remove("OWD")
            .output()
    } else if let Some(program) = &command_spec.program {
        let mut cmd = std::process::Command::new(program);
        cmd.args(&command_spec.args)
            .current_dir(&dir)
            .env_remove("ARGV0")
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env_remove("OWD")
            .output()
    } else {
        return tools::ToolResult {
            success: false,
            content: String::new(),
            error: Some("missing command payload".to_string()),
            skipped: false,
        };
    };

    match output {
        Ok(out) => {
            let mut s = String::new();
            s.push_str(&format!("exit_code: {:?}\n", out.status.code()));
            if !out.stdout.is_empty() {
                s.push_str("stdout:\n");
                s.push_str(&String::from_utf8_lossy(&out.stdout));
                if !s.ends_with('\n') {
                    s.push('\n');
                }
            }
            if !out.stderr.is_empty() {
                s.push_str("stderr:\n");
                s.push_str(&String::from_utf8_lossy(&out.stderr));
                if !s.ends_with('\n') {
                    s.push('\n');
                }
            }
            tools::ToolResult {
                success: out.status.success(),
                content: s,
                error: None,
                skipped: false,
            }
        }
        Err(e) => tools::ToolResult {
            success: false,
            content: String::new(),
            error: Some(e.to_string()),
            skipped: false,
        },
    }
}
