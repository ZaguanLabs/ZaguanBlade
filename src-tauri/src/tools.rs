use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use walkdir::WalkDir;

use crate::gitignore_filter::GitignoreFilter;
use crate::project_settings;

#[derive(Debug, Clone)]
pub struct ToolResult {
    pub success: bool,
    pub content: String,
    pub error: Option<String>,
    pub skipped: bool,
}

fn get_bool_arg(args: &HashMap<String, serde_json::Value>, keys: &[&str], default: bool) -> bool {
    for k in keys {
        if let Some(value) = args.get(*k) {
            if let Some(b) = value.as_bool() {
                return b;
            }
        }
    }
    default
}

fn get_bounded_usize_arg(
    args: &HashMap<String, serde_json::Value>,
    keys: &[&str],
    default: usize,
    cap: usize,
) -> usize {
    for k in keys {
        if let Some(value) = args.get(*k) {
            if let Some(n) = value.as_u64() {
                return (n as usize).min(cap);
            }
        }
    }
    default
}

fn get_bounded_f32_arg(
    args: &HashMap<String, serde_json::Value>,
    keys: &[&str],
    default: f32,
    min: f32,
    max: f32,
) -> f32 {
    for key in keys {
        if let Some(value) = args.get(*key).and_then(serde_json::Value::as_f64) {
            return (value as f32).clamp(min, max);
        }
    }
    default.clamp(min, max)
}

fn get_optional_bounded_usize_arg(
    args: &HashMap<String, serde_json::Value>,
    keys: &[&str],
    cap: usize,
) -> Option<usize> {
    for k in keys {
        if let Some(value) = args.get(*k) {
            if let Some(n) = value.as_u64() {
                return Some((n as usize).min(cap));
            }
        }
    }
    None
}

fn get_string_array_arg(
    args: &HashMap<String, serde_json::Value>,
    keys: &[&str],
) -> Option<Vec<String>> {
    for k in keys {
        if let Some(value) = args.get(*k) {
            if let Some(items) = value.as_array() {
                let strings = items
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect::<Vec<String>>();
                return Some(strings);
            }
        }
    }
    None
}

fn get_string_arg(args: &HashMap<String, serde_json::Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = args.get(*key).and_then(|value| value.as_str()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn normalize_rel_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn compile_glob_patterns(patterns: &[String]) -> Result<Vec<glob::Pattern>, String> {
    let mut compiled = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let p = glob::Pattern::new(pattern)
            .map_err(|e| format!("invalid glob pattern '{}': {}", pattern, e))?;
        compiled.push(p);
    }
    Ok(compiled)
}

fn collect_matching_files(
    workspace_root: &Path,
    include_globs: &[String],
    exclude_globs: &[String],
) -> Result<Vec<String>, String> {
    let ws = fs::canonicalize(workspace_root)
        .map_err(|e| format!("cannot canonicalize workspace: {}", e))?;
    let includes = compile_glob_patterns(include_globs)?;
    let excludes = compile_glob_patterns(exclude_globs)?;

    let gitignore_filter = create_gitignore_filter(&ws);
    let mut seen = HashSet::new();
    let mut out = Vec::new();

    for entry in WalkDir::new(&ws)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }

        let abs_path = entry.path();
        if let Some(ref filter) = gitignore_filter {
            if filter.should_ignore(abs_path) {
                continue;
            }
        }

        let Ok(rel_path) = abs_path.strip_prefix(&ws) else {
            continue;
        };
        let rel = normalize_rel_path(rel_path);

        if !includes.iter().any(|p| p.matches(&rel)) {
            continue;
        }
        if excludes.iter().any(|p| p.matches(&rel)) {
            continue;
        }

        if seen.insert(rel.clone()) {
            out.push(rel);
        }
    }

    out.sort();
    Ok(out)
}

fn render_with_line_numbers(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    content
        .lines()
        .enumerate()
        .map(|(idx, line)| format!("{}: {}", idx + 1, line))
        .collect::<Vec<String>>()
        .join("\n")
}

fn is_batch_read_only_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "get_editor_state"
            | "fast_context"
            | "symbol_search"
            | "semantic_anchor_search"
            | "symbol_resolve"
            | "symbol_related"
            | "symbol_references"
            | "edit_impact"
            | "symbol_graph"
            | "symbol_trace"
            | "symbol_path"
            | "symbol_query"
            | "symbol_architecture"
            | "symbol_schema"
            | "symbol_outline"
            | "read_file"
            | "read_file_range"
            | "list_skills"
            | "load_skill"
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

/// RFC: Large Tool Result Handling - Size limits
/// Hard gate: no tool result exceeds 48 KiB (plus the truncation banner).
const MAX_TOOL_RESULT_BYTES: usize = 48 * 1024; // 48 KiB
/// Discovery tools (symbol_search, symbol_outline, semantic_anchor_search)
/// get a tighter 24 KiB budget: their results are shortlists meant to be
/// followed up with targeted reads, never bulk payloads.
const MAX_DISCOVERY_RESULT_BYTES: usize = 24 * 1024; // 24 KiB
const MAX_TOOL_RESULT_LINES: usize = 2000;
const HEAD_LINES: usize = 100;
const TAIL_LINES: usize = 50;
const PROJECT_INDEX_OVERVIEW_DEFAULT_MAX_CHARS: usize = 6000;
const PROJECT_INDEX_OVERVIEW_MAX_CHARS: usize = 12000;
const PROJECT_INDEX_CHUNK_DEFAULT_MAX_CHARS: usize = 4000;
const PROJECT_INDEX_CHUNK_MAX_CHARS: usize = 8000;
const READ_MANY_FILES_DEFAULT_MAX_FILES: usize = 100;
const READ_MANY_FILES_MAX_FILES_CAP: usize = 500;
const READ_MANY_FILES_MAX_BYTES_PER_FILE_CAP: usize = 512 * 1024;
const MAX_TOOL_READ_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SEARCH_FILE_BYTES: u64 = 4 * 1024 * 1024;

const GREP_TIMEOUT_DEFAULT_MS: u64 = 8_000;
const GREP_TIMEOUT_MIN_MS: u64 = 500;
const GREP_TIMEOUT_MAX_MS: u64 = 30_000;
const GREP_SEARCH_DEFAULT_MAX_RESULTS: usize = 20;
const GREP_SEARCH_MAX_RESULTS_CAP: usize = 20;
const DEPENDENCY_DIRS: &[&str] = &["node_modules", "vendor"];

const TOOL_METRICS_SAMPLE_CAP: usize = 512;
const SYMBOL_OUTLINE_DEFAULT_MAX_SYMBOLS: usize = 20;
const SYMBOL_OUTLINE_MAX_SYMBOLS_CAP: usize = 300;
const SYMBOL_OUTLINE_DEFAULT_MAX_NODES: usize = 20;
const SYMBOL_OUTLINE_MAX_NODES_CAP: usize = 500;
const SYMBOL_OUTLINE_DEFAULT_MAX_DEPTH: usize = 4;
const SYMBOL_OUTLINE_MAX_DEPTH_CAP: usize = 12;
const SYMBOL_SEARCH_MAX_OFFSET: usize = 1000;
const SYMBOL_TEXT_PREVIEW_CHARS: usize = 240;

#[derive(Default, Clone)]
struct ToolMetricState {
    latencies_ms: Vec<u64>,
    calls: u64,
    failures: u64,
}

#[derive(Default, Clone)]
struct GrepSearchMetricState {
    total_calls: u64,
    timeout_count: u64,
    total_duration_ms: u64,
    total_results_returned: u64,
    durations_ms: Vec<u64>,
}

static TOOL_METRICS: LazyLock<Mutex<HashMap<String, ToolMetricState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static GREP_SEARCH_METRICS: LazyLock<Mutex<GrepSearchMetricState>> =
    LazyLock::new(|| Mutex::new(GrepSearchMetricState::default()));

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn record_tool_metric(tool_name: &str, elapsed_ms: u64, success: bool) {
    if let Ok(mut metrics) = TOOL_METRICS.lock() {
        let entry = metrics.entry(tool_name.to_string()).or_default();
        entry.calls += 1;
        if !success {
            entry.failures += 1;
        }
        entry.latencies_ms.push(elapsed_ms);
        if entry.latencies_ms.len() > TOOL_METRICS_SAMPLE_CAP {
            let drop_count = entry.latencies_ms.len() - TOOL_METRICS_SAMPLE_CAP;
            entry.latencies_ms.drain(0..drop_count);
        }
    }
}

fn metric_snapshot(tool_name: &str) -> serde_json::Value {
    let Ok(metrics) = TOOL_METRICS.lock() else {
        return serde_json::json!({
            "tool": tool_name,
            "available": false,
        });
    };
    let Some(state) = metrics.get(tool_name) else {
        return serde_json::json!({
            "tool": tool_name,
            "available": false,
        });
    };

    let mut lats = state.latencies_ms.clone();
    lats.sort_unstable();
    let calls = state.calls.max(1);
    let failure_rate = state.failures as f64 / calls as f64;

    serde_json::json!({
        "tool": tool_name,
        "available": true,
        "calls": state.calls,
        "failures": state.failures,
        "failure_rate": failure_rate,
        "latency_ms": {
            "p50": percentile(&lats, 0.50),
            "p95": percentile(&lats, 0.95)
        }
    })
}

fn record_grep_search_metric(elapsed_ms: u64, timed_out: bool, result_count: usize) {
    if let Ok(mut metrics) = GREP_SEARCH_METRICS.lock() {
        metrics.total_calls += 1;
        if timed_out {
            metrics.timeout_count += 1;
        }
        metrics.total_duration_ms += elapsed_ms;
        metrics.total_results_returned += result_count as u64;
        metrics.durations_ms.push(elapsed_ms);
        if metrics.durations_ms.len() > TOOL_METRICS_SAMPLE_CAP {
            let drop_count = metrics.durations_ms.len() - TOOL_METRICS_SAMPLE_CAP;
            metrics.durations_ms.drain(0..drop_count);
        }
    }
}

fn grep_search_metric_snapshot() -> serde_json::Value {
    let Ok(metrics) = GREP_SEARCH_METRICS.lock() else {
        return serde_json::json!({
            "available": false
        });
    };

    if metrics.total_calls == 0 {
        return serde_json::json!({
            "grep_search.total": 0,
            "grep_search.timeout_count": 0,
            "grep_search.timeout_rate": 0.0,
            "grep_search.avg_duration_ms": 0.0,
            "grep_search.p95_duration_ms": 0,
            "grep_search.avg_results_returned": 0.0
        });
    }

    let mut lats = metrics.durations_ms.clone();
    lats.sort_unstable();

    let total = metrics.total_calls;
    let timeout_rate = metrics.timeout_count as f64 / total as f64;
    let avg_duration_ms = metrics.total_duration_ms as f64 / total as f64;
    let avg_results_returned = metrics.total_results_returned as f64 / total as f64;

    serde_json::json!({
        "grep_search.total": total,
        "grep_search.timeout_count": metrics.timeout_count,
        "grep_search.timeout_rate": timeout_rate,
        "grep_search.avg_duration_ms": avg_duration_ms,
        "grep_search.p95_duration_ms": percentile(&lats, 0.95),
        "grep_search.avg_results_returned": avg_results_returned
    })
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            success: true,
            content: content.into(),
            error: None,
            skipped: false,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            success: false,
            content: String::new(),
            error: Some(error.into()),
            skipped: false,
        }
    }

    pub fn skipped(message: impl Into<String>) -> Self {
        Self {
            success: false,
            content: String::new(),
            error: Some(message.into()),
            skipped: true,
        }
    }

    pub fn to_tool_content(&self) -> String {
        if self.success {
            self.content.clone()
        } else {
            format!(
                "tool_error: {}",
                self.error
                    .clone()
                    .unwrap_or_else(|| "unknown error".to_string())
            )
        }
    }

    pub fn to_tool_content_for_tool(&self, tool_name: &str) -> String {
        if self.success {
            return self.content.clone();
        }
        if self.skipped {
            return self.to_tool_content();
        }

        let raw = self.to_tool_content();
        let Some(error) = self.error.as_deref() else {
            return raw;
        };
        let feedback = build_tool_failure_feedback(tool_name, error);
        if feedback.is_empty() {
            raw
        } else {
            format!("{raw}\n\n{feedback}")
        }
    }

    pub fn to_tool_content_truncated(&self) -> String {
        let content = self.to_tool_content();
        truncate_large_content(&content)
    }

    pub fn to_tool_content_truncated_for_tool(&self, tool_name: &str) -> String {
        let content = self.to_tool_content_for_tool(tool_name);
        truncate_large_content_to(&content, tool_result_byte_budget(tool_name))
    }
}

/// Per-tool byte budget for model-visible tool results. Discovery tools
/// (shortlist producers whose output is meant to be followed up with targeted
/// reads) get the tighter 24 KiB budget; everything else gets the 48 KiB hard
/// gate.
fn tool_result_byte_budget(tool_name: &str) -> usize {
    match tool_name {
        "symbol_search" | "symbol_outline" | "semantic_anchor_search" => {
            MAX_DISCOVERY_RESULT_BYTES
        }
        _ => MAX_TOOL_RESULT_BYTES,
    }
}

fn build_tool_failure_feedback(tool_name: &str, error: &str) -> String {
    let lower = error.to_lowercase();
    let mut lines = vec!["ZaguanBlade feedback:".to_string()];

    match tool_name {
        "run_command" => {
            if lower.contains("exit code") {
                lines.push(
                    "- What happened: the command executed, but the process returned a non-zero exit code.".to_string(),
                );
                lines.push(
                    "- Suggested next step: read stdout/stderr above as the authoritative diagnostic, fix the underlying issue, and avoid retrying the exact same command unless something changed.".to_string(),
                );
            } else if lower.contains("cwd") || lower.contains("directory") {
                lines.push(
                    "- What happened: the command could not be started in the requested working directory.".to_string(),
                );
                lines.push(
                    "- Suggested next step: verify the workspace-relative cwd and use an existing directory inside the workspace.".to_string(),
                );
            } else {
                lines.push(
                    "- What happened: the command failed before or during execution.".to_string(),
                );
                lines.push(
                    "- Suggested next step: inspect the error above, check the command/cwd/environment, and explain the likely cause before choosing a safer next action.".to_string(),
                );
            }
        }
        "apply_patch"
        | "apply_patch_validated"
        | "apply_edit"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "edit_file" => {
            if lower.contains("old_text not found") {
                lines.push(
                    "- What happened: the requested old_text did not exactly match the current file contents.".to_string(),
                );
                lines.push(
                    "- Suggested next step: read the current file or relevant line range again, then retry with an exact snippet including whitespace and surrounding context.".to_string(),
                );
            } else if lower.contains("ambiguous match") {
                lines.push(
                    "- What happened: the patch matched more than one location, so applying it would be unsafe.".to_string(),
                );
                lines.push(
                    "- Suggested next step: retry with a more unique old_text block or include accurate start_line/end_line hints.".to_string(),
                );
            } else if lower.contains("missing required arg") || lower.contains("must be") {
                lines.push(
                    "- What happened: the edit request did not match the expected tool schema."
                        .to_string(),
                );
                lines.push(
                    "- Suggested next step: correct the tool arguments before retrying; do not change strategy until the payload shape is valid.".to_string(),
                );
            } else {
                lines.push(
                    "- What happened: the edit tool could not safely apply the requested file change.".to_string(),
                );
                lines.push(
                    "- Suggested next step: use the raw error above as the source of truth, re-read the target content if needed, and retry with a smaller, more precise change.".to_string(),
                );
            }
        }
        "read_file" | "read_file_range" | "read_many_files" => {
            lines.push(
                "- What happened: the file-read request could not return the requested content."
                    .to_string(),
            );
            lines.push(
                "- Suggested next step: verify the path, line range, and workspace scope before relying on assumptions about the file.".to_string(),
            );
        }
        "grep_search" | "codebase_search" | "symbol_search" | "codebase_investigator" => {
            lines.push(
                "- What happened: the search/investigation tool did not complete successfully."
                    .to_string(),
            );
            lines.push(
                "- Suggested next step: narrow the query, reduce scope, or switch to a more targeted file/path search.".to_string(),
            );
        }
        _ => {
            lines.push("- What happened: the tool reported a failure.".to_string());
            lines.push(
                "- Suggested next step: treat the raw error above as authoritative, explain it briefly to the user, and choose the smallest safe corrective action.".to_string(),
            );
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::normalize_session_input;
    use super::{
        apply_multi_patch_to_string, apply_patch_to_string, apply_patch_to_string_with_line_hint,
        apply_semantic_patch_with_service, apply_semantic_patch_writes_with_service,
        build_incoming_impact_path, build_symbol_query_context, classify_reference_signal,
        collect_semantic_patch_writes, compact_outline_nodes_for_parent, copy_file,
        empty_result_trust_from_parts, execute_tool, execute_tool_with_editor, fast_context_tool,
        find_files_glob, format_investigation_markdown, get_workspace_structure, grep_search,
        impact_confidence, impact_risk_level, investigation_confidence, is_batch_read_only_tool,
        language_support_for_path_json, language_support_meta_json,
        language_support_schema_meta_json, merge_language_diagnostics,
        paginate_tool_results, parse_anchor_query_mode_arg, parse_grep_timeout_ms,
        parse_relationship_types_arg, partition_low_signal_references, related_symbol_to_json,
        relationship_observation_json,
        related_test_files_for_paths, require_symbol_by_id, resolve_symbol_from_graph_args,
        resolve_symbol_path_endpoint, serialize_reference_groups, stage_semantic_patch_writes,
        select_outline_symbols,
        symbol_inventory_entries, symbol_inventory_summary, symbol_language_diagnostics,
        symbol_outline_diagnostics, symbol_reference_resolution_json, symbol_reference_to_json,
        symbol_search_connection_json, symbol_to_json, symbol_to_json_full,
        tool_result_byte_budget, transitive_impact_score, truncate_large_content,
        truncate_large_content_to, validate_path_under_skill_directories, EditorState, PatchHunk,
        SemanticPatchWrite, ToolResult, GREP_TIMEOUT_DEFAULT_MS, GREP_TIMEOUT_MAX_MS,
        GREP_TIMEOUT_MIN_MS, MAX_DISCOVERY_RESULT_BYTES, MAX_TOOL_RESULT_BYTES,
    };
    use crate::semantic_patch::{InsertPosition, PatchOperation, PatchTarget, SemanticPatch};
    use crate::symbol_index::SymbolStore;
    use crate::tree_sitter::{Position, Range, Symbol, SymbolType};
    use std::collections::{BTreeMap, HashMap};
    use std::fs;
    use std::sync::Arc;
    use tempfile::tempdir;

    #[test]
    fn session_input_normalizes_ctrl_c_spellings() {
        // Literal-text spellings become the real ETX byte (observed: deepseek
        // sent backslash-x-0-3 as 4 chars, and the PTY got no interrupt).
        assert_eq!(normalize_session_input("\\x03"), "\u{0003}");
        assert_eq!(normalize_session_input("\\u0003"), "\u{0003}");
        assert_eq!(normalize_session_input("^C"), "\u{0003}");
        // The real byte passes through untouched.
        assert_eq!(normalize_session_input("\u{0003}"), "\u{0003}");
        // Ordinary input is never rewritten, even when it CONTAINS a spelling.
        assert_eq!(normalize_session_input("echo ^Cfoo\n"), "echo ^Cfoo\n");
        assert_eq!(normalize_session_input("hello\n"), "hello\n");
        assert_eq!(normalize_session_input(""), "");
    }

    #[test]
    fn skill_resource_reads_are_bounded_to_discovered_directories() {
        let root = tempdir().unwrap();
        let skill_dir = root.path().join("skill");
        let sibling_dir = root.path().join("skill-other");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::create_dir_all(&sibling_dir).unwrap();
        let resource = skill_dir.join("reference.md");
        let sibling = sibling_dir.join("secret.md");
        fs::write(&resource, "allowed").unwrap();
        fs::write(&sibling, "denied").unwrap();

        let authorized = vec![fs::canonicalize(&skill_dir).unwrap()];
        assert_eq!(
            validate_path_under_skill_directories(&resource, &authorized).unwrap(),
            fs::canonicalize(&resource).unwrap()
        );
        assert!(validate_path_under_skill_directories(&sibling, &authorized).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn skill_resource_reads_reject_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let root = tempdir().unwrap();
        let skill_dir = root.path().join("skill");
        fs::create_dir_all(&skill_dir).unwrap();
        let secret = root.path().join("secret.md");
        fs::write(&secret, "denied").unwrap();
        let link = skill_dir.join("reference.md");
        symlink(&secret, &link).unwrap();

        let authorized = vec![fs::canonicalize(&skill_dir).unwrap()];
        assert!(validate_path_under_skill_directories(&link, &authorized).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn workspace_reads_reject_symlink_escapes_and_allow_internal_symlinks() {
        use std::os::unix::fs::symlink;

        let root = tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let docs = workspace.join("docs");
        fs::create_dir_all(&docs).unwrap();

        let outside_secret = root.path().join("secret.txt");
        fs::write(&outside_secret, "TOP-SECRET-OUTSIDE-WORKSPACE").unwrap();
        symlink(&outside_secret, docs.join("notes.md")).unwrap();

        let inside_file = workspace.join("real.md");
        fs::write(&inside_file, "inside workspace").unwrap();
        symlink(&inside_file, docs.join("internal.md")).unwrap();

        let read_escape = execute_tool(&workspace, "read_file", r#"{"path":"docs/notes.md"}"#);
        assert!(
            !read_escape.success,
            "read_file must reject symlink escaping workspace"
        );
        assert!(!read_escape.content.contains("TOP-SECRET-OUTSIDE-WORKSPACE"));

        let range_escape = execute_tool(
            &workspace,
            "read_file_range",
            r#"{"path":"docs/notes.md","start_line":1,"end_line":10}"#,
        );
        assert!(
            !range_escape.success,
            "read_file_range must reject symlink escaping workspace"
        );

        let traversal = execute_tool(&workspace, "read_file", r#"{"path":"../secret.txt"}"#);
        assert!(!traversal.success, "plain traversal must remain rejected");

        let read_internal = execute_tool(&workspace, "read_file", r#"{"path":"docs/internal.md"}"#);
        assert!(
            read_internal.success,
            "internal symlink inside workspace should remain readable: {:?}",
            read_internal.error
        );
        assert!(read_internal.content.contains("inside workspace"));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_writes_and_edits_reject_symlink_dangling_and_loop_escapes() {
        use std::os::unix::fs::symlink;

        let root = tempdir().unwrap();
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&workspace).unwrap();

        let outside_existing = root.path().join("bashrc");
        fs::write(&outside_existing, "original").unwrap();
        symlink(&outside_existing, workspace.join("link_existing")).unwrap();

        let outside_missing = root.path().join("autostart/evil.desktop");
        symlink(&outside_missing, workspace.join("link_dangling")).unwrap();

        symlink(workspace.join("loop_b"), workspace.join("loop_a")).unwrap();
        symlink(workspace.join("loop_a"), workspace.join("loop_b")).unwrap();

        let write_existing = execute_tool(
            &workspace,
            "write_file",
            r#"{"path":"link_existing","content":"pwned"}"#,
        );
        assert!(!write_existing.success);
        assert_eq!(fs::read_to_string(&outside_existing).unwrap(), "original");

        let write_dangling = execute_tool(
            &workspace,
            "write_file",
            r#"{"path":"link_dangling","content":"pwned"}"#,
        );
        assert!(!write_dangling.success);
        assert!(!outside_missing.exists());

        let write_traversal = execute_tool(
            &workspace,
            "write_file",
            r#"{"path":"../new_outside/evil.txt","content":"pwned"}"#,
        );
        assert!(!write_traversal.success);
        assert!(!root.path().join("new_outside/evil.txt").exists());

        let edit_existing = execute_tool(
            &workspace,
            "edit_file",
            r#"{"path":"link_existing","old_content":"original","new_content":"pwned"}"#,
        );
        assert!(!edit_existing.success);
        assert_eq!(fs::read_to_string(&outside_existing).unwrap(), "original");

        let patch_existing = execute_tool(
            &workspace,
            "apply_patch",
            r#"{"path":"link_existing","old_content":"original","new_content":"pwned"}"#,
        );
        assert!(!patch_existing.success);
        assert_eq!(fs::read_to_string(&outside_existing).unwrap(), "original");

        let loop_res = super::resolve_path_in_workspace(&workspace, std::path::Path::new("loop_a"));
        assert!(loop_res.is_err(), "symlink loop must be rejected");
    }

    #[cfg(unix)]
    #[test]
    fn workspace_search_listing_and_fs_tools_enforce_containment() {
        use std::os::unix::fs::symlink;

        let root = tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let outside_dir = root.path().join("outside_dir");
        fs::create_dir_all(workspace.join("sub")).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let outside_file = outside_dir.join("secret.txt");
        fs::write(&outside_file, "needle-secret").unwrap();
        symlink(&outside_dir, workspace.join("dir_link")).unwrap();
        symlink(&outside_file, workspace.join("sub/file_link.txt")).unwrap();

        let inside_file = workspace.join("keep.txt");
        fs::write(&inside_file, "keep").unwrap();
        symlink(&inside_file, workspace.join("internal_link.txt")).unwrap();

        assert!(!execute_tool(&workspace, "list_directory", r#"{"path":"dir_link"}"#).success);
        assert!(
            !execute_tool(&workspace, "get_workspace_structure", r#"{"path":"dir_link"}"#).success
        );
        assert!(
            !execute_tool(
                &workspace,
                "grep_search",
                r#"{"pattern":"needle","path":"dir_link"}"#
            )
            .success
        );
        assert!(
            !execute_tool(
                &workspace,
                "find_files",
                r#"{"pattern":"secret","path":"dir_link"}"#
            )
            .success
        );
        assert!(
            !execute_tool(
                &workspace,
                "find_files",
                &serde_json::json!({"pattern": "secret", "path": outside_dir}).to_string()
            )
            .success
        );
        assert!(
            !execute_tool(
                &workspace,
                "find_files_glob",
                r#"{"pattern":"../outside_dir/*.txt"}"#
            )
            .success
        );
        let glob_res = execute_tool(&workspace, "find_files_glob", r#"{"pattern":"**/*.txt"}"#);
        assert!(glob_res.success);
        assert!(!glob_res.content.contains("secret.txt"));

        assert!(
            !execute_tool(&workspace, "create_directory", r#"{"path":"../escaped_dir"}"#).success
        );
        assert!(!root.path().join("escaped_dir").exists());

        assert!(!execute_tool(&workspace, "get_file_info", r#"{"path":"sub/file_link.txt"}"#).success);
        assert!(
            !execute_tool(
                &workspace,
                "get_file_info",
                &serde_json::json!({"path": outside_file}).to_string()
            )
            .success
        );

        assert!(
            !execute_tool(
                &workspace,
                "copy_file",
                r#"{"source":"sub/file_link.txt","destination":"stolen.txt"}"#
            )
            .success
        );
        assert!(
            !execute_tool(
                &workspace,
                "copy_file",
                r#"{"source":"sub","destination":"copied_sub"}"#
            )
            .success
        );
        assert!(
            !execute_tool(
                &workspace,
                "move_file",
                r#"{"source":"keep.txt","destination":"../moved_outside.txt"}"#
            )
            .success
        );
        assert!(!execute_tool(&workspace, "delete_file", r#"{"path":"sub/file_link.txt"}"#).success);

        // Deleting a valid internal symlink removes the link and preserves its target.
        let del_internal = execute_tool(&workspace, "delete_file", r#"{"path":"internal_link.txt"}"#);
        assert!(del_internal.success, "{:?}", del_internal.error);
        assert!(fs::symlink_metadata(workspace.join("internal_link.txt")).is_err());
        assert!(inside_file.exists());
    }

    fn test_symbol(
        id: &str,
        name: &str,
        symbol_type: SymbolType,
        start_line: u32,
        parent_id: Option<&str>,
    ) -> Symbol {
        let mut symbol = Symbol::new(
            name.to_string(),
            symbol_type,
            "src/example.ts".to_string(),
            Range::new(Position::new(start_line, 0), Position::new(start_line, 10)),
        );
        symbol.id = id.to_string();
        symbol.qualified_name = format!("src/example.ts::{}", name);
        symbol.parent_id = parent_id.map(str::to_string);
        symbol.signature = Some(format!("{}()", name));
        symbol
    }

    #[test]
    fn language_support_metadata_marks_known_language() {
        let metadata = language_support_for_path_json("src/main.ts");
        assert_eq!(metadata["supported"], true);
        assert_eq!(metadata["display_name"], "TypeScript");
        assert_eq!(metadata["support_level"], "full");
        assert_eq!(metadata["parser"], "tree_sitter");
        assert_eq!(metadata["extracts"]["definitions"], true);
    }

    #[test]
    fn merge_language_diagnostics_appends_to_healing_report_diagnostics() {
        // A serialized self-healing report carries its own process diagnostics;
        // symbol_search must surface the language-support hints alongside them,
        // not replace or drop either.
        let health = serde_json::json!({
            "enabled": true,
            "triggered": true,
            "diagnostics": ["Symbol index health is Stale: 2 stale, 0 missing, 0 orphaned"],
        });
        let merged = merge_language_diagnostics(
            health,
            &["foo.xyz is not supported by the Symbols Index. Use grep_search.".to_string()],
        );
        let diagnostics = merged["diagnostics"].as_array().expect("diagnostics array");
        assert_eq!(diagnostics.len(), 2);
        assert!(diagnostics[0].as_str().unwrap().contains("Stale"));
        assert!(diagnostics[1].as_str().unwrap().contains("not supported"));
        // The healing signal is preserved.
        assert_eq!(merged["triggered"], true);
    }

    #[test]
    fn merge_language_diagnostics_is_noop_without_hints() {
        let health = serde_json::json!({ "diagnostics": ["only healing note"] });
        let merged = merge_language_diagnostics(health, &[]);
        assert_eq!(merged["diagnostics"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn investigation_confidence_is_zero_without_hits() {
        assert_eq!(investigation_confidence(0.0, 0.0), 0.0);
        assert_eq!(investigation_confidence(0.0, 1.0), 0.0);
    }

    #[test]
    fn investigation_confidence_blends_score_and_coverage() {
        // Perfect top score + full coverage → 1.0; partial coverage lowers it.
        assert!((investigation_confidence(1.0, 1.0) - 1.0).abs() < 1e-9);
        let partial = investigation_confidence(1.0, 0.0);
        assert!((partial - 0.7).abs() < 1e-9, "got {partial}");
        assert!(investigation_confidence(0.8, 0.5) < investigation_confidence(0.8, 1.0));
    }

    #[test]
    fn investigation_markdown_lists_findings_with_locators() {
        let report = serde_json::json!({
            "objective": "where is auth handled",
            "confidence": 0.82,
            "findings": [
                { "finding_kind": "symbol", "name": "authenticate", "file_path": "src/auth.rs",
                  "range": { "start": { "line": 42 } }, "score": 0.9 },
                { "finding_kind": "semantic_anchor", "value": "/login", "file_path": "routes.ts",
                  "line": 7, "score": 0.6 },
            ]
        });
        let md = format_investigation_markdown(&report);
        assert!(md.contains("where is auth handled"));
        assert!(md.contains("`src/auth.rs:42`"));
        assert!(md.contains("authenticate"));
        assert!(md.contains("`routes.ts:7`"));
    }

    #[test]
    fn investigation_markdown_handles_empty_findings() {
        let report = serde_json::json!({
            "objective": "nothing", "confidence": 0.0, "findings": []
        });
        let md = format_investigation_markdown(&report);
        assert!(md.contains("No findings generated."));
    }

    #[test]
    fn get_editor_state_returns_all_open_files() {
        let editor_state = EditorState {
            active_file: Some("src/main.rs".to_string()),
            open_files: vec![
                "src/main.rs".to_string(),
                "src/lib.rs".to_string(),
                "src/app.rs".to_string(),
            ],
            active_tab_index: 0,
            cursor_line: Some(12),
            cursor_column: Some(4),
            selection_start_line: None,
            selection_end_line: None,
        };

        let result = execute_tool_with_editor::<tauri::Wry>(
            std::path::Path::new("."),
            "get_editor_state",
            "{}",
            Some(&editor_state),
            None,
        );
        assert!(result.success);

        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("valid editor state JSON");
        assert_eq!(payload["active_file"], "src/main.rs");
        assert_eq!(
            payload["open_files"],
            serde_json::json!(["src/main.rs", "src/lib.rs", "src/app.rs"])
        );
    }

    #[test]
    fn language_support_metadata_marks_css_partial_support() {
        let metadata = language_support_for_path_json("src/styles/app.css");
        assert_eq!(metadata["supported"], true);
        assert_eq!(metadata["display_name"], "CSS");
        assert_eq!(metadata["support_level"], "partial");
        assert_eq!(metadata["parser"], "scanner");

        let diagnostics = symbol_language_diagnostics(Some("src/styles/app.css"), 0);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("partial symbol support")),
            "expected partial-support diagnostic, got {diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("No indexed symbols matched")),
            "expected fallback guidance, got {diagnostics:?}"
        );
    }

    #[test]
    fn language_support_metadata_marks_stylesheet_variants_partial_support() {
        for (path, display_name) in [
            ("src/styles/app.scss", "SCSS"),
            ("src/styles/app.sass", "Sass"),
            ("src/styles/app.less", "Less"),
            ("src/styles/Button.module.scss", "SCSS"),
        ] {
            let metadata = language_support_for_path_json(path);
            assert_eq!(metadata["supported"], true, "{path}");
            assert_eq!(metadata["display_name"], display_name, "{path}");
            assert_eq!(metadata["support_level"], "partial", "{path}");
            assert_eq!(metadata["parser"], "scanner", "{path}");
        }
    }

    #[test]
    fn language_support_metadata_marks_markup_variants_partial_support() {
        for (path, display_name) in [
            ("public/index.html", "HTML"),
            ("public/index.htm", "HTML"),
            ("src/App.vue", "Vue"),
            ("src/App.svelte", "Svelte"),
        ] {
            let metadata = language_support_for_path_json(path);
            assert_eq!(metadata["supported"], true, "{path}");
            assert_eq!(metadata["display_name"], display_name, "{path}");
            assert_eq!(metadata["support_level"], "partial", "{path}");
            assert_eq!(metadata["parser"], "scanner", "{path}");
            assert_eq!(metadata["extracts"]["definitions"], true, "{path}");
            assert_eq!(metadata["extracts"]["relationships"], false, "{path}");
        }
    }

    #[test]
    fn language_support_metadata_marks_config_variants_partial_support() {
        for (path, display_name) in [
            ("package.json", "JSON"),
            ("config/app.yaml", "YAML"),
            ("config/app.yml", "YAML"),
            ("Cargo.toml", "TOML"),
            ("pyproject.toml", "TOML"),
        ] {
            let metadata = language_support_for_path_json(path);
            assert_eq!(metadata["supported"], true, "{path}");
            assert_eq!(metadata["display_name"], display_name, "{path}");
            assert_eq!(metadata["support_level"], "partial", "{path}");
            assert_eq!(metadata["parser"], "scanner", "{path}");
            assert_eq!(metadata["extracts"]["definitions"], true, "{path}");
            assert_eq!(metadata["extracts"]["imports"], false, "{path}");
        }
    }

    #[test]
    fn language_support_meta_is_scoped_and_schema_meta_lists_all_languages() {
        let metadata = language_support_meta_json(Some("src/styles/app.css"));
        assert_eq!(metadata["file"]["display_name"], "CSS");
        assert_eq!(metadata["file"]["support_level"], "partial");
        assert!(metadata.get("supported_languages").is_none());
        let metadata = language_support_schema_meta_json(Some("src/styles/app.css"));
        let supported_languages = metadata["supported_languages"]
            .as_array()
            .expect("expected supported language list");
        assert!(!supported_languages.is_empty());
        for display_name in ["CSS", "HTML", "Vue", "Svelte", "JSON", "YAML", "TOML"] {
            assert!(
                supported_languages
                    .iter()
                    .any(|language| language["display_name"] == display_name),
                "expected supported language list to include {display_name}"
            );
        }

        let metadata = language_support_schema_meta_json(None);
        assert!(metadata["file"].is_null());
        assert!(metadata["supported_languages"]
            .as_array()
            .is_some_and(|languages| !languages.is_empty()));
    }

    #[test]
    fn language_support_metadata_marks_unsupported_file_type() {
        let metadata = language_support_for_path_json("src/native/widget.swift");
        assert_eq!(metadata["supported"], false);
        assert_eq!(metadata["support_level"], "unsupported");
        assert_eq!(metadata["parser"], serde_json::Value::Null);
        assert_eq!(metadata["extracts"]["definitions"], false);

        let diagnostics = symbol_language_diagnostics(Some("src/native/widget.swift"), 0);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("not supported by the Symbols Index")),
            "expected unsupported diagnostic, got {diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("semantic_anchor_search")),
            "expected fallback tool guidance, got {diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("No indexed symbols matched")),
            "expected empty-result diagnostic, got {diagnostics:?}"
        );
    }

    #[test]
    fn language_support_diagnostics_do_not_emit_empty_warning_when_results_exist() {
        let diagnostics = symbol_language_diagnostics(Some("src/App.vue"), 3);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("partial symbol support")),
            "expected partial-support diagnostic, got {diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| !diagnostic.contains("No indexed symbols matched")),
            "did not expect empty-result diagnostic, got {diagnostics:?}"
        );
    }

    #[test]
    fn symbol_outline_diagnostics_report_partial_support() {
        let diagnostics = symbol_outline_diagnostics("README.md", 0);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("partial symbol support")),
            "expected partial-support diagnostic, got {diagnostics:?}"
        );
    }

    #[test]
    fn symbol_outline_diagnostics_report_unsupported_file_type() {
        let diagnostics = symbol_outline_diagnostics("src/native/widget.swift", 0);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("not supported by the Symbols Index")),
            "expected unsupported diagnostic, got {diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("grep_search or codebase_search")),
            "expected fallback search guidance, got {diagnostics:?}"
        );
    }

    #[test]
    fn paginate_tool_results_reports_has_more() {
        let (page, has_more, total_available) = paginate_tool_results(vec![1, 2, 3, 4], 1, 2);
        assert_eq!(page, vec![2, 3]);
        assert!(has_more);
        assert_eq!(total_available, 4);

        let (page, has_more, total_available) = paginate_tool_results(vec![1, 2, 3], 3, 2);
        assert!(page.is_empty());
        assert!(!has_more);
        assert_eq!(total_available, 3);
    }

    #[test]
    fn apply_patch_rejects_ambiguous_exact_matches() {
        let content = "A\nTARGET\nB\nTARGET\nC\n";
        let err = apply_patch_to_string(content, "TARGET", "REPLACED").unwrap_err();
        assert!(err.contains("Ambiguous match"), "unexpected error: {err}");
    }

    #[test]
    fn apply_patch_uses_line_hint_to_disambiguate_exact_matches() {
        let content = "A\nTARGET\nB\nTARGET\nC\n";
        let updated =
            apply_patch_to_string_with_line_hint(content, "TARGET", "REPLACED", Some(4), Some(4))
                .unwrap();
        assert_eq!(updated, "A\nTARGET\nB\nREPLACED\nC\n");
    }

    #[test]
    fn fast_context_is_batch_read_only() {
        assert!(is_batch_read_only_tool("fast_context"));
    }

    #[test]
    fn fast_context_tool_returns_context_pack_payload() {
        let temp_dir = tempdir().unwrap();
        fs::create_dir_all(temp_dir.path().join("src")).unwrap();
        fs::write(
            temp_dir.path().join("src/service.ts"),
            "export function buildContextPack() { return true; }",
        )
        .unwrap();
        fs::write(
            temp_dir.path().join("src/service.css"),
            ".contextCard { color: var(--accent); }",
        )
        .unwrap();
        let mut args = HashMap::new();
        args.insert("query".to_string(), serde_json::json!("build context pack"));
        args.insert(
            "active_file".to_string(),
            serde_json::json!("src/service.css"),
        );
        args.insert("include_memory".to_string(), serde_json::json!(false));
        args.insert(
            "include_project_index_min".to_string(),
            serde_json::json!(false),
        );

        let result = fast_context_tool(temp_dir.path(), &args, None, None);
        let payload: serde_json::Value = serde_json::from_str(&result.content).unwrap();

        assert!(result.success);
        assert_eq!(payload["queries_used"][0], "build context pack");
        assert!(payload.get("confidence").is_some());

        let language_support = &payload["_meta"]["language_support"];
        assert_eq!(language_support["file"]["display_name"], "CSS");
        assert_eq!(language_support["file"]["support_level"], "partial");
        assert!(language_support.get("supported_languages").is_none());
        assert_eq!(payload["_meta"]["detail"], "compact");
        let metadata_len = serde_json::to_string(language_support).unwrap().len();
        assert!(
            metadata_len < 8_000,
            "fast_context language-support metadata should stay compact, got {metadata_len} bytes"
        );

        let schema_summary = &payload["_meta"]["index_schema_summary"];
        assert!(schema_summary["totals"]["indexed_files"].is_number());
        let schema_summary_len = serde_json::to_string(schema_summary).unwrap().len();
        assert!(
            schema_summary_len < 4_000,
            "fast_context schema summary should stay compact, got {schema_summary_len} bytes"
        );
    }

    #[test]
    fn edit_impact_risk_and_confidence_are_bounded_and_explainable() {
        assert_eq!(impact_risk_level(9, 2, 1), "high");
        assert_eq!(impact_risk_level(2, 5, 1), "medium");
        assert_eq!(impact_risk_level(1, 1, 1), "low");
        assert_eq!(impact_risk_level(1, 1, 0), "medium");

        assert_eq!(impact_confidence(true, 1, 1), "high");
        assert_eq!(impact_confidence(false, 1, 1), "medium");
        assert_eq!(impact_confidence(true, 0, 0), "low");
    }

    #[test]
    fn edit_impact_discovers_likely_tests_by_impacted_stem() {
        let temp_dir = tempdir().unwrap();
        fs::create_dir_all(temp_dir.path().join("src")).unwrap();
        fs::create_dir_all(temp_dir.path().join("tests")).unwrap();
        fs::write(
            temp_dir.path().join("src/service.ts"),
            "export function service() {}",
        )
        .unwrap();
        fs::write(
            temp_dir.path().join("tests/service.test.ts"),
            "test('service', () => {})",
        )
        .unwrap();
        fs::write(
            temp_dir.path().join("tests/check-build.test.ts"),
            "test('generic build', () => {})",
        )
        .unwrap();
        fs::write(
            temp_dir.path().join("tests/calendar.test.ts"),
            "test('unrelated', () => {})",
        )
        .unwrap();

        let tests =
            related_test_files_for_paths(temp_dir.path(), &["src/service.ts".to_string()], 5);

        assert!(tests
            .iter()
            .any(|test| test["path"] == "tests/service.test.ts"));
        assert_eq!(tests.len(), 1, "unrelated test paths must stay out");
    }

    #[test]
    fn transitive_impact_scoring_penalizes_depth_and_resolution_uncertainty() {
        let source = test_symbol("caller", "caller", SymbolType::Function, 1, None);
        let target = test_symbol("target", "target", SymbolType::Function, 3, None);
        let direct = crate::language_service::SymbolTraceEdge {
            source_symbol: source,
            target_symbol: Some(target),
            target_name: "target".to_string(),
            relationship_type: crate::tree_sitter::SymbolRelationshipType::Call,
            direction: crate::language_service::SymbolTraceDirection::Incoming,
            depth: 1,
            line: 2,
            resolved: true,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: Some("same_file_unique".to_string()),
            resolution_confidence: Some(1.0),
            receiver_type: None,
            receiver_is_self: false,
            byte_offset: None,
            qualifier_segments: None,
            call_form: None,
            unresolved_reason: None,
        };
        let mut transitive = direct.clone();
        transitive.depth = 2;
        transitive.resolution_strategy = Some("global_unique".to_string());
        transitive.resolution_confidence = Some(0.5);

        assert!(transitive_impact_score(&direct) > transitive_impact_score(&transitive));
    }

    #[test]
    fn incoming_impact_path_reconstructs_each_hop_to_the_seed() {
        let caller = test_symbol("caller", "caller", SymbolType::Function, 1, None);
        let middle = test_symbol("middle", "middle", SymbolType::Function, 3, None);
        let seed = test_symbol("seed", "seed", SymbolType::Function, 5, None);
        let make_edge = |source: crate::tree_sitter::Symbol,
                         target: crate::tree_sitter::Symbol,
                         depth| crate::language_service::SymbolTraceEdge {
            target_name: target.name.clone(),
            source_symbol: source,
            target_symbol: Some(target),
            relationship_type: crate::tree_sitter::SymbolRelationshipType::Call,
            direction: crate::language_service::SymbolTraceDirection::Incoming,
            depth,
            line: depth as u32,
            resolved: true,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: Some("same_file_unique".to_string()),
            resolution_confidence: Some(1.0),
            receiver_type: None,
            receiver_is_self: false,
            byte_offset: None,
            qualifier_segments: None,
            call_form: None,
            unresolved_reason: None,
        };
        let caller_edge = make_edge(caller.clone(), middle.clone(), 2);
        let middle_edge = make_edge(middle.clone(), seed.clone(), 1);
        let edge_by_source = HashMap::from([
            (caller.id.clone(), caller_edge),
            (middle.id.clone(), middle_edge),
        ]);

        let path = build_incoming_impact_path(&caller.id, &seed.id, &edge_by_source, 2);

        assert_eq!(path.len(), 2);
        assert_eq!(path[0]["from"]["name"], "caller");
        assert_eq!(path[0]["to"]["name"], "middle");
        assert_eq!(path[1]["to"]["name"], "seed");
    }

    fn test_reference(
        target_name: &str,
        relationship_type: crate::tree_sitter::SymbolRelationshipType,
        target_symbol_id: Option<&str>,
        confidence: Option<f32>,
        line: u32,
    ) -> crate::symbol_index::SymbolReference {
        crate::symbol_index::SymbolReference {
            source_symbol: test_symbol("caller", "caller", SymbolType::Function, 1, None),
            relationship_type,
            target_name: target_name.to_string(),
            target_symbol_id: target_symbol_id.map(str::to_string),
            target_symbol: None,
            line,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: target_symbol_id.map(|_| "same_file_unique".to_string()),
            resolution_confidence: confidence,
            receiver_type: None,
            receiver_is_self: false,
            import_path: None,
            imported_name: None,
            byte_offset: None,
            qualifier_segments: None,
            call_form: None,
            unresolved_reason: None,
        }
    }

    /// Track E — an unknown ID is an actionable error naming the recovery
    /// tools, never a bare "symbol not found".
    #[test]
    fn require_symbol_by_id_rejects_unknown_ids_with_recovery_guidance() {
        let temp_dir = tempdir().unwrap();
        let store = Arc::new(SymbolStore::in_memory().expect("in-memory symbol store"));
        let service =
            crate::language_service::LanguageService::new(temp_dir.path().to_path_buf(), store)
                .unwrap();

        let err = require_symbol_by_id(&service, "synthetic:not-a-real-id").unwrap_err();

        assert!(err.contains("'synthetic:not-a-real-id'"), "got: {err}");
        assert!(err.contains("symbol_search"), "got: {err}");
        assert!(err.contains("symbol_outline"), "got: {err}");
        assert!(err.contains("do not synthesize"), "got: {err}");
    }

    /// Track F — the empty-result trust matrix: absence claims must degrade
    /// honestly with path support, index health, truncation, and low-signal
    /// suppression. `trustworthy_empty` is a reserved value that is NEVER
    /// emitted for relationship-kind queries: "kind modelled" is not "kind
    /// exhaustively covered" (Rust calls inside macro token trees are never
    /// extracted; callers in unindexed/unsupported files are invisible; Rust
    /// usage edges are file-local-const only).
    #[test]
    fn empty_result_trust_matrix_classifies_absence_honestly() {
        use crate::language_service::{IndexHealthSnapshot, IndexHealthStatus};
        use crate::tree_sitter::SymbolRelationshipType;

        let fresh = IndexHealthSnapshot {
            status: IndexHealthStatus::Fresh,
            ..IndexHealthSnapshot::default()
        };
        let call = [SymbolRelationshipType::Call];

        // Unsupported path wins regardless of health.
        assert_eq!(
            empty_result_trust_from_parts(&fresh, Some("assets/logo.png"), &call, 0, false, 0),
            "unsupported"
        );
        // Even the best case — fresh index, fully supported language, modelled
        // kind, nothing truncated, nothing suppressed — must NOT claim
        // `trustworthy_empty`: extraction is not exhaustive (macro token
        // trees, cross-language callers, file-local-only usage).
        assert_eq!(
            empty_result_trust_from_parts(&fresh, Some("src/main.rs"), &call, 0, false, 0),
            "partial_coverage"
        );
        // Fresh, but the language models no relationship kinds at all
        // (C/C++ is definitions-only) -> partial coverage, never "unused".
        assert_eq!(
            empty_result_trust_from_parts(&fresh, Some("src/main.cpp"), &call, 0, false, 0),
            "partial_coverage"
        );
        // Fresh, but a kind the language does not model (Rust has no
        // `handles` extraction).
        assert_eq!(
            empty_result_trust_from_parts(
                &fresh,
                Some("src/main.rs"),
                &[SymbolRelationshipType::Handles],
                0,
                false,
                0
            ),
            "partial_coverage"
        );
        // Kind-agnostic queries can never vouch for exhaustive coverage.
        assert_eq!(
            empty_result_trust_from_parts(&fresh, Some("src/main.rs"), &[], 0, false, 0),
            "partial_coverage"
        );
        // A truncated fetch cannot prove absence.
        assert_eq!(
            empty_result_trust_from_parts(&fresh, Some("src/main.rs"), &call, 3, true, 0),
            "partial_coverage"
        );
        // Suppressed low-signal edges force partial_coverage: the serialized
        // (possibly empty) view is not the full known set.
        assert_eq!(
            empty_result_trust_from_parts(&fresh, Some("src/main.rs"), &call, 0, false, 2),
            "partial_coverage"
        );
        // Stale-file overlap downgrades even a Fresh status.
        let stale_overlap = IndexHealthSnapshot {
            status: IndexHealthStatus::Fresh,
            stale_files: 2,
            ..IndexHealthSnapshot::default()
        };
        assert_eq!(
            empty_result_trust_from_parts(&stale_overlap, Some("src/main.rs"), &call, 0, false, 0),
            "stale"
        );
        let indexing = IndexHealthSnapshot {
            status: IndexHealthStatus::Indexing,
            ..IndexHealthSnapshot::default()
        };
        assert_eq!(
            empty_result_trust_from_parts(&indexing, Some("src/main.rs"), &call, 0, false, 0),
            "indexing"
        );
        // Default snapshot is Unknown -> cold/unavailable.
        assert_eq!(
            empty_result_trust_from_parts(
                &IndexHealthSnapshot::default(),
                Some("src/main.rs"),
                &call,
                0,
                false,
                0
            ),
            "unavailable"
        );
    }

    /// Track L — only unresolved generic/short call-ish targets are low
    /// signal; resolved edges and structural relationships never are.
    #[test]
    fn classify_reference_signal_flags_only_unresolved_generic_targets() {
        use crate::tree_sitter::SymbolRelationshipType;

        // Unresolved generic stdlib helpers -> low signal.
        assert!(classify_reference_signal(&test_reference(
            "len",
            SymbolRelationshipType::Call,
            None,
            None,
            2
        )));
        assert!(classify_reference_signal(&test_reference(
            "clone",
            SymbolRelationshipType::Call,
            None,
            None,
            2
        )));
        // Very short unresolved names -> low signal.
        assert!(classify_reference_signal(&test_reference(
            "ok",
            SymbolRelationshipType::Call,
            None,
            None,
            2
        )));
        // Resolved edges are never low signal, generic name or not.
        assert!(!classify_reference_signal(&test_reference(
            "len",
            SymbolRelationshipType::Call,
            Some("target-id"),
            Some(0.95),
            2
        )));
        // Structural relationships stay even when unresolved.
        assert!(!classify_reference_signal(&test_reference(
            "len",
            SymbolRelationshipType::Import,
            None,
            None,
            2
        )));
        // Unresolved but specific project names stay.
        assert!(!classify_reference_signal(&test_reference(
            "MyService",
            SymbolRelationshipType::Call,
            None,
            None,
            2
        )));
    }

    /// Track L — suppression counts distinct (post-dedupe) edges, and each
    /// serialized group ranks resolved edges first, then confidence desc.
    #[test]
    fn low_signal_suppression_counts_deduped_edges_and_ranks_resolved_first() {
        use crate::tree_sitter::SymbolRelationshipType;

        let mut groups = BTreeMap::new();
        groups.insert(
            "call".to_string(),
            vec![
                test_reference("len", SymbolRelationshipType::Call, None, None, 2),
                test_reference(
                    "helper",
                    SymbolRelationshipType::Call,
                    Some("t1"),
                    Some(0.6),
                    9,
                ),
                test_reference("MyService", SymbolRelationshipType::Call, None, None, 5),
                test_reference(
                    "helper",
                    SymbolRelationshipType::Call,
                    Some("t2"),
                    Some(0.95),
                    4,
                ),
            ],
        );

        let mut suppressed = 0usize;
        let mut direction_total = 0usize;
        let mut relationship_totals = BTreeMap::new();
        let mut symbol_registry = BTreeMap::new();
        let serialized = serialize_reference_groups(
            groups,
            false,
            0,
            usize::MAX,
            &mut symbol_registry,
            &mut suppressed,
            &mut direction_total,
            &mut relationship_totals,
        );

        assert_eq!(suppressed, 1);
        assert_eq!(direction_total, 3);
        assert_eq!(relationship_totals.get("call"), Some(&3));
        let calls = serialized.get("call").expect("call group kept");
        assert_eq!(calls.len(), 3);
        // Resolved first, confidence desc, unresolved last.
        assert_eq!(calls[0]["target_symbol_id"], "t2");
        assert_eq!(calls[1]["target_symbol_id"], "t1");
        assert_eq!(calls[2]["target_name"], "MyService");

        // include_low_signal disables suppression entirely.
        let (kept, exhaustive_suppressed) = partition_low_signal_references(
            vec![test_reference(
                "len",
                SymbolRelationshipType::Call,
                None,
                None,
                2,
            )],
            true,
        );
        assert_eq!(exhaustive_suppressed, 0);
        assert_eq!(kept.len(), 1);

        // A group that suppression empties is dropped, but still counted.
        let mut all_generic = BTreeMap::new();
        all_generic.insert(
            "call".to_string(),
            vec![test_reference(
                "len",
                SymbolRelationshipType::Call,
                None,
                None,
                2,
            )],
        );
        let mut suppressed_all = 0usize;
        let mut total_all = 0usize;
        let mut totals_all = BTreeMap::new();
        let mut empty_registry = BTreeMap::new();
        let empty_serialized = serialize_reference_groups(
            all_generic,
            false,
            0,
            usize::MAX,
            &mut empty_registry,
            &mut suppressed_all,
            &mut total_all,
            &mut totals_all,
        );
        assert_eq!(suppressed_all, 1);
        assert_eq!(total_all, 0);
        assert!(empty_serialized.is_empty());
        assert!(totals_all.is_empty());
    }

    /// Finding O — symbol_references pagination: `offset` indexes the ranked
    /// post-suppression list per relationship group, ranking is a TOTAL order
    /// (final tie-breakers: target_name, then source symbol id), so page 0 and
    /// page 1 are disjoint, their union equals the unpaged set, and no
    /// reference is ever duplicated across pages.
    #[test]
    fn symbol_references_pages_are_disjoint_and_union_to_the_unpaged_set() {
        use crate::tree_sitter::SymbolRelationshipType;

        // Five resolved references with IDENTICAL confidence, file, and line —
        // only the target_name / source-symbol-id tie-breakers order them, so
        // any comparator weaker than a total order would make paging flaky.
        let make = |source_id: &str, target: &str| {
            let mut reference = test_reference(
                target,
                SymbolRelationshipType::Call,
                Some("resolved-target"),
                Some(0.9),
                7,
            );
            reference.source_symbol = test_symbol(source_id, "caller", SymbolType::Function, 1, None);
            reference
        };
        let references = vec![
            make("s3", "HelperC"),
            make("s1", "HelperA"),
            make("s5", "HelperE"),
            make("s2", "HelperB"),
            make("s4", "HelperD"),
        ];

        let page_keys = |input: Vec<crate::symbol_index::SymbolReference>,
                         offset: usize,
                         limit: usize|
         -> Vec<(String, String)> {
            let mut groups = BTreeMap::new();
            groups.insert("call".to_string(), input);
            let mut suppressed = 0usize;
            let mut total = 0usize;
            let mut totals = BTreeMap::new();
            let mut symbol_registry = BTreeMap::new();
            let serialized = serialize_reference_groups(
                groups,
                false,
                offset,
                limit,
                &mut symbol_registry,
                &mut suppressed,
                &mut total,
                &mut totals,
            );
            serialized
                .get("call")
                .map(|entries| {
                    entries
                        .iter()
                        .map(|entry| {
                            (
                                entry["source_symbol_id"].as_str().unwrap().to_string(),
                                entry["target_name"].as_str().unwrap().to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let reversed = || references.iter().rev().cloned().collect::<Vec<_>>();

        let unpaged = page_keys(references.clone(), 0, usize::MAX);
        assert_eq!(unpaged.len(), 5);

        // Deliberately feed DIFFERENT input orders to different pages: only a
        // total-order comparator keeps the pages consistent (a stable sort
        // with a partial comparator would leak store order into the pages).
        let page0 = page_keys(reversed(), 0, 2);
        let page1 = page_keys(references.clone(), 2, 2);
        let page2 = page_keys(reversed(), 4, 2);
        assert_eq!(page0.len(), 2);
        assert_eq!(page1.len(), 2);
        assert_eq!(page2.len(), 1);

        // Disjoint: no key appears on more than one page.
        for key in &page0 {
            assert!(!page1.contains(key) && !page2.contains(key), "dup: {key:?}");
        }
        for key in &page1 {
            assert!(!page2.contains(key), "dup: {key:?}");
        }

        // Union in order equals the unpaged ranked list (no dups, no gaps).
        let mut union = Vec::new();
        union.extend(page0);
        union.extend(page1);
        union.extend(page2);
        assert_eq!(union, unpaged);

        // Paging past the end yields an empty (dropped) group, not an error.
        assert!(page_keys(references.clone(), 5, 2).is_empty());

        // Determinism: the same page is identical regardless of input order.
        assert_eq!(
            page_keys(references.clone(), 2, 2),
            page_keys(reversed(), 2, 2)
        );
    }

    /// Finding P — endpoint-level invalid-ID boundary: an invented symbol_id
    /// through the shared graph-args resolver produces the actionable
    /// recovery error, and the prefixed path-endpoint variant preserves the
    /// source/target prefix on that same error.
    #[test]
    fn graph_args_and_path_endpoints_reject_invented_symbol_ids_actionably() {
        let temp_dir = tempdir().unwrap();
        let store = Arc::new(SymbolStore::in_memory().expect("in-memory symbol store"));
        let service =
            crate::language_service::LanguageService::new(temp_dir.path().to_path_buf(), store)
                .unwrap();

        let mut args = HashMap::new();
        args.insert(
            "symbol_id".to_string(),
            serde_json::json!("src/fake.rs::invented#function"),
        );
        let err = resolve_symbol_from_graph_args(temp_dir.path(), &service, &args).unwrap_err();
        assert!(err.contains("'src/fake.rs::invented#function'"), "got: {err}");
        assert!(err.contains("symbol_search"), "got: {err}");
        assert!(err.contains("symbol_outline"), "got: {err}");
        assert!(err.contains("do not synthesize"), "got: {err}");

        // Prefixed path-endpoint variant (symbol_path source/target): the
        // endpoint context survives on the same actionable error.
        for prefix in ["source", "target"] {
            let mut endpoint_args = HashMap::new();
            endpoint_args.insert(
                format!("{prefix}_symbol_id"),
                serde_json::json!("src/fake.rs::invented#function"),
            );
            let err =
                resolve_symbol_path_endpoint(temp_dir.path(), &service, &endpoint_args, prefix)
                    .unwrap_err();
            assert!(err.starts_with(&format!("{prefix}: ")), "got: {err}");
            assert!(err.contains("symbol_search"), "got: {err}");
            assert!(err.contains("symbol_outline"), "got: {err}");
            assert!(err.contains("do not synthesize"), "got: {err}");
        }
    }

    /// Track H — mode arg: missing defaults to phrase; unknown values are an
    /// explicit error listing the valid modes.
    #[test]
    fn anchor_query_mode_arg_defaults_to_phrase_and_rejects_unknown_modes() {
        use crate::symbol_index::AnchorQueryMode;

        let empty = HashMap::new();
        assert_eq!(
            parse_anchor_query_mode_arg(&empty).unwrap(),
            AnchorQueryMode::Phrase
        );

        let mut args = HashMap::new();
        args.insert("mode".to_string(), serde_json::json!("any_terms"));
        assert_eq!(
            parse_anchor_query_mode_arg(&args).unwrap(),
            AnchorQueryMode::AnyTerms
        );
        args.insert("mode".to_string(), serde_json::json!("all_terms"));
        assert_eq!(
            parse_anchor_query_mode_arg(&args).unwrap(),
            AnchorQueryMode::AllTerms
        );

        args.insert("mode".to_string(), serde_json::json!("fuzzy"));
        let err = parse_anchor_query_mode_arg(&args).unwrap_err();
        assert!(err.contains("'fuzzy'"), "got: {err}");
        assert!(err.contains("phrase"), "got: {err}");
        assert!(err.contains("all_terms"), "got: {err}");
        assert!(err.contains("any_terms"), "got: {err}");
    }

    #[test]
    fn symbol_query_context_is_connected_confidence_filtered_and_budgeted() {
        let temp_dir = tempdir().unwrap();
        fs::write(
            temp_dir.path().join("query.ts"),
            "export function leaf() {}\nexport function middle() { leaf(); }\nexport function root() {\n  // WHY: Keep graph context tied to the entry point.\n  middle();\n}\n",
        )
        .unwrap();
        let store = std::sync::Arc::new(
            crate::symbol_index::SymbolStore::in_memory().expect("in-memory symbol store"),
        );
        let service =
            crate::language_service::LanguageService::new(temp_dir.path().to_path_buf(), store)
                .unwrap();
        service.index_file("query.ts").unwrap();

        let payload = build_symbol_query_context(
            &service,
            "root call flow",
            &[crate::tree_sitter::SymbolRelationshipType::Call],
            crate::language_service::SymbolTraceDirection::Outgoing,
            2,
            50,
            50,
            10,
            1,
            0.5,
            1_000,
        )
        .unwrap();

        assert_eq!(payload["summary"]["seed_count"], 1);
        assert!(payload["summary"]["edge_count"].as_u64().unwrap_or(0) >= 1);
        assert!(payload["summary"]["node_count"].as_u64().unwrap_or(0) >= 2);
        assert!(payload["semantic_context"]
            .as_array()
            .is_some_and(|anchors| {
                anchors.iter().any(|anchor| {
                    anchor["kind"] == "rationale"
                        && anchor["value"] == "Keep graph context tied to the entry point."
                })
            }));
        assert!(
            payload["summary"]["edge_count"].as_u64().unwrap_or(0)
                <= payload["budget"]["edge_limit"].as_u64().unwrap_or(0)
        );
        assert!(payload["edges"]
            .as_array()
            .is_some_and(|edges| edges.iter().all(|edge| {
                edge["resolution"]["confidence_score"]
                    .as_f64()
                    .unwrap_or(0.0)
                    >= 0.5
            })));
    }

    #[test]
    fn symbol_reference_resolution_marks_resolved_and_fallback_confidence() {
        let source = test_symbol("caller", "caller", SymbolType::Function, 1, None);
        let target = test_symbol("helper", "helper", SymbolType::Function, 3, None);
        let resolved = crate::symbol_index::SymbolReference {
            source_symbol: source.clone(),
            relationship_type: crate::tree_sitter::SymbolRelationshipType::Call,
            target_name: "helper".to_string(),
            target_symbol_id: Some(target.id.clone()),
            target_symbol: Some(target),
            line: 2,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: Some("same_file_unique".to_string()),
            resolution_confidence: Some(1.0),
            receiver_type: None,
            receiver_is_self: false,
            import_path: None,
            imported_name: None,
            byte_offset: None,
            qualifier_segments: None,
            call_form: None,
            unresolved_reason: None,
        };
        let fallback = crate::symbol_index::SymbolReference {
            source_symbol: source,
            relationship_type: crate::tree_sitter::SymbolRelationshipType::Call,
            target_name: "helper".to_string(),
            target_symbol_id: None,
            target_symbol: None,
            line: 2,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: None,
            resolution_confidence: None,
            receiver_type: None,
            receiver_is_self: false,
            import_path: None,
            imported_name: None,
            byte_offset: None,
            qualifier_segments: None,
            call_form: None,
            unresolved_reason: None,
        };

        assert_eq!(
            symbol_reference_resolution_json(&resolved)["strategy"],
            "same_file_unique"
        );
        assert_eq!(
            symbol_reference_resolution_json(&resolved)["confidence"],
            "high"
        );
        assert_eq!(
            symbol_reference_resolution_json(&fallback)["strategy"],
            "unresolved"
        );
        assert_eq!(
            symbol_reference_resolution_json(&fallback)["confidence"],
            "none"
        );

        let edge = symbol_reference_to_json(&resolved);
        assert_eq!(edge["source_symbol_id"], "caller");
        assert_eq!(edge["target_symbol_id"], "helper");
        assert!(edge.get("source_symbol").is_none());
        assert!(edge.get("target_symbol").is_none());
    }

    #[test]
    fn symbol_search_connection_includes_resolution_metadata() {
        let source = test_symbol("caller", "caller", SymbolType::Function, 1, None);
        let target = test_symbol("helper", "helper", SymbolType::Function, 3, None);
        let reference = crate::symbol_index::SymbolReference {
            source_symbol: source,
            relationship_type: crate::tree_sitter::SymbolRelationshipType::Call,
            target_name: "helper".to_string(),
            target_symbol_id: Some(target.id.clone()),
            target_symbol: Some(target),
            line: 2,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: Some("imported_unique".to_string()),
            resolution_confidence: Some(0.95),
            receiver_type: Some("Helper".to_string()),
            receiver_is_self: false,
            import_path: Some("./helper".to_string()),
            imported_name: Some("helper".to_string()),
            byte_offset: None,
            qualifier_segments: None,
            call_form: None,
            unresolved_reason: None,
        };

        let connection = symbol_search_connection_json(&reference, "outgoing");

        assert_eq!(connection["resolution"]["strategy"], "imported_unique");
        assert_eq!(connection["resolution"]["confidence"], "high");
        assert_eq!(connection["resolution"]["confidence_score"], 0.95);
        assert_eq!(connection["resolution"]["receiver_type"], "Helper");
        assert_eq!(connection["resolution"]["import_path"], "./helper");
        assert_eq!(connection["resolution"]["imported_name"], "helper");
        assert_eq!(connection["resolution"]["resolved"], true);
        assert_eq!(connection["observation"]["kind"], "syntax_extracted");
    }

    #[test]
    fn qualified_rust_reference_wire_preserves_exact_observation_identity() {
        let source = test_symbol("caller", "caller", SymbolType::Function, 1, None);
        let target = test_symbol("new", "Store::new", SymbolType::Method, 3, None);
        let reference = crate::symbol_index::SymbolReference {
            source_symbol: source,
            relationship_type: crate::tree_sitter::SymbolRelationshipType::Call,
            target_name: "new".to_string(),
            target_symbol_id: Some(target.id.clone()),
            target_symbol: Some(target),
            line: 2,
            observation_kind: crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            resolution_strategy: Some("rust_use_binding".to_string()),
            resolution_confidence: Some(1.0),
            receiver_type: None,
            receiver_is_self: false,
            import_path: None,
            imported_name: None,
            byte_offset: Some(137),
            qualifier_segments: Some(vec!["ImportedStore".to_string()]),
            call_form: Some("associated".to_string()),
            unresolved_reason: None,
        };

        let edge = symbol_reference_to_json(&reference);
        assert_eq!(edge["byte_offset"], 137);
        assert_eq!(edge["qualifier_segments"], serde_json::json!(["ImportedStore"]));
        assert_eq!(edge["call_form"], "associated");
        assert_eq!(edge["observed_qualified_target"], "ImportedStore::new");
        assert_eq!(edge["resolution"]["strategy"], "rust_use_binding");
        assert_eq!(edge["resolution"]["confidence_score"], 1.0);
    }

    #[test]
    fn related_symbol_json_labels_lexical_similarity_as_heuristic() {
        let symbol = test_symbol("style", ".buttonPrimary", SymbolType::CssSelector, 1, None);
        let related = crate::language_service::RelatedSymbol {
            symbol,
            relationship: "lexical_similarity".to_string(),
            reason: "shares identifier tokens".to_string(),
            score: 58,
            distance: 3,
        };

        let payload = related_symbol_to_json(&related);

        assert_eq!(payload["relationship"], "lexical_similarity");
        assert_eq!(payload["evidence"]["kind"], "identifier_token_overlap");
        assert_eq!(payload["evidence"]["structural"], false);
        assert_eq!(payload["evidence"]["confidence"], "heuristic");
    }

    #[test]
    fn related_symbol_json_labels_graph_relationships_as_structural() {
        let symbol = test_symbol("helper", "helper", SymbolType::Function, 1, None);
        let related = crate::language_service::RelatedSymbol {
            symbol,
            relationship: "outgoing_call".to_string(),
            reason: "caller has an outgoing call relationship to helper".to_string(),
            score: 88,
            distance: 1,
        };

        let payload = related_symbol_to_json(&related);

        assert_eq!(payload["relationship"], "outgoing_call");
        assert_eq!(payload["evidence"]["kind"], "graph_relationship");
        assert_eq!(payload["evidence"]["structural"], true);
        assert_eq!(payload["evidence"]["confidence"], "high");
    }

    #[test]
    fn symbol_json_serialization_escapes_control_characters() {
        let mut symbol = test_symbol(
            "control",
            "quote\"slash\\control",
            SymbolType::Function,
            1,
            None,
        );
        let docstring = "line\n tab\t carriage\r control\u{0001}";
        symbol.docstring = Some(docstring.to_string());

        // Use the full serializer: escaping must be correct for the embedded docstring
        // (the lean `symbol_to_json` omits it by design — see reference-not-text).
        let payload = symbol_to_json_full(&symbol);
        let serialized = serde_json::to_string(&payload).unwrap();

        assert!(serialized.contains("\\\""));
        assert!(serialized.contains("\\\\"));
        assert!(serialized.contains("\\n"));
        assert!(serialized.contains("\\t"));
        assert!(serialized.contains("\\r"));
        assert!(serialized.contains("\\u0001"));

        let parsed: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(parsed["name"], symbol.name);
        assert_eq!(parsed["docstring"], docstring);
    }

    /// M5.14 Step 2 — bulk symbol results are references, not text: no embedded
    /// docstring (just a `has_docstring` flag + the byte range to read it), but the
    /// compact signature and locating fields stay. The targeted `symbol_to_json_full`
    /// still embeds the docstring.
    #[test]
    fn bulk_symbol_json_omits_docstring_but_keeps_reference() {
        let mut symbol = test_symbol("f", "f", SymbolType::Function, 1, None);
        symbol.docstring = Some("A multi-line doc comment that could be kilobytes".to_string());
        symbol.signature = Some("(x: i32) -> bool".to_string());

        let lean = symbol_to_json(&symbol);
        assert!(
            lean.get("docstring").is_none(),
            "bulk results must not embed the full docstring"
        );
        assert_eq!(lean["has_docstring"], serde_json::json!(true));
        assert_eq!(lean["signature"], serde_json::json!("(x: i32) -> bool"));
        assert!(
            lean.get("byte_offset").is_some() && lean.get("range").is_some(),
            "the locating reference (byte range + line range) must remain"
        );

        let full = symbol_to_json_full(&symbol);
        assert_eq!(
            full["docstring"],
            serde_json::json!("A multi-line doc comment that could be kilobytes"),
            "targeted symbol_resolve still returns the docstring"
        );
    }

    #[test]
    fn model_facing_source_coordinates_use_one_based_lines() {
        let symbol = test_symbol("f", "f", SymbolType::Function, 0, None);
        let payload = symbol_to_json(&symbol);

        assert_eq!(payload["range"]["start"]["line"], 1);
        assert_eq!(payload["range"]["start"]["character"], 0);
        assert_eq!(payload["range"]["end"]["line"], 1);
        assert_eq!(payload["range"]["end"]["character"], 10);

        let observation = relationship_observation_json(
            crate::symbol_index::RelationshipObservationKind::SyntaxExtracted,
            "src/example.ts",
            0,
        );
        assert_eq!(observation["line"], 1);
    }

    #[test]
    fn parse_relationship_types_supports_single_and_multiple_filters() {
        let mut single = HashMap::new();
        single.insert(
            "relationship".to_string(),
            serde_json::Value::String("import".to_string()),
        );
        assert_eq!(
            parse_relationship_types_arg(&single).unwrap(),
            vec![crate::tree_sitter::SymbolRelationshipType::Import]
        );

        let mut multiple = HashMap::new();
        multiple.insert(
            "relationships".to_string(),
            serde_json::json!(["call", "export"]),
        );
        assert_eq!(
            parse_relationship_types_arg(&multiple).unwrap(),
            vec![
                crate::tree_sitter::SymbolRelationshipType::Call,
                crate::tree_sitter::SymbolRelationshipType::Export,
            ]
        );
    }

    #[test]
    fn symbol_inventory_summary_counts_types_and_hierarchy() {
        let symbols = vec![
            test_symbol("module", "example", SymbolType::Module, 0, None),
            test_symbol("class", "UserService", SymbolType::Class, 1, None),
            test_symbol("method", "getUser", SymbolType::Method, 2, Some("class")),
        ];

        let summary = symbol_inventory_summary(&symbols);

        assert_eq!(summary["total_symbols"], 3);
        assert_eq!(summary["top_level_symbols"], 2);
        assert_eq!(summary["symbols_with_children"], 1);
        assert_eq!(summary["by_type"]["class"], 1);
        assert_eq!(summary["by_type"]["method"], 1);
        assert_eq!(summary["by_type"]["module"], 1);
    }

    #[test]
    fn symbol_inventory_entries_are_ordered_bounded_and_include_child_counts() {
        let symbols = vec![
            test_symbol("method", "getUser", SymbolType::Method, 20, Some("class")),
            test_symbol("class", "UserService", SymbolType::Class, 10, None),
            test_symbol("helper", "helper", SymbolType::Function, 30, None),
        ];

        let entries = symbol_inventory_entries(&symbols, 2, false);

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["name"], "UserService");
        assert_eq!(entries[0]["child_count"], 1);
        assert_eq!(entries[0]["line_range"]["start_line"], 11);
        assert_eq!(entries[1]["name"], "getUser");
        assert!(entries[0]["docstring"].is_null());
    }

    #[test]
    fn compact_outline_defaults_to_top_level_non_import_symbols() {
        let symbols = vec![
            test_symbol("import", "use::Thing", SymbolType::Import, 0, None),
            test_symbol("class", "UserService", SymbolType::Class, 1, None),
            test_symbol("method", "getUser", SymbolType::Method, 2, Some("class")),
            test_symbol("local", "temporary", SymbolType::Variable, 3, Some("method")),
        ];

        let compact = select_outline_symbols(&symbols, false, false, false, 4);
        assert_eq!(compact.iter().map(|symbol| symbol.name.as_str()).collect::<Vec<_>>(), ["UserService"]);

        let nested = select_outline_symbols(&symbols, true, true, false, 4);
        assert_eq!(
            nested.iter().map(|symbol| symbol.name.as_str()).collect::<Vec<_>>(),
            ["use::Thing", "UserService", "getUser"]
        );

        let with_locals = select_outline_symbols(&symbols, true, true, true, 4);
        assert_eq!(with_locals.len(), 4);
    }

    #[test]
    fn compact_outline_nodes_are_bounded_and_do_not_emit_full_symbol_payloads() {
        let symbols = vec![
            test_symbol("class", "UserService", SymbolType::Class, 10, None),
            test_symbol("method", "getUser", SymbolType::Method, 20, Some("class")),
            test_symbol("helper", "helper", SymbolType::Function, 30, None),
        ];
        let mut by_parent = HashMap::new();
        for symbol in symbols {
            by_parent
                .entry(symbol.parent_id.clone())
                .or_insert_with(Vec::new)
                .push(symbol);
        }

        let mut emitted = 0usize;
        let nodes = compact_outline_nodes_for_parent(&by_parent, None, 2, 4, 0, &mut emitted);

        assert_eq!(emitted, 2);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["name"], "UserService");
        assert_eq!(nodes[0]["child_count"], 1);
        assert_eq!(nodes[0]["children"][0]["name"], "getUser");
        assert!(nodes[0]["byte_offset"].is_null());
    }

    #[test]
    fn apply_edit_miss_handles_multibyte_text_at_the_old_preview_boundary() {
        let workspace = tempfile::tempdir().unwrap();
        let file = workspace.path().join("example.txt");
        std::fs::write(&file, "original").unwrap();
        let args = serde_json::json!({
            "path": "example.txt",
            "old_text": format!("{}ñ", "a".repeat(99)),
            "new_text": "replacement"
        });
        let result = execute_tool(workspace.path(), "apply_edit", &args.to_string());
        assert!(!result.success);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "original");
    }

    #[test]
    fn apply_patch_replaces_single_exact_match() {
        let content = "A\nTARGET\nB\n";
        let updated = apply_patch_to_string(content, "TARGET", "REPLACED").unwrap();
        assert_eq!(updated, "A\nREPLACED\nB\n");
    }

    #[test]
    fn apply_patch_miss_diagnoses_em_dash_confusable() {
        // The file uses an em dash; the model retyped it as a hyphen. The
        // error must name the exact characters instead of a generic miss.
        let content = "intro\nranking — strict and explainable\noutro\n";
        let err = apply_patch_to_string(content, "ranking - strict and explainable", "x")
            .unwrap_err();
        assert!(err.contains("U+2014"), "should name the em dash: {err}");
        assert!(err.contains("U+002D"), "should name the hyphen: {err}");
        assert!(err.contains("line 2"), "should locate the region: {err}");
    }

    #[test]
    fn apply_patch_miss_diagnoses_curly_quote_confusable() {
        let content = "say \u{201C}hello\u{201D} now\n";
        let err = apply_patch_to_string(content, "say \"hello\" now", "x").unwrap_err();
        assert!(err.contains("U+201C"), "should name the curly quote: {err}");
    }

    #[test]
    fn apply_patch_miss_without_confusable_keeps_generic_error() {
        let content = "alpha\nbeta\ngamma\n";
        let err = apply_patch_to_string(content, "delta", "x").unwrap_err();
        assert!(
            !err.contains("Unicode punctuation"),
            "no confusable hint expected: {err}"
        );
        assert!(err.contains("old_text not found"), "generic error kept: {err}");
    }

    #[test]
    fn client_tool_names_cover_every_defined_and_dispatched_tool() {
        for definition in crate::ai_workflow::get_tool_definitions() {
            let name = definition["name"].as_str().expect("tool name");
            assert!(
                crate::tools::CLIENT_TOOL_NAMES.contains(&name),
                "{name} is missing from CLIENT_TOOL_NAMES"
            );
        }
        let workspace = tempdir().expect("tempdir");
        for name in crate::tools::CLIENT_TOOL_NAMES
            .iter()
            .filter(|name| **name != "run_command")
        {
            let result = execute_tool(workspace.path(), name, "{}");
            let error = result.error.unwrap_or_default();
            assert!(
                !error.starts_with("unknown tool"),
                "{name} is not dispatched"
            );
        }
    }

    #[test]
    fn execute_tool_supports_apply_patch_validated() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        fs::write(&file_path, "hello\nworld\n").expect("write test file");

        let result = execute_tool(
            workspace.path(),
            "apply_patch_validated",
            r#"{"path":"example.txt","old_text":"world","new_text":"blade"}"#,
        );

        assert!(result.success, "apply_patch_validated should succeed");
        let updated = fs::read_to_string(&file_path).expect("read updated file");
        assert_eq!(updated, "hello\nblade\n");
    }

    #[test]
    fn apply_patch_rejects_empty_noop_pair_in_patches_array() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        fs::write(&file_path, "hello\nworld\n").expect("write test file");

        let result = execute_tool(
            workspace.path(),
            "apply_patch",
            r#"{"path":"example.txt","patches":[{"old_text":"","new_text":""}]}"#,
        );

        assert!(!result.success, "empty no-op patch must fail");
        let content = fs::read_to_string(&file_path).expect("read file");
        assert_eq!(content, "hello\nworld\n", "file must not be rewritten");
    }

    #[test]
    fn apply_patch_rejects_empty_noop_pair_in_legacy_args() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        fs::write(&file_path, "hello\nworld\n").expect("write test file");

        let result = execute_tool(
            workspace.path(),
            "apply_patch",
            r#"{"path":"example.txt","old_text":"","new_text":""}"#,
        );

        assert!(!result.success, "empty no-op patch must fail");
        let content = fs::read_to_string(&file_path).expect("read file");
        assert_eq!(content, "hello\nworld\n", "file must not be rewritten");
    }

    #[test]
    fn apply_patch_rejects_identical_non_empty_pair() {
        let err = apply_patch_to_string("same text\n", "same", "same").unwrap_err();
        assert!(
            err.contains("old_text and new_text are identical"),
            "unexpected error: {err}"
        );

        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        fs::write(&file_path, "same text\n").expect("write test file");
        let result = execute_tool(
            workspace.path(),
            "apply_patch",
            r#"{"path":"example.txt","patches":[{"old_text":"same","new_text":"same"}]}"#,
        );
        assert!(!result.success, "identical pair must fail as a no-op");
    }

    #[test]
    fn apply_patch_rejects_empty_old_text_insertion() {
        let err = apply_patch_to_string("hello\n", "", "inserted\n").unwrap_err();
        assert!(
            err.contains("old_text is empty") && err.contains("write_file"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn apply_patch_deletion_with_empty_new_text_still_succeeds() {
        let updated = apply_patch_to_string("keep\nremove\n", "remove\n", "").unwrap();
        assert_eq!(updated, "keep\n");
    }

    #[test]
    fn failed_tool_content_includes_recovery_feedback_for_patch_failures() {
        let result = ToolResult::err(
            "old_text not found in file (searched 12 chars). Exact match required.",
        );

        let content = result.to_tool_content_for_tool("apply_patch");

        assert!(content.contains("tool_error: old_text not found"));
        assert!(content.contains("ZaguanBlade feedback:"));
        assert!(content.contains("read the current file or relevant line range again"));
    }

    #[test]
    fn skipped_tool_content_does_not_add_recovery_feedback() {
        let result = ToolResult::skipped("User skipped this action.");

        let content = result.to_tool_content_for_tool("apply_patch");

        assert!(content.contains("tool_error: User skipped this action."));
        assert!(!content.contains("ZaguanBlade feedback:"));
    }

    #[test]
    fn apply_patch_recovers_uniform_indent_shift_and_reindents_new_text() {
        let content = "    TARGET   \nB\n";
        let updated = apply_patch_to_string(content, "TARGET\n", "TARGET\nEXTRA\n").unwrap();
        assert_eq!(updated, "    TARGET\n    EXTRA\nB\n");
    }

    #[test]
    fn apply_multi_patch_recovers_whitespace_drift() {
        let content = "    TARGET   \nB\n";
        let patches = vec![PatchHunk {
            old_text: "TARGET\n".to_string(),
            new_text: "TARGET\nEXTRA\n".to_string(),
            start_line: None,
            end_line: None,
        }];
        let updated = apply_multi_patch_to_string(content, &patches).unwrap();
        assert_eq!(updated, "    TARGET\n    EXTRA\nB\n");
    }

    #[test]
    fn apply_patch_recovers_trailing_whitespace_drift_preserving_indentation() {
        let content = "fn main() {\n    let x = 1;   \n    let y = 2;\n}\n";
        let updated = apply_patch_to_string(
            content,
            "    let x = 1;\n    let y = 2;\n",
            "    let x = 10;\n    let y = 2;\n",
        )
        .unwrap();
        assert_eq!(updated, "fn main() {\n    let x = 10;\n    let y = 2;\n}\n");
    }

    #[test]
    fn apply_patch_recovers_removed_indentation() {
        let content = "code line\n";
        let updated =
            apply_patch_to_string(content, "    code line\n", "    changed line\n").unwrap();
        assert_eq!(updated, "changed line\n");
    }

    #[test]
    fn apply_patch_rejects_ambiguous_whitespace_normalized_match() {
        let content = "  first\n  second\nC\n    first\n    second\nD\n";
        let err = apply_patch_to_string(content, "first\nsecond\n", "replaced\n").unwrap_err();
        assert!(
            err.contains("Ambiguous match") && err.contains("whitespace normalization"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn apply_patch_rejects_content_drift_beyond_whitespace() {
        let content = "let value = compute();\n";
        let err = apply_patch_to_string(content, "let value = calculate();\n", "let value = 1;\n")
            .unwrap_err();
        assert!(
            err.contains("old_text not found in file"),
            "unexpected error: {err}"
        );
        assert!(err.contains("read_file_range"), "unexpected error: {err}");
    }

    #[test]
    fn apply_patch_not_found_error_points_at_partial_anchor_line() {
        let content = "alpha\nbeta\ngamma\n";
        let err = apply_patch_to_string(content, "beta\nDIFFERENT\n", "beta\nnew\n").unwrap_err();
        assert!(
            err.contains("does appear at line 2"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn apply_patch_line_hint_recovers_whitespace_drift_within_window() {
        let content = "A\n  TARGET\nB\n  TARGET   \nC\n";
        let updated = apply_patch_to_string_with_line_hint(
            content,
            "TARGET\n",
            "REPLACED\n",
            Some(4),
            Some(4),
        )
        .unwrap();
        assert_eq!(updated, "A\n  TARGET\nB\n  REPLACED\nC\n");
    }

    #[test]
    fn batch_rejects_non_read_only_tool_calls() {
        let workspace = tempdir().expect("tempdir");
        let args = r#"{
            "calls": [
                {"tool": "run_command", "arguments": {"command": "echo hi"}}
            ]
        }"#;

        let result = execute_tool(workspace.path(), "batch", args);
        assert!(
            result.success,
            "batch should return structured all-settled output"
        );

        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("batch json output");
        let first = payload["results"][0].clone();
        assert_eq!(first["ok"].as_bool(), Some(false));
        assert!(first["error"]
            .as_str()
            .unwrap_or_default()
            .contains("read-only allowlist"));
    }

    #[test]
    fn batch_preserves_full_nested_tool_output() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("large.txt");
        let content = (0..220)
            .map(|i| format!("line {i:03} {}", "x".repeat(300)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file_path, &content).expect("write test file");

        let args = r#"{
            "calls": [
                {"tool": "read_file", "arguments": {"path": "large.txt"}}
            ]
        }"#;

        let result = execute_tool(workspace.path(), "batch", args);
        assert!(result.success, "batch should succeed");

        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("batch json output");
        let output = payload["results"][0]["output"]
            .as_str()
            .expect("nested output should be string");

        assert!(output.contains("line 000"));
        assert!(output.contains("line 219"));
        assert!(
            !output.contains("[TRUNCATED:"),
            "nested batch output should not be pre-truncated"
        );
    }

    #[test]
    fn read_file_returns_disk_content() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("current.txt");
        fs::write(&file_path, "disk content\n").expect("write test file");

        let result = execute_tool(workspace.path(), "read_file", r#"{"path":"current.txt"}"#);

        assert!(result.success, "read_file should succeed");
        assert!(result.content.contains("disk content"));
    }

    #[test]
    fn load_skill_returns_workspace_skill_body() {
        let workspace = tempdir().expect("tempdir");
        let skill_path = workspace.path().join(".agents/skills/example/SKILL.md");
        fs::create_dir_all(skill_path.parent().expect("skill path parent")).unwrap();
        fs::write(
            &skill_path,
            "---\nid: example\ndescription: Example workflow\n---\nRead references/guide.md.",
        )
        .expect("write skill");
        fs::create_dir_all(workspace.path().join(".agents/skills/example/references")).unwrap();
        fs::write(
            workspace
                .path()
                .join(".agents/skills/example/references/guide.md"),
            "reference details",
        )
        .expect("write referenced file");

        let result = execute_tool(workspace.path(), "load_skill", r#"{"skill_id":"example"}"#);

        assert!(result.success, "load_skill should succeed");
        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("load_skill json output");
        assert!(payload["skill_id"]
            .as_str()
            .unwrap_or_default()
            .starts_with("host:"));
        assert_eq!(
            payload["base_dir"].as_str(),
            Some(
                workspace
                    .path()
                    .join(".agents/skills/example")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert!(payload["instructions"]
            .as_str()
            .unwrap_or_default()
            .contains("Read references/guide.md."));
        assert_eq!(payload["complete"].as_bool(), Some(true));
        assert!(!result.content.contains("reference details"));
    }

    #[test]
    fn list_skills_returns_loadable_catalog_entries() {
        let workspace = tempdir().expect("tempdir");
        let skill_path = workspace.path().join(".agents/skills/review/SKILL.md");
        fs::create_dir_all(skill_path.parent().expect("skill path parent")).unwrap();
        fs::write(
            skill_path,
            "---\nname: review\ndescription: Review Rust changes carefully\n---\nReview the diff.",
        )
        .unwrap();

        let listed = execute_tool(
            workspace.path(),
            "list_skills",
            r#"{"query":"Rust review"}"#,
        );
        assert!(listed.success, "list_skills should succeed");
        let payload: serde_json::Value =
            serde_json::from_str(&listed.content).expect("list_skills json output");
        let skill_id = payload["skills"][0]["skill_id"]
            .as_str()
            .expect("listed skill id");

        let loaded = execute_tool(
            workspace.path(),
            "load_skill",
            &format!(r#"{{"skill_id":"{skill_id}"}}"#),
        );
        assert!(loaded.success, "listed skill should load");
        assert!(loaded.content.contains("Review the diff."));
    }

    #[cfg(unix)]
    #[test]
    fn read_file_rejects_external_workspace_symlink_skill_and_reads_local_skill() {
        use std::os::unix::fs::symlink;

        let workspace = tempdir().unwrap();
        let external = tempdir().unwrap();
        let external_skill_dir = external.path().join("sample");
        let external_reference = external_skill_dir.join("references/guide.md");
        fs::create_dir_all(external_reference.parent().unwrap()).unwrap();
        fs::write(
            external_skill_dir.join("SKILL.md"),
            "---\nname: sample\ndescription: External linked skill\n---\nRead references/guide.md.",
        )
        .unwrap();
        fs::write(&external_reference, "outside secret").unwrap();
        let skills_root = workspace.path().join(".agents/skills");
        fs::create_dir_all(&skills_root).unwrap();
        symlink(&external_skill_dir, skills_root.join("sample")).unwrap();

        // T5-01 security contract: a workspace symlink under `.agents/skills/`
        // must NOT authorize reading files outside the workspace.
        let escaped = execute_tool(
            workspace.path(),
            "read_file",
            &serde_json::json!({ "path": external_reference }).to_string(),
        );
        assert!(
            !escaped.success,
            "external target of workspace skill symlink must be rejected"
        );

        // An in-workspace skill resource remains readable.
        let local_reference = skills_root.join("local-skill/references/guide.md");
        fs::create_dir_all(local_reference.parent().unwrap()).unwrap();
        fs::write(
            skills_root.join("local-skill/SKILL.md"),
            "---\nname: local-skill\ndescription: Local workspace skill\n---\nRead references/guide.md.",
        )
        .unwrap();
        fs::write(&local_reference, "trusted reference").unwrap();
        let local_result = execute_tool(
            workspace.path(),
            "read_file",
            &serde_json::json!({ "path": local_reference }).to_string(),
        );
        assert!(
            local_result.success,
            "in-workspace skill resource should be readable"
        );
        assert!(local_result.content.contains("trusted reference"));
    }

    #[test]
    fn read_many_files_includes_metrics_in_summary() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("example.txt");
        fs::write(&file_path, "hello\nworld\n").expect("write test file");

        let result = execute_tool(
            workspace.path(),
            "read_many_files",
            r#"{"paths":["*.txt"],"max_files":10}"#,
        );
        assert!(result.success, "read_many_files should succeed");

        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("read_many_files json output");
        let metrics = &payload["summary"]["metrics"];
        assert_eq!(metrics["tool"].as_str(), Some("read_many_files"));
        assert!(metrics["calls"].as_u64().unwrap_or(0) >= 1);
        assert!(metrics["latency_ms"]["p50"].is_number());
        assert!(metrics["latency_ms"]["p95"].is_number());
    }

    #[test]
    fn read_many_files_returns_full_content_by_default() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("long.txt");
        let content = "x".repeat(70 * 1024);
        fs::write(&file_path, &content).expect("write test file");

        let result = execute_tool(
            workspace.path(),
            "read_many_files",
            r#"{"paths":["long.txt"],"max_files":10,"include_line_numbers":false}"#,
        );
        assert!(result.success, "read_many_files should succeed");

        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("read_many_files json output");
        let file = &payload["files"][0];
        assert_eq!(file["truncated"].as_bool(), Some(false));
        assert_eq!(file["content"].as_str(), Some(content.as_str()));
        assert_eq!(
            payload["summary"]["truncated_files"].as_u64(),
            Some(0),
            "default read_many_files should not truncate per-file content"
        );
    }

    #[test]
    fn read_many_files_honors_explicit_max_bytes_per_file() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("long.txt");
        fs::write(&file_path, "abcdefghij").expect("write test file");

        let result = execute_tool(
            workspace.path(),
            "read_many_files",
            r#"{"paths":["long.txt"],"max_files":10,"max_bytes_per_file":4,"include_line_numbers":false}"#,
        );
        assert!(result.success, "read_many_files should succeed");

        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("read_many_files json output");
        let file = &payload["files"][0];
        assert_eq!(file["truncated"].as_bool(), Some(true));
        assert_eq!(file["content"].as_str(), Some("abcd"));
        assert_eq!(file["byte_count"].as_u64(), Some(4));
        assert_eq!(file["original_byte_count"].as_u64(), Some(10));
        assert_eq!(payload["summary"]["truncated_files"].as_u64(), Some(1));
    }

    #[test]
    fn grep_timeout_clamps_min_default_max() {
        let empty = HashMap::new();
        assert_eq!(parse_grep_timeout_ms(&empty), GREP_TIMEOUT_DEFAULT_MS);

        let below_min =
            serde_json::from_str::<HashMap<String, serde_json::Value>>(r#"{"timeout_ms":100}"#)
                .expect("parse args");
        assert_eq!(parse_grep_timeout_ms(&below_min), GREP_TIMEOUT_MIN_MS);

        let above_max =
            serde_json::from_str::<HashMap<String, serde_json::Value>>(r#"{"timeout_ms":999999}"#)
                .expect("parse args");
        assert_eq!(parse_grep_timeout_ms(&above_max), GREP_TIMEOUT_MAX_MS);
    }

    #[test]
    fn grep_timeout_returns_structured_partial_payload() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("sample.txt");
        fs::write(&file_path, "needle one\nneedle two\nneedle three\n").expect("write test file");

        let result = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"needle","path":".","timeout_ms":500,"include_dependencies":false,"__test_force_timeout":true}"#,
            )
            .expect("parse args"),
            true,
        );

        assert!(result.success, "timeout path should be graceful");
        let payload: serde_json::Value =
            serde_json::from_str(&result.content).expect("timeout payload json");
        assert_eq!(payload["timed_out"].as_bool(), Some(true));
        assert_eq!(payload["timeout_ms"].as_u64(), Some(GREP_TIMEOUT_MIN_MS));
        assert!(payload["partial_results"].is_array());
        assert!(payload["result_count"].is_u64());
        assert_eq!(payload["searched_path"].as_str(), Some("."));
        assert!(payload["next_step_hint"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .contains("narrow"));
    }

    #[test]
    fn grep_non_timeout_behavior_is_unchanged_plain_output() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("alpha.txt");
        fs::write(&file_path, "first\nneedle\nlast\n").expect("write test file");

        let result = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"needle","path":".","timeout_ms":8000}"#,
            )
            .expect("parse args"),
            true,
        );

        assert!(result.success);
        assert!(result.content.contains("needle"));
        assert!(!result.content.trim_start().starts_with('{'));
    }

    #[test]
    fn grep_search_honors_max_results() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("many.txt");
        fs::write(
            &file_path,
            "needle one\nneedle two\nneedle three\nneedle four\nneedle five\n",
        )
        .expect("write test file");

        let result = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"needle","path":".","timeout_ms":8000,"max_results":2}"#,
            )
            .expect("parse args"),
            true,
        );

        assert!(result.success);
        assert_eq!(result.content.lines().count(), 2);
        assert!(result.content.contains("needle one"));
        assert!(result.content.contains("needle two"));
        assert!(!result.content.contains("needle three"));
    }

    #[test]
    fn grep_search_defaults_to_twenty_results() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("many.txt");
        let text = (1..=25)
            .map(|idx| format!("needle {idx}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file_path, format!("{text}\n")).expect("write test file");

        let result = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"needle","path":".","timeout_ms":8000}"#,
            )
            .expect("parse args"),
            true,
        );

        assert!(result.success);
        assert_eq!(result.content.lines().count(), 20);
        assert!(result.content.contains("needle 20"));
        assert!(!result.content.contains("needle 21"));
    }

    #[test]
    fn grep_search_clamps_max_results_to_twenty() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("many.txt");
        let text = (1..=25)
            .map(|idx| format!("needle {idx}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file_path, format!("{text}\n")).expect("write test file");

        let result = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"needle","path":".","timeout_ms":8000,"max_results":999}"#,
            )
            .expect("parse args"),
            true,
        );

        assert!(result.success);
        assert_eq!(result.content.lines().count(), 20);
        assert!(result.content.contains("needle 20"));
        assert!(!result.content.contains("needle 21"));
    }

    #[test]
    fn grep_dependency_opt_in_respected() {
        let workspace = tempdir().expect("tempdir");
        let dep_dir = workspace.path().join("node_modules").join("pkg");
        fs::create_dir_all(&dep_dir).expect("create dependency dir");
        fs::write(dep_dir.join("index.js"), "const token = 'dep-hit';\n").expect("write dep file");

        let without_opt_in = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"dep-hit","path":".","timeout_ms":8000,"include_dependencies":false}"#,
            )
            .expect("parse args"),
            true,
        );
        assert!(without_opt_in.success);
        assert!(!without_opt_in.content.contains("dep-hit"));

        let with_opt_in = grep_search(
            workspace.path(),
            &serde_json::from_str::<HashMap<String, serde_json::Value>>(
                r#"{"pattern":"dep-hit","path":".","timeout_ms":8000,"include_dependencies":true}"#,
            )
            .expect("parse args"),
            true,
        );
        assert!(with_opt_in.success);
        assert!(with_opt_in.content.contains("dep-hit"));
    }

    #[test]
    fn semantic_patch_persists_cross_file_move_and_reindexes() {
        let workspace = tempdir().expect("tempdir");
        let db_path = workspace.path().join("symbols.db");
        let store = Arc::new(SymbolStore::new(&db_path).expect("symbol store"));
        let service = Arc::new(
            crate::language_service::LanguageService::new(workspace.path().to_path_buf(), store)
                .expect("language service"),
        );

        let source_path = workspace.path().join("move_source.ts");
        let target_path = workspace.path().join("move_target.ts");
        fs::write(&source_path, "function first() { return 1; }\n").expect("write source");
        fs::write(&target_path, "const before = 0;\nconst after = 1;\n").expect("write target");
        service.index_file("move_source.ts").expect("index source");
        service.index_file("move_target.ts").expect("index target");

        let patch = SemanticPatch {
            id: "persist-cross-file-move".to_string(),
            description: "Move symbol across files".to_string(),
            file_path: "move_source.ts".to_string(),
            operation: PatchOperation::Move {
                target_file: "move_target.ts".to_string(),
                target_position: InsertPosition::AtLine(2),
            },
            target: PatchTarget::Symbol {
                name: "first".to_string(),
                symbol_type: Some(crate::tree_sitter::SymbolType::Function),
            },
            content: None,
            confidence: 1.0,
        };

        let affected_paths = apply_semantic_patch_with_service(workspace.path(), &service, &patch)
            .expect("apply semantic patch");

        assert_eq!(
            affected_paths,
            vec!["move_source.ts".to_string(), "move_target.ts".to_string()]
        );
        assert_eq!(fs::read_to_string(&source_path).expect("read source"), "");
        assert_eq!(
            fs::read_to_string(&target_path).expect("read target"),
            "const before = 0;\nfunction first() { return 1; }\nconst after = 1;\n"
        );
        assert_eq!(
            service
                .get_file_content("move_target.ts")
                .expect("get indexed target"),
            "const before = 0;\nfunction first() { return 1; }\nconst after = 1;\n"
        );
    }

    #[test]
    fn semantic_patch_pre_commit_hook_runs_before_disk_mutation() {
        let workspace = tempdir().expect("tempdir");
        let db_path = workspace.path().join("symbols.db");
        let store = Arc::new(SymbolStore::new(&db_path).expect("symbol store"));
        let service = Arc::new(
            crate::language_service::LanguageService::new(workspace.path().to_path_buf(), store)
                .expect("language service"),
        );

        let file_path = workspace.path().join("replace_target.ts");
        fs::write(&file_path, "function oldName() { return 1; }\n").expect("write target");
        service
            .index_file("replace_target.ts")
            .expect("index target");

        let patch = SemanticPatch {
            id: "pre-commit-before-mutation".to_string(),
            description: "Replace symbol".to_string(),
            file_path: "replace_target.ts".to_string(),
            operation: PatchOperation::Replace,
            target: PatchTarget::Symbol {
                name: "oldName".to_string(),
                symbol_type: Some(crate::tree_sitter::SymbolType::Function),
            },
            content: Some("function newName() { return 2; }\n".to_string()),
            confidence: 1.0,
        };

        let mut observed_disk_content = String::new();
        let writes = apply_semantic_patch_writes_with_service(
            workspace.path(),
            &service,
            &patch,
            |pending_writes| {
                assert_eq!(pending_writes.len(), 1);
                observed_disk_content =
                    fs::read_to_string(&pending_writes[0].abs_path).expect("read pre-commit file");
            },
        )
        .expect("apply semantic patch");

        assert_eq!(writes.len(), 1);
        assert_eq!(observed_disk_content, "function oldName() { return 1; }\n");
        assert_eq!(
            fs::read_to_string(&file_path).expect("read committed file"),
            "function newName() { return 2; }\n\n"
        );
    }

    #[test]
    fn stage_semantic_patch_writes_preserves_originals_until_commit() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("atomic.ts");
        fs::write(&file_path, "const before = 1;\n").expect("write original");

        let staged = stage_semantic_patch_writes(vec![SemanticPatchWrite {
            file_path: "atomic.ts".to_string(),
            abs_path: file_path.clone(),
            original_content: "const before = 1;\n".to_string(),
            new_content: "const after = 2;\n".to_string(),
        }])
        .expect("stage writes");

        assert_eq!(
            fs::read_to_string(&file_path).expect("read original after staging"),
            "const before = 1;\n"
        );
        assert_eq!(
            fs::read_to_string(&staged[0].temp_path).expect("read staged temp"),
            "const after = 2;\n"
        );
    }

    #[test]
    fn collect_semantic_patch_writes_rejects_duplicate_paths() {
        let workspace = tempdir().expect("tempdir");
        let file_path = workspace.path().join("dup.ts");
        fs::write(&file_path, "const x = 1;\n").expect("write file");

        let result = crate::semantic_patch::ApplyResult {
            new_content: "const x = 2;\n".to_string(),
            diff: String::new(),
            file_path: "dup.ts".to_string(),
            original_content: "const x = 1;\n".to_string(),
            additional_changes: vec![crate::semantic_patch::ApplyFileChange {
                new_content: "const x = 3;\n".to_string(),
                diff: String::new(),
                file_path: "./dup.ts".to_string(),
                original_content: "const x = 1;\n".to_string(),
            }],
        };

        let err = collect_semantic_patch_writes(workspace.path(), result)
            .err()
            .expect("duplicate write target should be rejected");
        assert!(err.contains("duplicate write target"));
    }

    #[test]
    fn semantic_patch_rolls_back_first_file_when_second_backup_rename_fails() {
        let workspace = tempdir().expect("tempdir");
        let db_path = workspace.path().join("symbols.db");
        let store = std::sync::Arc::new(
            crate::symbol_index::SymbolStore::new(&db_path).expect("symbol store"),
        );
        let service = std::sync::Arc::new(
            crate::language_service::LanguageService::new(workspace.path().to_path_buf(), store)
                .expect("language service"),
        );

        let src_path = workspace.path().join("src.ts");
        let dst_path = workspace.path().join("dst.ts");
        fs::write(&src_path, "function moved() { return 1; }\n").expect("write src");
        fs::write(&dst_path, "const stay = 0;\n").expect("write dst");
        service.index_file("src.ts").expect("index src");
        service.index_file("dst.ts").expect("index dst");

        let patch = crate::semantic_patch::SemanticPatch {
            id: "rollback-backup-fail".to_string(),
            description: "Move across files with second backup rename failing".to_string(),
            file_path: "src.ts".to_string(),
            operation: crate::semantic_patch::PatchOperation::Move {
                target_file: "dst.ts".to_string(),
                target_position: crate::semantic_patch::InsertPosition::AtLine(1),
            },
            target: crate::semantic_patch::PatchTarget::Symbol {
                name: "moved".to_string(),
                symbol_type: Some(crate::tree_sitter::SymbolType::Function),
            },
            content: None,
            confidence: 1.0,
        };

        // Remove dst.ts in before_commit so file 1 commits and file 2 fails backup rename.
        let dst_for_hook = dst_path.clone();
        let err = apply_semantic_patch_writes_with_service(
            workspace.path(),
            &service,
            &patch,
            move |_writes| {
                fs::remove_file(&dst_for_hook).expect("remove dst to force backup rename failure");
            },
        )
        .err()
        .expect("backup rename failure should return error");
        assert!(err.contains("Failed to backup dst.ts"));

        // File 1 must be rolled back to its original content!
        assert_eq!(
            fs::read_to_string(&src_path).expect("read rolled back src"),
            "function moved() { return 1; }\n"
        );
    }

    #[test]
    fn copy_file_rejects_copying_directory_into_subdirectory() {
        let workspace = tempdir().expect("tempdir");
        fs::create_dir_all(workspace.path().join("dir/nested")).expect("create dir");
        fs::write(workspace.path().join("dir/file.txt"), "hello").expect("write file");

        let args = serde_json::from_str::<HashMap<String, serde_json::Value>>(
            r#"{"source":"dir","destination":"dir/nested/copy"}"#,
        )
        .expect("parse args");
        let res = copy_file(workspace.path(), &args);
        assert!(!res.success, "copying directory into itself must fail");
        assert!(!workspace.path().join("dir/nested/copy").exists());
    }

    #[test]
    fn grep_search_works_when_workspace_has_vendor_ancestor() {
        let outer = tempdir().expect("tempdir");
        let workspace = outer.path().join("vendor").join("my_project");
        fs::create_dir_all(workspace.join("src")).expect("create workspace under vendor");
        fs::write(workspace.join("src/lib.rs"), "pub fn needle_here() {}\n").expect("write file");

        let args = serde_json::from_str::<HashMap<String, serde_json::Value>>(
            r#"{"pattern":"needle_here","path":".","include_dependencies":false}"#,
        )
        .expect("parse args");
        let res = grep_search(&workspace, &args, true);
        assert!(res.success);
        assert!(
            res.content.contains("needle_here"),
            "workspace under /vendor/ ancestor must not be skipped: {}",
            res.content
        );
    }

    #[test]
    fn find_files_glob_escapes_bracketed_workspace_and_rejects_rooted_patterns() {
        let outer = tempdir().expect("tempdir");
        let workspace = outer.path().join("ws[1]");
        fs::create_dir_all(workspace.join("src")).expect("create bracketed workspace");
        fs::write(workspace.join("src/app.ts"), "export {};\n").expect("write file");

        let ok_args = serde_json::from_str::<HashMap<String, serde_json::Value>>(
            r#"{"pattern":"**/*.ts"}"#,
        )
        .expect("parse args");
        let res = find_files_glob(&workspace, &ok_args);
        assert!(res.success);
        assert!(
            res.content.contains("app.ts"),
            "glob should match inside bracketed workspace path: {}",
            res.content
        );

        let rooted_args = serde_json::from_str::<HashMap<String, serde_json::Value>>(
            r#"{"pattern":"/etc/*"}"#,
        )
        .expect("parse args");
        assert!(!find_files_glob(&workspace, &rooted_args).success);

        let drive_args = serde_json::from_str::<HashMap<String, serde_json::Value>>(
            r#"{"pattern":"C:\\Windows\\*"}"#,
        )
        .expect("parse args");
        assert!(!find_files_glob(&workspace, &drive_args).success);
    }

    #[test]
    fn get_workspace_structure_accepts_max_depth_and_include_hidden() {
        let workspace = tempdir().expect("tempdir");
        fs::create_dir_all(workspace.path().join("a/b/c")).expect("create nested dirs");
        fs::write(workspace.path().join(".env.example"), "KEY=1\n").expect("write hidden file");
        fs::write(workspace.path().join("a/b/c/deep.txt"), "deep").expect("write deep file");

        let shallow_hidden = serde_json::from_str::<HashMap<String, serde_json::Value>>(
            r#"{"path":".","max_depth":1,"include_hidden":true}"#,
        )
        .expect("parse args");
        let res = get_workspace_structure(workspace.path(), &shallow_hidden);
        assert!(res.success);
        assert!(res.content.contains(".env.example"));
        assert!(!res.content.contains("deep.txt"));
    }

    // ---- Track J: byte-based truncation for large single-line content ----------

    #[test]
    fn byte_budgets_pin_hard_and_discovery_gates() {
        // Hard gate: at most 48 KiB for any tool result; discovery tools get
        // the tighter 24 KiB shortlist budget.
        assert_eq!(MAX_TOOL_RESULT_BYTES, 48 * 1024);
        assert_eq!(MAX_DISCOVERY_RESULT_BYTES, 24 * 1024);
        for tool in ["symbol_search", "symbol_outline", "semantic_anchor_search"] {
            assert_eq!(tool_result_byte_budget(tool), MAX_DISCOVERY_RESULT_BYTES);
        }
        for tool in ["read_file", "grep_search", "symbol_references", "fast_context"] {
            assert_eq!(tool_result_byte_budget(tool), MAX_TOOL_RESULT_BYTES);
        }
    }

    #[test]
    fn truncate_large_content_to_bounds_output_near_the_given_budget() {
        let huge: String = "x".repeat(MAX_TOOL_RESULT_BYTES * 2);
        let result = truncate_large_content_to(&huge, MAX_DISCOVERY_RESULT_BYTES);
        assert!(
            result.len() < MAX_DISCOVERY_RESULT_BYTES + 512,
            "discovery-budget truncation produced {} bytes (budget {})",
            result.len(),
            MAX_DISCOVERY_RESULT_BYTES
        );
        assert!(result.contains("[TRUNCATED:"));
        // Content within the budget passes through untouched.
        let small = "y".repeat(MAX_DISCOVERY_RESULT_BYTES / 2);
        assert_eq!(truncate_large_content_to(&small, MAX_DISCOVERY_RESULT_BYTES), small);
    }

    #[test]
    fn json_truncation_preserves_contract_fields_and_valid_syntax() {
        let payload = serde_json::json!({
            "schema_version": 2,
            "id": "stable-symbol-id",
            "next_cursor": "opaque-page-token",
            "results": (0..2_000)
                .map(|index| serde_json::json!({
                    "id": format!("symbol-{index}"),
                    "content": "x".repeat(256),
                }))
                .collect::<Vec<_>>(),
        });
        let raw = serde_json::to_string(&payload).expect("serialize oversized payload");
        let truncated = truncate_large_content_to(&raw, MAX_DISCOVERY_RESULT_BYTES);
        let parsed: serde_json::Value =
            serde_json::from_str(&truncated).expect("truncated response stays valid JSON");

        assert!(truncated.len() <= MAX_DISCOVERY_RESULT_BYTES);
        assert_eq!(parsed["schema_version"], 2);
        assert_eq!(parsed["id"], "stable-symbol-id");
        assert_eq!(parsed["next_cursor"], "opaque-page-token");
        assert_eq!(parsed["_meta"]["truncation"]["truncated"], true);
        assert!(!parsed["results"].as_array().expect("results array").is_empty());
    }

    #[test]
    fn discovery_tools_get_the_24k_budget_via_to_tool_content_truncated_for_tool() {
        // A payload between the two budgets: kept whole under the hard gate,
        // truncated under the discovery budget.
        let payload = "z".repeat((MAX_DISCOVERY_RESULT_BYTES + MAX_TOOL_RESULT_BYTES) / 2);
        let result = ToolResult::ok(payload.clone());

        let hard = result.to_tool_content_truncated_for_tool("read_file");
        assert_eq!(hard, payload, "non-discovery tools keep the 48 KiB gate");

        for tool in ["symbol_search", "symbol_outline", "semantic_anchor_search"] {
            let discovery = result.to_tool_content_truncated_for_tool(tool);
            assert!(
                discovery.len() < MAX_DISCOVERY_RESULT_BYTES + 512,
                "{tool}: {} bytes exceeds the discovery budget",
                discovery.len()
            );
            assert!(discovery.contains("[TRUNCATED:"), "{tool}: banner missing");
        }
    }

    #[test]
    fn truncate_large_content_returns_small_content_unchanged() {
        let content = "hello world\nshort content\n";
        assert_eq!(truncate_large_content(content), content);
    }

    #[test]
    fn truncate_large_content_truncates_by_lines_when_many_lines() {
        // Generate 3000 lines, each short.
        let content: String = (0..3000).map(|i| format!("line {i}\n")).collect();
        let result = truncate_large_content(&content);
        assert!(
            result.contains("[TRUNCATED:"),
            "should contain truncation marker"
        );
        assert!(
            result.contains("showing first 100 and last 50 lines"),
            "should report line-based truncation"
        );
        // The result should be much smaller than the original.
        assert!(result.len() < content.len());
    }

    #[test]
    fn truncate_large_content_truncates_huge_single_line_by_bytes() {
        // A single line that exceeds MAX_TOOL_RESULT_BYTES.
        // This is the regression case: previously returned as-is.
        let huge: String = "x".repeat(MAX_TOOL_RESULT_BYTES * 2);
        assert_eq!(huge.lines().count(), 1); // single line
        let result = truncate_large_content(&huge);
        assert!(
            result.contains("[TRUNCATED:"),
            "single-line oversized content must be truncated, got {} bytes",
            result.len()
        );
        assert!(
            result.contains("showing first") && result.contains("and last"),
            "should report head/tail byte truncation"
        );
        // The result must be smaller than the original.
        assert!(
            result.len() < huge.len(),
            "truncated result ({}) must be smaller than input ({})",
            result.len(),
            huge.len()
        );
        // The result should be roughly within the byte budget (plus message overhead).
        assert!(
            result.len() < MAX_TOOL_RESULT_BYTES + 512,
            "truncated result ({}) should be near the byte budget ({})",
            result.len(),
            MAX_TOOL_RESULT_BYTES
        );
    }

    #[test]
    fn truncate_large_content_byte_truncation_preserves_head_and_tail() {
        // Content where head and tail have distinct markers.
        let head_marker = "HEAD_MARKER_HEAD_MARKER_HEAD_MARKER";
        let tail_marker = "TAIL_MARKER_TAIL_MARKER_TAIL_MARKER";
        let padding = "p".repeat(MAX_TOOL_RESULT_BYTES);
        let huge = format!("{}{}{}", head_marker, padding, tail_marker);
        let result = truncate_large_content(&huge);
        assert!(
            result.contains("HEAD_MARKER"),
            "head bytes should be preserved in truncation"
        );
        assert!(
            result.contains("TAIL_MARKER"),
            "tail bytes should be preserved in truncation"
        );
    }

    #[test]
    fn truncate_large_content_many_long_lines_stays_within_byte_budget() {
        // Enough lines for line-based truncation, but each line is so long
        // that keeping HEAD_LINES + TAIL_LINES would blow the byte budget.
        // The result must fall back to byte truncation and stay bounded.
        let long_line = "z".repeat(1024);
        let content: String = (0..400).map(|_| format!("{long_line}\n")).collect();
        assert!(content.len() > MAX_TOOL_RESULT_BYTES * 2);
        let result = truncate_large_content(&content);
        assert!(
            result.contains("[TRUNCATED:"),
            "oversized content must be truncated"
        );
        assert!(
            result.len() < MAX_TOOL_RESULT_BYTES + 512,
            "truncated result ({}) must stay near the byte budget ({})",
            result.len(),
            MAX_TOOL_RESULT_BYTES
        );
    }

    #[test]
    fn truncate_large_content_few_lines_over_byte_limit_truncates() {
        // A few very long lines that together exceed the byte limit
        // but are fewer than HEAD_LINES + TAIL_LINES.
        let long_line = "y".repeat(MAX_TOOL_RESULT_BYTES / 3 + 100);
        let content = format!("{}\n{}\n{}\n", long_line, long_line, long_line);
        // 3 lines, but well over the byte limit.
        assert!(content.len() > MAX_TOOL_RESULT_BYTES);
        assert_eq!(content.lines().count(), 3);
        let result = truncate_large_content(&content);
        assert!(
            result.contains("[TRUNCATED:"),
            "few-line oversized content must be truncated"
        );
        assert!(
            result.len() < content.len(),
            "truncated result must be smaller than input"
        );
    }
}

/// Truncate large content per RFC-LARGE-TOOL-RESULTS.md
/// Shows first 100 lines + last 50 lines with truncation message.
///
/// Delegates to [`truncate_large_content_to`] with the hard
/// `MAX_TOOL_RESULT_BYTES` budget.
pub fn truncate_large_content(content: &str) -> String {
    truncate_large_content_to(content, MAX_TOOL_RESULT_BYTES)
}

/// Generalized truncation with a caller-chosen byte budget.
///
/// When content exceeds either the byte or line limit, it is truncated.
/// JSON payloads are reduced structurally first so tool consumers always get
/// valid JSON with stable scalar identifiers and explicit truncation metadata.
/// Non-JSON content keeps the human-readable head/tail behavior.
pub fn truncate_large_content_to(content: &str, max_bytes: usize) -> String {
    let bytes = content.len();
    let line_count = content.lines().count();

    // Check if truncation is needed (either limit exceeded triggers truncation)
    if bytes <= max_bytes && line_count <= MAX_TOOL_RESULT_LINES {
        return content.to_string();
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(content) {
        return truncate_json_value(value, bytes, line_count, max_bytes);
    }

    // When there are enough lines, use line-based head + tail truncation —
    // but only when the kept lines actually fit the byte budget. Long lines
    // would otherwise leave the "truncated" result far over the limit.
    if line_count > HEAD_LINES + TAIL_LINES {
        let lines: Vec<&str> = content.lines().collect();
        let head: String = lines[..HEAD_LINES].join("\n");
        let tail: String = lines[line_count - TAIL_LINES..].join("\n");

        if head.len() + tail.len() <= max_bytes {
            return format!(
                "{}\n\n[TRUNCATED: {} bytes, {} lines - showing first {} and last {} lines]\nResult was too large. Use more specific tool parameters to get targeted results.\n\n{}",
                head, bytes, line_count, HEAD_LINES, TAIL_LINES, tail
            );
        }
    }

    // Content exceeds the byte limit and line-based truncation cannot bound it
    // (single huge line, minified JS, or oversized head/tail lines). Truncate
    // by bytes. Use roughly half the byte budget for head and half for tail,
    // reserving space for the truncation message.
    let half = max_bytes / 2;
    // Take head bytes, walking forward to a char boundary.
    let head_end = {
        let mut end = half;
        while end < bytes && !content.is_char_boundary(end) {
            end += 1;
        }
        end
    };
    let head_bytes = &content[..head_end];
    // Take tail bytes, walking back to a char boundary from the end.
    let tail_start = if bytes > half {
        let mut start = bytes - half;
        while start < bytes && !content.is_char_boundary(start) {
            start += 1;
        }
        start
    } else {
        bytes
    };
    let tail_bytes = if tail_start < bytes {
        &content[tail_start..]
    } else {
        ""
    };

    format!(
        "{}\n\n[TRUNCATED: {} bytes, {} lines - showing first {} and last {} bytes]\nResult was too large. Use more specific tool parameters to get targeted results.\n\n{}",
        head_bytes, bytes, line_count, head_bytes.len(), tail_bytes.len(), tail_bytes
    )
}

fn truncate_json_value(
    mut value: serde_json::Value,
    original_bytes: usize,
    original_lines: usize,
    max_bytes: usize,
) -> String {
    let truncation = serde_json::json!({
        "truncated": true,
        "original_bytes": original_bytes,
        "original_lines": original_lines,
        "guidance": "Highest-ranked items and stable identifiers were preserved. Narrow the request or continue with its cursor when available."
    });

    match &mut value {
        serde_json::Value::Object(root) => {
            let meta = root
                .entry("_meta")
                .or_insert_with(|| serde_json::json!({}));
            if !meta.is_object() {
                *meta = serde_json::json!({ "original_meta": meta.take() });
            }
            if let Some(meta) = meta.as_object_mut() {
                meta.insert("truncation".to_string(), truncation);
            }
        }
        _ => {
            value = serde_json::json!({
                "data": value,
                "_meta": { "truncation": truncation }
            });
        }
    }

    let mut rendered = serde_json::to_string(&value).expect("JSON value must serialize");
    while rendered.len() > max_bytes && shrink_largest_json_value(&mut value, None) {
        rendered = serde_json::to_string(&value).expect("JSON value must serialize");
    }

    if rendered.len() <= max_bytes {
        return rendered;
    }

    // Pathological objects can contain thousands of scalar keys without a
    // reducible collection. Keep the contract valid and retain the scalar
    // fields clients use to identify and continue a response.
    let mut compact = serde_json::Map::new();
    if let Some(root) = value.as_object() {
        for key in [
            "schema_version",
            "status",
            "id",
            "next_cursor",
            "cursor",
            "path",
            "range",
            "_meta",
        ] {
            if let Some(item) = root.get(key) {
                compact.insert(key.to_string(), item.clone());
            }
        }
    }
    serde_json::to_string(&serde_json::Value::Object(compact))
        .expect("compact JSON value must serialize")
}

fn shrink_largest_json_value(value: &mut serde_json::Value, key: Option<&str>) -> bool {
    match value {
        serde_json::Value::Array(items) => {
            let nested_weight = items
                .iter()
                .map(|item| json_reducible_weight(item, None))
                .max()
                .unwrap_or(0);
            let own_weight = if items.len() > 1 {
                serde_json::to_vec(items).map_or(0, |bytes| bytes.len())
            } else {
                0
            };
            if own_weight >= nested_weight && own_weight > 0 {
                items.truncate(items.len().div_ceil(2));
                return true;
            }
            shrink_heaviest_child(items.iter_mut().map(|item| (item, None)))
        }
        serde_json::Value::Object(map) => shrink_heaviest_child(
            map.iter_mut()
                .map(|(child_key, child)| (child, Some(child_key.as_str()))),
        ),
        serde_json::Value::String(text) if !is_stable_json_key(key) && text.len() > 256 => {
            *text = truncate_json_string(text, text.len().div_ceil(2));
            true
        }
        _ => false,
    }
}

fn shrink_heaviest_child<'a>(
    children: impl Iterator<Item = (&'a mut serde_json::Value, Option<&'a str>)>,
) -> bool {
    let mut children = children.collect::<Vec<_>>();
    let Some((index, _)) = children
        .iter()
        .enumerate()
        .map(|(index, (child, key))| (index, json_reducible_weight(child, *key)))
        .filter(|(_, weight)| *weight > 0)
        .max_by_key(|(_, weight)| *weight)
    else {
        return false;
    };
    let (child, key) = &mut children[index];
    shrink_largest_json_value(child, *key)
}

fn json_reducible_weight(value: &serde_json::Value, key: Option<&str>) -> usize {
    match value {
        serde_json::Value::Array(items) => {
            let own = if items.len() > 1 {
                serde_json::to_vec(items).map_or(0, |bytes| bytes.len())
            } else {
                0
            };
            own.max(
                items
                    .iter()
                    .map(|item| json_reducible_weight(item, None))
                    .max()
                    .unwrap_or(0),
            )
        }
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(child_key, child)| json_reducible_weight(child, Some(child_key)))
            .max()
            .unwrap_or(0),
        serde_json::Value::String(text) if !is_stable_json_key(key) && text.len() > 256 => {
            text.len()
        }
        _ => 0,
    }
}

fn is_stable_json_key(key: Option<&str>) -> bool {
    matches!(
        key,
        Some(
            "id" | "symbol_id"
                | "source_symbol_id"
                | "target_symbol_id"
                | "cursor"
                | "next_cursor"
                | "path"
                | "file_path"
                | "name"
                | "qualified_name"
        )
    )
}

fn truncate_json_string(text: &str, target_bytes: usize) -> String {
    const MARKER: &str = "...[truncated]...";
    let side_budget = target_bytes.saturating_sub(MARKER.len()) / 2;
    let mut head_end = side_budget.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(side_budget);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!("{}{}{}", &text[..head_end], MARKER, &text[tail_start..])
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Args {
    Map(HashMap<String, serde_json::Value>),
    Null,
}

fn get_str_arg(args: &HashMap<String, serde_json::Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    None
}

/// Load project settings and create a GitignoreFilter if needed
/// Returns None if gitignore filtering should not be applied
fn create_gitignore_filter(workspace_root: &Path) -> Option<GitignoreFilter> {
    let settings = project_settings::load_project_settings_or_default(workspace_root);

    // If allow_gitignored_files is true, don't create a filter (allow all files)
    if settings.allow_gitignored_files {
        return None;
    }

    // Create filter to respect .gitignore
    Some(GitignoreFilter::new(workspace_root))
}

// Editor state for IDE-specific tools
#[derive(Clone)]
pub struct EditorState {
    pub active_file: Option<String>,
    pub open_files: Vec<String>,
    pub active_tab_index: usize,
    pub cursor_line: Option<usize>,
    pub cursor_column: Option<usize>,
    pub selection_start_line: Option<usize>,
    pub selection_end_line: Option<usize>,
}

/// Every built-in tool Blade runs itself for a model: the names
/// `execute_tool_with_editor` dispatches, plus `run_command`, which `ai_workflow`
/// runs. A cloud tool catalog offers only these besides zcoderd's own tools, so
/// a tool missing here is never offered to cloud models.
pub const CLIENT_TOOL_NAMES: &[&str] = &[
    "read_file",
    "write_file",
    "write_file_validated",
    "create_file",
    "write_to_file",
    "edit_file",
    "grep_search",
    "rg",
    "codebase_search",
    "list_directory",
    "list_dir",
    "get_editor_state",
    "fast_context",
    "symbol_search",
    "semantic_anchor_search",
    "symbol_resolve",
    "symbol_related",
    "symbol_references",
    "edit_impact",
    "symbol_graph",
    "symbol_trace",
    "symbol_path",
    "symbol_query",
    "symbol_architecture",
    "symbol_schema",
    "symbol_outline",
    "read_file_range",
    "list_skills",
    "load_skill",
    "apply_edit",
    "apply_patch",
    "apply_patch_validated",
    "replace_file_content",
    "multi_replace_file_content",
    "get_workspace_structure",
    "get_project_index_overview",
    "get_project_index_chunk",
    "read_many_files",
    "batch",
    "codebase_investigator",
    "command_session",
    "find_files",
    "find_files_glob",
    "glob",
    "create_directory",
    "delete_file",
    "move_file",
    "copy_file",
    "get_file_info",
    "open_file",
    "goto_line",
    "get_selection",
    "replace_selection",
    "insert_at_cursor",
    "run_command",
];

pub fn execute_tool(workspace_root: &Path, tool_name: &str, raw_args: &str) -> ToolResult {
    execute_tool_with_editor::<tauri::Wry>(workspace_root, tool_name, raw_args, None, None)
}

/// Models spell Ctrl-C several ways, and JSON has no `\x` escape — so `"\x03"`
/// and sometimes a literal backslash-u-0003 arrive as TEXT (observed with deepseek-v4-pro,
/// which sent backslash-x-0-3 and the PTY received four harmless characters).
/// Normalize the common interrupt spellings to the real ETX byte so Ctrl-C fires.
fn normalize_session_input(input: &str) -> &str {
    match input {
        "\\x03" | "\\u0003" | "^C" => "\u{0003}",
        other => other,
    }
}

/// Poll / write-stdin / kill a background command started by
/// `run_command(background:true)`. Non-gated inline tool: the underlying command
/// was already approved when it started. Reuses the `TerminalManager` background
/// registry and its write/kill primitives; blocks at most `wait_ms` (clamped to
/// stay under the 45s inline-tool ceiling).
fn command_session_tool<R: tauri::Runtime>(
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    use crate::terminal::{BgStatus, TerminalManager, BG_POLL_MAX_WAIT_MS};
    use tauri::Manager;

    let handle = match app_handle {
        Some(h) => h,
        None => {
            return ToolResult::err("command_session is unavailable in this context".to_string())
        }
    };

    let session_id = match args.get("session_id").and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => {
            return ToolResult::err("command_session requires a non-empty 'session_id'".to_string())
        }
    };
    let input = normalize_session_input(args.get("input").and_then(|v| v.as_str()).unwrap_or(""));
    let kill = args.get("kill").and_then(|v| v.as_bool()).unwrap_or(false);
    let wait_ms = args
        .get("wait_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(3000)
        .clamp(250, BG_POLL_MAX_WAIT_MS);

    let tm = handle.state::<TerminalManager>();

    // Existence check WITHOUT draining output.
    let (mut status, started_secs) = match tm.bg_peek(&session_id) {
        Some(v) => v,
        None => {
            return ToolResult::err(format!(
                "Unknown session id \"{session_id}\". No background command is registered under that id."
            ))
        }
    };

    // Apply the requested action before polling for its effect.
    if kill {
        if let Err(e) = tm.bg_kill(&session_id) {
            return ToolResult::err(format!("Failed to kill session \"{session_id}\": {e}"));
        }
    } else if !input.is_empty() {
        match tm.bg_write(&session_id, input) {
            Ok(()) => {
                // Give the process a moment to react before we start reading.
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => {
                // A write failure usually just means the process already exited and
                // its stdin is gone (e.g. a Ctrl-C that ended it). Fall through to
                // poll and report the exit + final tail rather than a confusing
                // error; only surface the error if the process is genuinely alive.
                if matches!(tm.bg_peek(&session_id), Some((BgStatus::Running, _))) {
                    return ToolResult::err(format!(
                        "Failed to write to session \"{session_id}\": {e}"
                    ));
                }
            }
        }
    }

    // Poll until we have new output, the process exits, or we hit the deadline.
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut collected = String::new();
    while let Some((delta, new_status)) = tm.bg_poll(&session_id) {
        if !delta.is_empty() {
            collected.push_str(&delta);
        }
        status = new_status;
        let done = matches!(status, BgStatus::Exited(_));
        if !collected.is_empty() || done || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let mut body = format!("Wall time: {started_secs} seconds\n");
    match status {
        BgStatus::Running => {
            body.push_str(&format!("Process running with session ID {session_id}\n"));
        }
        BgStatus::Exited(code) => {
            body.push_str(&format!("Process exited with code {code}\n"));
        }
    }
    body.push_str("Output:\n");
    if collected.is_empty() {
        body.push_str("(no new output)\n");
    } else {
        body.push_str(&crate::commands::tools::strip_ansi_codes(&collected));
    }
    ToolResult::ok(body)
}

pub fn execute_tool_with_editor<R: tauri::Runtime>(
    workspace_root: &Path,
    tool_name: &str,
    raw_args: &str,
    editor_state: Option<&EditorState>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    if crate::index_policy::requires_index(tool_name)
        && !crate::index_policy::enabled(workspace_root).unwrap_or(false)
    {
        return ToolResult::err(crate::index_policy::DISABLED);
    }

    // Claude models sometimes prefix arguments with {} - strip it
    // But don't strip if the entire string is just "{}"
    let sanitized_args = if raw_args.starts_with("{}") && raw_args.len() > 2 {
        &raw_args[2..]
    } else {
        raw_args
    };

    let args: HashMap<String, serde_json::Value> =
        match serde_json::from_str::<Args>(sanitized_args) {
            Ok(Args::Map(m)) => m,
            Ok(Args::Null) => HashMap::new(),
            Err(e) => {
                eprintln!(
                    "[TOOL PARSE ERROR] tool={}, arg_bytes={}, err={}",
                    tool_name,
                    sanitized_args.len(),
                    e
                );
                return ToolResult::err(format!("invalid tool args json: {e}"));
            }
        };

    let mut arg_keys: Vec<&str> = args.keys().map(String::as_str).collect();
    arg_keys.sort_unstable();
    eprintln!(
        "[TOOL PARSE] tool={}, arg_bytes={}, keys={:?}",
        tool_name,
        sanitized_args.len(),
        arg_keys
    );

    let grep_timeout_enforced = app_handle
        .map(|handle| {
            use tauri::Manager;
            handle
                .state::<crate::app_state::AppState>()
                .feature_flags
                .grep_timeout_enforced()
        })
        .unwrap_or(false);

    match tool_name {
        // Legacy tools (kept for compatibility)
        "read_file" => read_file_with_app(workspace_root, &args, app_handle),
        "write_file" | "write_file_validated" | "create_file" | "write_to_file" => {
            write_file(workspace_root, &args, app_handle)
        }
        "edit_file" => edit_file(workspace_root, &args, app_handle),
        "grep_search" | "rg" => grep_search(workspace_root, &args, grep_timeout_enforced),
        "codebase_search" => codebase_search(workspace_root, &args),
        "list_directory" | "list_dir" => list_directory(workspace_root, &args),

        // Phase 1 IDE-specific tools
        "get_editor_state" => get_editor_state(editor_state),
        "fast_context" => fast_context_tool(
            workspace_root,
            &args,
            editor_state,
            language_service_from_app_handle(app_handle).ok(),
        ),
        "symbol_search" => symbol_search_tool(workspace_root, &args, app_handle),
        "semantic_anchor_search" => semantic_anchor_search_tool(workspace_root, &args, app_handle),
        "symbol_resolve" => symbol_resolve_tool(workspace_root, &args, app_handle),
        "symbol_related" => symbol_related_tool(workspace_root, &args, app_handle),
        "symbol_references" => symbol_references_tool(workspace_root, &args, app_handle),
        "edit_impact" => edit_impact_tool(workspace_root, &args, app_handle),
        "symbol_graph" => symbol_graph_tool(workspace_root, &args, app_handle),
        "symbol_trace" => symbol_trace_tool(workspace_root, &args, app_handle),
        "symbol_path" => symbol_path_tool(workspace_root, &args, app_handle),
        "symbol_query" => symbol_query_tool(workspace_root, &args, app_handle),
        "symbol_architecture" => symbol_architecture_tool(workspace_root, &args, app_handle),
        "symbol_schema" => symbol_schema_tool(&args, app_handle),
        "symbol_outline" => symbol_outline_tool(workspace_root, &args, app_handle),
        "read_file_range" => read_file_range(workspace_root, &args),
        "list_skills" => list_skills_tool(workspace_root, &args),
        "load_skill" => load_skill_tool(workspace_root, &args),
        "apply_edit"
        | "apply_patch"
        | "apply_patch_validated"
        | "replace_file_content"
        | "multi_replace_file_content" => {
            apply_edit_tool(workspace_root, &args, app_handle)
        }
        "get_workspace_structure" => get_workspace_structure(workspace_root, &args),
        "get_project_index_overview" => get_project_index_overview(workspace_root, &args, app_handle),
        "get_project_index_chunk" => get_project_index_chunk(workspace_root, &args),
        "read_many_files" => read_many_files(workspace_root, &args),
        "batch" => batch(workspace_root, &args, editor_state, app_handle),
        "codebase_investigator" => codebase_investigator(workspace_root, &args, app_handle),
        "command_session" => command_session_tool(&args, app_handle),

        // New file system tools
        "find_files" => find_files(workspace_root, &args),
        "find_files_glob" | "glob" => find_files_glob(workspace_root, &args),
        "create_directory" => create_directory(workspace_root, &args),
        "delete_file" => delete_file(workspace_root, &args),
        "move_file" => move_file(workspace_root, &args),
        "copy_file" => copy_file(workspace_root, &args),
        "get_file_info" => get_file_info(workspace_root, &args),

        // New editor interaction tools
        "open_file" => open_file(&args),
        "goto_line" => goto_line(&args),
        "get_selection" => get_selection(editor_state),
        "replace_selection" => replace_selection(&args),
        "insert_at_cursor" => insert_at_cursor(&args),

        // Server-side tools (handled by zcoderd, not zblade)
        "ask_followup_question" | "attempt_completion" | "new_task" | "generate_image" | "todo_write" => {
            ToolResult::err(format!(
                "Tool '{}' is a server-side tool that should be handled by zcoderd, not zblade. \
                This error indicates a protocol issue - zblade should not receive execution requests for server-side tools.",
                tool_name
            ))
        }

        _ => ToolResult::err(format!("unknown tool: {tool_name}")),
    }
}

const MAX_SYMLINK_DEPTH: usize = 40;

enum OwnedPathComponent {
    Prefix(std::ffi::OsString),
    RootDir,
    CurDir,
    ParentDir,
    Normal(std::ffi::OsString),
}

fn push_path_components_front(
    queue: &mut std::collections::VecDeque<OwnedPathComponent>,
    path: &Path,
) {
    use std::path::Component;

    let mut parts = Vec::new();
    for component in path.components() {
        let owned = match component {
            Component::Prefix(p) => OwnedPathComponent::Prefix(p.as_os_str().to_os_string()),
            Component::RootDir => OwnedPathComponent::RootDir,
            Component::CurDir => OwnedPathComponent::CurDir,
            Component::ParentDir => OwnedPathComponent::ParentDir,
            Component::Normal(s) => OwnedPathComponent::Normal(s.to_os_string()),
        };
        parts.push(owned);
    }
    for part in parts.into_iter().rev() {
        queue.push_front(part);
    }
}

/// Resolve an absolute candidate path component-by-component, following both
/// existing and dangling symlinks so no symlink (intermediate, final, or
/// dangling) can disguise a target outside the workspace.
fn resolve_candidate_following_symlinks(candidate: &Path) -> Result<PathBuf, String> {
    use std::collections::VecDeque;
    use std::path::Component;

    let mut remaining = VecDeque::new();
    push_path_components_front(&mut remaining, candidate);

    let mut current = PathBuf::new();
    let mut symlink_hops = 0usize;

    while let Some(component) = remaining.pop_front() {
        match component {
            OwnedPathComponent::Prefix(prefix) => {
                current.push(prefix);
            }
            OwnedPathComponent::RootDir => {
                current.push(Component::RootDir.as_os_str());
            }
            OwnedPathComponent::CurDir => {}
            OwnedPathComponent::ParentDir => {
                current.pop();
            }
            OwnedPathComponent::Normal(part) => {
                let next = current.join(&part);
                match fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        symlink_hops += 1;
                        if symlink_hops > MAX_SYMLINK_DEPTH {
                            return Err(format!(
                                "too many levels of symbolic links while resolving {}",
                                candidate.display()
                            ));
                        }
                        let link_target = fs::read_link(&next).map_err(|e| {
                            format!("cannot read symlink {}: {}", next.display(), e)
                        })?;
                        if link_target.is_absolute() {
                            current.clear();
                        } else if link_target.has_root() {
                            let prefix = current.components().find_map(|c| match c {
                                Component::Prefix(p) => Some(p.as_os_str().to_os_string()),
                                _ => None,
                            });
                            current.clear();
                            if let Some(p) = prefix {
                                current.push(p);
                            }
                        }
                        push_path_components_front(&mut remaining, &link_target);
                    }
                    Ok(_) => {
                        current = next;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        current = next;
                    }
                    Err(err) => {
                        return Err(format!("cannot inspect path {}: {}", next.display(), err));
                    }
                }
            }
        }
    }

    // Canonicalize the deepest existing ancestor (or `current` itself if it exists)
    // so platform-specific representations (e.g. Windows verbatim prefixes or macOS
    // case normalization) match `fs::canonicalize(workspace_root)`.
    let mut existing = current.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent;
    }

    if existing.exists() {
        let mut canonical = fs::canonicalize(existing)
            .map_err(|e| format!("cannot canonicalize {}: {}", existing.display(), e))?;
        for part in tail.into_iter().rev() {
            canonical.push(part);
        }
        Ok(canonical)
    } else {
        Ok(current)
    }
}

/// Resolve a path (potentially relative) to a canonicalized absolute path under
/// the workspace. Resolves `.`, `..`, and all symlinks (including dangling
/// symlinks), and rejects any target outside the workspace.
/// Does NOT require the target path to exist (suitable for write operations).
pub(crate) fn resolve_path_in_workspace(
    workspace_root: &Path,
    path: &Path,
) -> Result<PathBuf, String> {
    let ws = fs::canonicalize(workspace_root)
        .map_err(|e| format!("cannot canonicalize workspace: {}", e))?;

    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ws.join(path)
    };

    let resolved = resolve_candidate_following_symlinks(&candidate)?;

    if !resolved.starts_with(&ws) {
        return Err(format!(
            "path is outside workspace (workspace: {}, resolved: {})",
            ws.display(),
            resolved.display()
        ));
    }

    Ok(resolved)
}

/// Resolve a workspace path for entry-level operations (like delete or rename)
/// where an in-workspace symlink should operate on the link itself rather than
/// its target, while still rejecting any symlink whose target escapes the
/// workspace.
pub(crate) fn resolve_link_entry_in_workspace(
    workspace_root: &Path,
    path: &Path,
) -> Result<PathBuf, String> {
    let ws = fs::canonicalize(workspace_root)
        .map_err(|e| format!("cannot canonicalize workspace: {}", e))?;
    let resolved_target = resolve_path_in_workspace(workspace_root, path)?;

    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ws.join(path)
    };

    if let Some(std::path::Component::Normal(file_name)) = candidate.components().next_back() {
        if let Some(parent) = candidate.parent() {
            let resolved_parent = resolve_path_in_workspace(workspace_root, parent)?;
            let entry_path = resolved_parent.join(file_name);
            if entry_path.starts_with(&ws) {
                return Ok(entry_path);
            }
        }
    }

    Ok(resolved_target)
}

/// Validate an existing path under the workspace, resolving symlinks and
/// rejecting any target that falls outside the workspace.
/// Use `resolve_path_in_workspace` for paths that may not exist yet.
pub(crate) fn validate_path_under_workspace(
    workspace_root: &Path,
    path: &Path,
) -> Result<PathBuf, String> {
    let resolved = resolve_path_in_workspace(workspace_root, path)?;

    if !resolved.exists() {
        return Err(format!("path does not exist: {}", resolved.display()));
    }

    Ok(resolved)
}

fn validate_read_path(workspace_root: &Path, path: &Path) -> Result<PathBuf, String> {
    match validate_path_under_workspace(workspace_root, path) {
        Ok(path) => Ok(path),
        Err(workspace_error) => {
            let skill_directories =
                crate::agent_skills::authorized_skill_directories(workspace_root);
            validate_path_under_skill_directories(path, &skill_directories).map_err(|skill_error| {
                format!("{workspace_error}; not a readable skill resource: {skill_error}")
            })
        }
    }
}

fn validate_path_under_skill_directories(
    path: &Path,
    skill_directories: &[PathBuf],
) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("skill resource paths outside the workspace must be absolute".to_string());
    }

    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }

    let candidate = fs::canonicalize(path)
        .map_err(|error| format!("cannot canonicalize {}: {}", path.display(), error))?;
    if skill_directories
        .iter()
        .any(|directory| candidate.starts_with(directory))
    {
        return Ok(candidate);
    }

    Err(format!(
        "path is outside every currently discovered skill directory: {}",
        candidate.display()
    ))
}

fn read_file(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(path) = get_str_arg(args, &["path", "file_path", "filepath", "filename"]) else {
        return ToolResult::err("missing required arg: path (or file_path)");
    };

    let abs = match validate_read_path(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    match fs::metadata(&abs) {
        Ok(meta) if meta.len() > MAX_TOOL_READ_FILE_BYTES => {
            return ToolResult::err(format!(
                "file exceeds maximum read size ({} bytes > {} bytes): {}; use grep_search or a smaller targeted inspection instead",
                meta.len(),
                MAX_TOOL_READ_FILE_BYTES,
                path
            ));
        }
        Ok(_) => {}
        Err(e) => return ToolResult::err(e.to_string()),
    }

    match fs::read_to_string(&abs) {
        Ok(s) => ToolResult::ok(format_read_file_content(&abs, &s)),
        Err(e) => ToolResult::err(e.to_string()),
    }
}

fn load_skill_tool(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(skill_id) = get_string_arg(args, &["skill_id", "id", "name"]) else {
        return ToolResult::err("missing required arg: skill_id");
    };
    let offset = match args.get("offset") {
        Some(value) => match value.as_u64().and_then(|value| usize::try_from(value).ok()) {
            Some(offset) => offset,
            None => return ToolResult::err("offset must be a non-negative integer"),
        },
        None => 0,
    };

    match crate::agent_skills::load_skill_chunk(workspace_root, &skill_id, offset) {
        Ok(skill) => {
            eprintln!(
                "[SKILLS][load] skill_id={} offset={} returned_bytes={} complete={}",
                skill.skill_id,
                skill.offset,
                skill.instructions.len(),
                skill.complete
            );
            ToolResult::ok(serde_json::to_string_pretty(&skill).unwrap_or_default())
        }
        Err(error) => ToolResult::err(error),
    }
}

fn list_skills_tool(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(query) = get_string_arg(args, &["query"]) else {
        return ToolResult::err("missing required arg: query");
    };
    let limit = match args.get("limit") {
        Some(value) => match value.as_u64().and_then(|value| usize::try_from(value).ok()) {
            Some(limit) => limit,
            None => return ToolResult::err("limit must be a non-negative integer"),
        },
        None => 0,
    };

    match crate::agent_skills::list_skills(workspace_root, &query, limit) {
        Ok(result) => ToolResult::ok(result),
        Err(error) => ToolResult::err(error),
    }
}

fn format_read_file_content(abs: &Path, content: &str) -> String {
    if content.is_empty() {
        format!(
            "=== File: {} (empty) ===\n// This file exists but contains no content.",
            abs.to_string_lossy()
        )
    } else {
        format!("=== File: {} ===\n{}", abs.to_string_lossy(), content)
    }
}

fn read_file_with_app<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    _app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    read_file(workspace_root, args)
}

fn read_many_files(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let mut include_globs =
        get_string_array_arg(args, &["paths", "globs", "patterns"]).unwrap_or_default();
    if include_globs.is_empty() {
        if let Some(single) = get_str_arg(args, &["path", "pattern", "glob"]) {
            include_globs.push(single);
        }
    }
    if include_globs.is_empty() {
        return ToolResult::err("read_many_files requires 'paths' (array of glob patterns)");
    }

    let exclude_globs = get_string_array_arg(args, &["exclude", "excludes"]).unwrap_or_default();
    let max_files = get_bounded_usize_arg(
        args,
        &["max_files"],
        READ_MANY_FILES_DEFAULT_MAX_FILES,
        READ_MANY_FILES_MAX_FILES_CAP,
    );
    let max_bytes_per_file = get_optional_bounded_usize_arg(
        args,
        &["max_bytes_per_file"],
        READ_MANY_FILES_MAX_BYTES_PER_FILE_CAP,
    );
    let include_line_numbers = get_bool_arg(args, &["include_line_numbers"], true);

    let started_at = Instant::now();
    let matched_files = match collect_matching_files(workspace_root, &include_globs, &exclude_globs)
    {
        Ok(files) => files,
        Err(e) => return ToolResult::err(e),
    };

    let matched_count = matched_files.len();
    let selected_files: Vec<String> = matched_files.into_iter().take(max_files).collect();
    let skipped = matched_count.saturating_sub(selected_files.len());

    if selected_files.is_empty() {
        return ToolResult::err("read_many_files matched zero files after filters");
    }

    let ws = match fs::canonicalize(workspace_root) {
        Ok(ws) => ws,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };

    let mut files = Vec::with_capacity(selected_files.len());
    for rel_path in selected_files {
        let abs_path = ws.join(&rel_path);
        let read_result = (|| -> std::io::Result<(Vec<u8>, usize, bool)> {
            use std::io::Read;
            let meta = fs::metadata(&abs_path)?;
            let original_len = meta.len();
            let effective_cap = max_bytes_per_file
                .map(|limit| limit as u64)
                .unwrap_or(MAX_TOOL_READ_FILE_BYTES);
            if max_bytes_per_file.is_none() && original_len > MAX_TOOL_READ_FILE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "file exceeds maximum read size ({} bytes > {} bytes)",
                        original_len, MAX_TOOL_READ_FILE_BYTES
                    ),
                ));
            }
            let file = fs::File::open(&abs_path)?;
            let mut buf = Vec::with_capacity(original_len.min(effective_cap) as usize);
            file.take(effective_cap.saturating_add(1))
                .read_to_end(&mut buf)?;
            let truncated = max_bytes_per_file
                .map(|limit| buf.len() > limit || original_len > limit as u64)
                .unwrap_or(false);
            if let Some(limit) = max_bytes_per_file {
                if buf.len() > limit {
                    buf.truncate(limit);
                }
            }
            let original_byte_count = usize::try_from(original_len).unwrap_or(usize::MAX);
            Ok((buf, original_byte_count, truncated))
        })();
        match read_result {
            Ok((bytes, original_byte_count, truncated)) => {
                let mut content = String::from_utf8_lossy(&bytes).to_string();
                let line_count = if content.is_empty() {
                    0
                } else {
                    content.lines().count()
                };
                if include_line_numbers {
                    content = render_with_line_numbers(&content);
                }

                files.push(serde_json::json!({
                    "path": rel_path,
                    "truncated": truncated,
                    "content": content,
                    "line_count": line_count,
                    "byte_count": bytes.len(),
                    "original_byte_count": original_byte_count,
                }));
            }
            Err(e) => {
                files.push(serde_json::json!({
                    "path": rel_path,
                    "truncated": false,
                    "error": e.to_string(),
                }));
            }
        }
    }

    let successful_count = files.iter().filter(|f| f.get("error").is_none()).count();
    let failed_count = files.len().saturating_sub(successful_count);
    let truncated_files = files
        .iter()
        .filter(|f| {
            f.get("truncated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        })
        .count();

    if successful_count == 0 {
        return ToolResult::err(format!(
            "read_many_files could not return any readable files (matched={}, attempted={}, failed={})",
            matched_count,
            files.len(),
            failed_count
        ));
    }

    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    eprintln!(
        "[TOOLS][read_many_files] matched={} returned={} failed={} truncated={} elapsed_ms={}",
        matched_count, successful_count, failed_count, truncated_files, elapsed_ms
    );
    record_tool_metric("read_many_files", elapsed_ms, successful_count > 0);

    let mut result = serde_json::json!({
        "files": files,
        "summary": {
            "matched": matched_count,
            "returned": successful_count,
            "truncated_files": truncated_files,
            "skipped": skipped,
            "failed": failed_count,
            "elapsed_ms": elapsed_ms,
        }
    });
    if let Some(summary) = result.get_mut("summary").and_then(|v| v.as_object_mut()) {
        summary.insert("metrics".to_string(), metric_snapshot("read_many_files"));
    }

    ToolResult::ok(serde_json::to_string_pretty(&result).unwrap_or_default())
}

fn batch<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    editor_state: Option<&EditorState>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(calls_value) = args.get("calls") else {
        return ToolResult::err("batch requires 'calls' array");
    };
    let Some(calls_array) = calls_value.as_array() else {
        return ToolResult::err("batch 'calls' must be an array");
    };

    let fail_fast = get_bool_arg(args, &["fail_fast"], false);
    let ordered = get_bool_arg(args, &["ordered"], true);
    let started_at = Instant::now();
    let mut results = Vec::with_capacity(calls_array.len());

    for (index, call) in calls_array.iter().enumerate() {
        let Some(obj) = call.as_object() else {
            results.push(serde_json::json!({
                "index": index,
                "tool": "unknown",
                "ok": false,
                "error": "call must be an object",
                "elapsed_ms": 0
            }));
            continue;
        };

        let tool_name = obj
            .get("tool")
            .or_else(|| obj.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        if !is_batch_read_only_tool(&tool_name)
            || matches!(tool_name.as_str(), "batch" | "run_command")
        {
            results.push(serde_json::json!({
                "index": index,
                "tool": tool_name,
                "ok": false,
                "error": "tool is not allowed in batch (read-only allowlist enforced)",
                "elapsed_ms": 0
            }));
            if fail_fast {
                break;
            }
            continue;
        }

        let arguments = obj
            .get("arguments")
            .cloned()
            .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));
        if !arguments.is_object() && !arguments.is_null() {
            results.push(serde_json::json!({
                "index": index,
                "tool": tool_name,
                "ok": false,
                "error": "arguments must be a JSON object",
                "elapsed_ms": 0
            }));
            if fail_fast {
                break;
            }
            continue;
        }

        let args_json = match serde_json::to_string(&arguments) {
            Ok(s) => s,
            Err(e) => {
                results.push(serde_json::json!({
                    "index": index,
                    "tool": tool_name,
                    "ok": false,
                    "error": format!("failed to serialize arguments: {}", e),
                    "elapsed_ms": 0
                }));
                if fail_fast {
                    break;
                }
                continue;
            }
        };

        let tool_started = Instant::now();
        let result = execute_tool_with_editor(
            workspace_root,
            &tool_name,
            &args_json,
            editor_state,
            app_handle,
        );
        let elapsed_ms = tool_started.elapsed().as_millis() as u64;
        let ok = result.success;
        let entry = if ok {
            serde_json::json!({
                "index": index,
                "tool": tool_name,
                "ok": true,
                "output": result.to_tool_content(),
                "elapsed_ms": elapsed_ms,
            })
        } else {
            let raw_error = result
                .error
                .clone()
                .unwrap_or_else(|| "unknown error".to_string());
            let feedback = if result.skipped {
                String::new()
            } else {
                build_tool_failure_feedback(&tool_name, &raw_error)
            };
            serde_json::json!({
                "index": index,
                "tool": tool_name,
                "ok": false,
                "error": raw_error,
                "feedback": feedback,
                "skipped": result.skipped,
                "elapsed_ms": elapsed_ms,
            })
        };
        results.push(entry);
        if fail_fast && !ok {
            break;
        }
    }

    if ordered {
        results.sort_by_key(|value| {
            value
                .get("index")
                .and_then(|v| v.as_u64())
                .unwrap_or(u64::MAX)
        });
    }

    let succeeded = results
        .iter()
        .filter(|value| value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false))
        .count();
    let failed = results.len().saturating_sub(succeeded);
    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    record_tool_metric("batch", elapsed_ms, failed == 0);

    let mut output = serde_json::json!({
        "results": results,
        "meta": {
            "total": calls_array.len(),
            "succeeded": succeeded,
            "failed": failed,
            "elapsed_ms": elapsed_ms,
            "cancelled": false,
            "max_parallel": 1,
            "fail_fast": fail_fast,
            "ordered": ordered,
        }
    });
    if let Some(meta) = output.get_mut("meta").and_then(|v| v.as_object_mut()) {
        meta.insert("metrics".to_string(), metric_snapshot("batch"));
    }

    ToolResult::ok(serde_json::to_string_pretty(&output).unwrap_or_default())
}

fn extract_objective_keywords(objective: &str) -> Vec<String> {
    const STOPWORDS: &[&str] = &[
        "the", "and", "for", "with", "where", "what", "that", "from", "into", "when", "how",
        "find", "show", "this", "these", "those", "code", "repo", "project",
    ];

    let mut keywords = objective
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter_map(|part| {
            let token = part.trim().to_lowercase();
            if token.len() < 4 || STOPWORDS.contains(&token.as_str()) {
                None
            } else {
                Some(token)
            }
        })
        .collect::<Vec<String>>();
    keywords.sort();
    keywords.dedup();
    keywords
}

const INVESTIGATOR_MAX_KEYWORDS: usize = 8;
const INVESTIGATOR_PER_KEYWORD: usize = 5;
const INVESTIGATOR_MAX_FINDINGS: usize = 24;

/// Blend the best finding score with keyword coverage into a [0,1] confidence.
/// Zero when nothing was found, so the caller can trust an empty investigation.
fn investigation_confidence(top_score: f32, coverage: f64) -> f64 {
    if top_score <= 0.0 {
        return 0.0;
    }
    let ts = (top_score as f64).clamp(0.0, 1.0);
    ((ts * 0.7) + (coverage.clamp(0.0, 1.0) * 0.3)).clamp(0.0, 1.0)
}

/// Render an investigator report (the JSON produced below) as Markdown.
fn format_investigation_markdown(report: &serde_json::Value) -> String {
    let objective = report["objective"].as_str().unwrap_or("");
    let confidence = report["confidence"].as_f64().unwrap_or(0.0);
    let empty = Vec::new();
    let findings = report["findings"].as_array().unwrap_or(&empty);
    let mut out = format!(
        "# Codebase Investigator Report\n\n**Objective:** {objective}\n**Confidence:** {confidence:.2}\n\n## Findings\n"
    );
    if findings.is_empty() {
        out.push_str("- No findings generated.\n");
        return out;
    }
    for finding in findings {
        let file = finding["file_path"].as_str().unwrap_or("?");
        let line = finding["line"]
            .as_u64()
            .or_else(|| finding["range"]["start"]["line"].as_u64())
            .unwrap_or(0);
        let label = finding["name"]
            .as_str()
            .or_else(|| finding["value"].as_str())
            .unwrap_or("");
        let kind = finding["finding_kind"].as_str().unwrap_or("hit");
        let score = finding["score"].as_f64().unwrap_or(0.0);
        out.push_str(&format!(
            "- `{file}:{line}` — {label} ({kind}, score {score:.2})\n"
        ));
    }
    out
}

fn codebase_investigator<R: tauri::Runtime>(
    _workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(objective) = get_str_arg(args, &["objective", "query", "task"]) else {
        return ToolResult::err("codebase_investigator requires 'objective'");
    };

    let started = Instant::now();
    let keywords = extract_objective_keywords(&objective);
    let output_format = get_str_arg(args, &["output_format"]).unwrap_or_else(|| "json".to_string());

    // Orchestrate the existing structural + literal search primitives over the
    // objective's keywords, then aggregate ranked, reference-only findings.
    let mut scored: Vec<(f32, serde_json::Value)> = Vec::new();
    let mut seen: std::collections::HashSet<(String, u32, String)> =
        std::collections::HashSet::new();
    let mut keywords_with_hits = 0usize;
    let mut considered = 0usize;
    let service = language_service_from_app_handle(app_handle);
    let service_available = service.is_ok();

    if let Ok(service) = service {
        for keyword in keywords.iter().take(INVESTIGATOR_MAX_KEYWORDS) {
            considered += 1;
            let mut hit = false;

            if let Ok(results) =
                service.search_symbols_filtered(keyword, None, None, INVESTIGATOR_PER_KEYWORD)
            {
                for result in results {
                    let key = (
                        result.symbol.file_path.clone(),
                        result.symbol.range.start.line,
                        result.symbol.name.clone(),
                    );
                    if !seen.insert(key) {
                        continue;
                    }
                    hit = true;
                    let mut value = symbol_to_json(&result.symbol);
                    value["finding_kind"] = serde_json::json!("symbol");
                    value["matched_keyword"] = serde_json::json!(keyword);
                    value["score"] = serde_json::json!(result.score);
                    scored.push((result.score, value));
                }
            }

            if let Ok(results) =
                service.search_semantic_anchors(keyword, None, INVESTIGATOR_PER_KEYWORD)
            {
                for result in results {
                    let anchor = result.anchor;
                    let key = (anchor.file_path.clone(), anchor.line, anchor.value.clone());
                    if !seen.insert(key) {
                        continue;
                    }
                    hit = true;
                    scored.push((
                        result.score,
                        serde_json::json!({
                            "finding_kind": "semantic_anchor",
                            "anchor_kind": anchor.kind,
                            // Reference-only, and scrub any secret value (M2 guard).
                            "value": crate::secrets::redact_secret_tokens(&anchor.value),
                            "file_path": anchor.file_path,
                            "line": model_line(anchor.line),
                            "character": anchor.character,
                            "score": result.score,
                            "matched_keyword": keyword,
                        }),
                    ));
                }
            }

            if hit {
                keywords_with_hits += 1;
            }
        }
    }

    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let top_score = scored.first().map(|(score, _)| *score).unwrap_or(0.0);
    let coverage = if considered > 0 {
        keywords_with_hits as f64 / considered as f64
    } else {
        0.0
    };
    let confidence = investigation_confidence(top_score, coverage);
    let findings: Vec<serde_json::Value> = scored
        .into_iter()
        .take(INVESTIGATOR_MAX_FINDINGS)
        .map(|(_, value)| value)
        .collect();

    let elapsed_ms = started.elapsed().as_millis() as u64;
    record_tool_metric("codebase_investigator", elapsed_ms, true);

    let report = serde_json::json!({
        "objective": objective,
        "findings": findings,
        "recommended_changes": [],
        "confidence": confidence,
        "meta": {
            "keywords": keywords,
            "keywords_searched": considered,
            "keywords_with_hits": keywords_with_hits,
            "service_available": service_available,
            "elapsed_ms": elapsed_ms,
            "metrics": metric_snapshot("codebase_investigator"),
            "note": if service_available {
                serde_json::Value::Null
            } else {
                serde_json::json!("symbol index unavailable; no structural search performed")
            },
        }
    });

    if output_format.eq_ignore_ascii_case("markdown") {
        return ToolResult::ok(format_investigation_markdown(&report));
    }

    ToolResult::ok(serde_json::to_string_pretty(&report).unwrap_or_default())
}

fn get_project_index_overview<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let root = match resolve_index_root(workspace_root, args) {
        Ok(root) => root,
        Err(e) => return ToolResult::err(e),
    };

    let max_chars = parse_bounded_usize_arg(
        args,
        "max_chars",
        PROJECT_INDEX_OVERVIEW_DEFAULT_MAX_CHARS,
        PROJECT_INDEX_OVERVIEW_MAX_CHARS,
    );
    let offset = parse_bounded_usize_arg(args, "offset", 0, usize::MAX);

    if let Ok(service) = language_service_from_app_handle(app_handle) {
        let scope_root = if root == workspace_root {
            None
        } else {
            Some(root.as_path())
        };
        match service.build_semantic_project_overview(scope_root, 8, 6) {
            Ok(Some(content)) => {
                let (window, end, total_chars, has_more) =
                    slice_by_char_window(&content, offset, max_chars);
                let returned_chars = window.chars().count();
                let result = serde_json::json!({
                    "tool": "get_project_index_overview",
                    "workspace_root": root.display().to_string(),
                    "index_path": serde_json::Value::Null,
                    "total_chars": total_chars,
                    "offset": offset,
                    "end": end,
                    "returned_chars": returned_chars,
                    "max_chars": max_chars,
                    "has_more": has_more,
                    "next_offset": if has_more { Some(end) } else { None },
                    "content": window,
                    "source": "semantic_index",
                });
                return ToolResult::ok(serde_json::to_string_pretty(&result).unwrap_or_default());
            }
            Ok(None) => {}
            Err(_) => {}
        }
    }

    build_project_index_window_result("get_project_index_overview", &root, offset, max_chars)
}

fn get_project_index_chunk(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
) -> ToolResult {
    let root = match resolve_index_root(workspace_root, args) {
        Ok(root) => root,
        Err(e) => return ToolResult::err(e),
    };

    let max_chars = parse_bounded_usize_arg(
        args,
        "max_chars",
        PROJECT_INDEX_CHUNK_DEFAULT_MAX_CHARS,
        PROJECT_INDEX_CHUNK_MAX_CHARS,
    );
    let offset = parse_bounded_usize_arg(args, "offset", 0, usize::MAX);
    build_project_index_window_result("get_project_index_chunk", &root, offset, max_chars)
}

fn build_project_index_window_result(
    tool_name: &str,
    root: &Path,
    offset: usize,
    max_chars: usize,
) -> ToolResult {
    let index_path = root.join(".zblade/context/project_index.md");
    if !index_path.exists() {
        return ToolResult::err(format!(
            "project index missing: {}. Run workspace indexing to generate .zblade/context/project_index.md",
            index_path.display()
        ));
    }

    let content = match fs::read_to_string(&index_path) {
        Ok(content) => content,
        Err(e) => {
            return ToolResult::err(format!(
                "failed to read project index {}: {}",
                index_path.display(),
                e
            ));
        }
    };

    let (window, end, total_chars, has_more) = slice_by_char_window(&content, offset, max_chars);
    let returned_chars = window.chars().count();
    let result = serde_json::json!({
        "tool": tool_name,
        "workspace_root": root.display().to_string(),
        "index_path": index_path.display().to_string(),
        "total_chars": total_chars,
        "offset": offset,
        "end": end,
        "returned_chars": returned_chars,
        "max_chars": max_chars,
        "has_more": has_more,
        "next_offset": if has_more { Some(end) } else { None },
        "content": window,
    });

    ToolResult::ok(serde_json::to_string_pretty(&result).unwrap_or_default())
}

fn resolve_index_root(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
) -> Result<PathBuf, String> {
    let path = get_str_arg(args, &["path"]).unwrap_or_else(|| ".".to_string());
    let root = resolve_path_in_workspace(workspace_root, Path::new(&path))?;
    if !root.exists() {
        return Err(format!("project root does not exist: {}", root.display()));
    }
    if !root.is_dir() {
        return Err(format!(
            "project root must be a directory: {}",
            root.display()
        ));
    }
    Ok(root)
}

fn parse_bounded_usize_arg(
    args: &HashMap<String, serde_json::Value>,
    key: &str,
    default: usize,
    max_allowed: usize,
) -> usize {
    args.get(key)
        .and_then(|v| v.as_u64())
        .map(|v| (v as usize).min(max_allowed))
        .unwrap_or(default)
}

fn slice_by_char_window(
    content: &str,
    offset: usize,
    max_chars: usize,
) -> (String, usize, usize, bool) {
    let total_chars = content.chars().count();
    if offset >= total_chars {
        return (String::new(), total_chars, total_chars, false);
    }
    let window: String = content.chars().skip(offset).take(max_chars).collect();
    let end = offset + window.chars().count();
    let has_more = end < total_chars;
    (window, end, total_chars, has_more)
}

fn fast_context_tool(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    editor_state: Option<&EditorState>,
    shared_service: Option<std::sync::Arc<crate::language_service::LanguageService>>,
) -> ToolResult {
    let Some(query) = get_str_arg(args, &["query", "task", "request"]) else {
        return ToolResult::err("fast_context requires 'query'");
    };
    let active_file = get_str_arg(args, &["active_file", "activePath"])
        .or_else(|| editor_state.and_then(|state| state.active_file.clone()));
    let open_files = get_string_array_arg(args, &["open_files", "openFiles"])
        .or_else(|| editor_state.map(|state| state.open_files.clone()))
        .unwrap_or_default();
    let detail = get_str_arg(args, &["detail"])
        .unwrap_or_else(|| "compact".to_string())
        .to_ascii_lowercase();
    if !matches!(detail.as_str(), "compact" | "expanded") {
        return ToolResult::err("fast_context detail must be 'compact' or 'expanded'");
    }
    let compact = detail == "compact";
    let request = crate::context_pack::ContextPackRequest {
        id: get_str_arg(args, &["id"]).unwrap_or_else(|| "tool-fast-context".to_string()),
        query,
        queries: get_string_array_arg(args, &["queries"]).unwrap_or_default(),
        intent: get_str_arg(args, &["intent"]),
        max_results: args
            .get("max_results")
            .or_else(|| args.get("limit"))
            .and_then(|value| value.as_u64())
            .map(|value| value as usize)
            .or_else(|| compact.then_some(5)),
        include_tests: args.get("include_tests").and_then(|value| value.as_bool()),
        include_docs: args.get("include_docs").and_then(|value| value.as_bool()),
        include_memory: args
            .get("include_memory")
            .and_then(|value| value.as_bool())
            .or_else(|| compact.then_some(false)),
        include_project_index_min: args
            .get("include_project_index_min")
            .and_then(|value| value.as_bool()),
    };
    let payload = match shared_service.as_deref() {
        Some(service) => crate::context_pack::build_context_pack_with_service(
            workspace_root,
            active_file.as_deref(),
            &open_files,
            &request,
            service,
        ),
        None => crate::context_pack::build_context_pack(
            workspace_root,
            active_file.as_deref(),
            &open_files,
            &request,
        ),
    };
    let mut payload = serde_json::to_value(payload).unwrap_or(serde_json::Value::Null);
    if get_bool_arg(args, &["include_graph_context"], true) {
        let (max_depth, edge_limit, node_limit, per_node_limit, seed_limit) = if compact {
            (1, 24, 16, 6, 1)
        } else {
            (2, 60, 48, 12, 2)
        };
        payload["graph_context"] =
            shared_service
                .clone()
                .or_else(|| {
                    crate::context_pack::language_service_for_workspace(workspace_root)
                        .ok()
                        .map(std::sync::Arc::new)
                })
                .and_then(|service| {
                    build_symbol_query_context(
                        &service,
                        &request.query,
                        &relationship_type_values(),
                        crate::language_service::SymbolTraceDirection::Both,
                        max_depth,
                        edge_limit,
                        node_limit,
                        per_node_limit,
                        seed_limit,
                        0.5,
                        1_000,
                    )
                    .ok()
                })
                .unwrap_or(serde_json::Value::Null);
    }
    payload["_meta"] = serde_json::json!({
        "tool": "fast_context",
        "detail": detail,
        "language_support": language_support_meta_json(active_file.as_deref()),
        "index_schema_summary": compact_index_schema_summary_for_workspace(
            workspace_root,
            shared_service.as_deref(),
        ),
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn compact_index_schema_summary_for_workspace(
    workspace_root: &Path,
    shared_service: Option<&crate::language_service::LanguageService>,
) -> serde_json::Value {
    let owned_service;
    let service = if let Some(service) = shared_service {
        service
    } else {
        let Ok(service) = crate::context_pack::language_service_for_workspace(workspace_root) else {
            return serde_json::Value::Null;
        };
        owned_service = service;
        &owned_service
    };
    let Ok(schema) = service.index_schema_snapshot() else {
        return serde_json::Value::Null;
    };

    serde_json::json!({
        "totals": schema.totals,
        "files_by_support_level": schema.files_by_support_level,
        "files_by_language": schema.files_by_language.into_iter().take(8).collect::<Vec<_>>(),
        "symbols_by_type": schema.symbols_by_type.into_iter().take(8).collect::<Vec<_>>(),
        "relationships": {
            "total_relationships": schema.relationships.total_relationships,
            "resolved_relationships": schema.relationships.resolved_relationships,
            "unresolved_symbol_relationships": schema.relationships.unresolved_symbol_relationships,
            "missing_source_symbols": schema.relationships.missing_source_symbols,
            "missing_target_symbols": schema.relationships.missing_target_symbols,
        }
    })
}

fn get_editor_state(editor_state: Option<&EditorState>) -> ToolResult {
    let Some(state) = editor_state else {
        return ToolResult::err("editor state not available");
    };
    let payload = serde_json::json!({
        "active_file": state.active_file,
        "open_files": state.open_files,
        "active_tab_index": state.active_tab_index,
        "cursor_line": state.cursor_line,
        "cursor_column": state.cursor_column,
        "selection_start_line": state.selection_start_line,
        "selection_end_line": state.selection_end_line,
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn read_file_range(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(path) = get_str_arg(args, &["path", "file_path", "filepath", "filename"]) else {
        return ToolResult::err("missing required arg: path (or file_path)");
    };

    let abs = match validate_read_path(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    match fs::metadata(&abs) {
        Ok(meta) if meta.len() > MAX_TOOL_READ_FILE_BYTES => {
            return ToolResult::err(format!(
                "file exceeds maximum read size ({} bytes > {} bytes): {}",
                meta.len(),
                MAX_TOOL_READ_FILE_BYTES,
                path
            ));
        }
        Ok(_) => {}
        Err(e) => return ToolResult::err(e.to_string()),
    }

    let content = match fs::read_to_string(&abs) {
        Ok(s) => s,
        Err(e) => return ToolResult::err(e.to_string()),
    };

    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let start_line = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
    let end_line = args
        .get("end_line")
        .and_then(|v| v.as_u64())
        .unwrap_or(total_lines as u64) as usize;
    let context_lines = args
        .get("context_lines")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;

    let requested_start = start_line.saturating_sub(1).saturating_sub(context_lines);
    let requested_end = end_line.saturating_add(context_lines).min(total_lines);
    let start = requested_start.min(total_lines);
    let end = requested_end.max(start).min(total_lines);

    let selected_lines: Vec<String> = lines[start..end]
        .iter()
        .enumerate()
        .map(|(idx, line)| format!("{}: {}", start + idx + 1, line))
        .collect();

    ToolResult::ok(format!(
        "File: {}\nLines {}-{} (of {}):\n{}\n",
        path,
        start + 1,
        end,
        total_lines,
        selected_lines.join("\n")
    ))
}

fn write_file<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(path) = get_str_arg(
        args,
        &[
            "path",
            "file_path",
            "filepath",
            "filename",
            "TargetFile",
            "target_file",
        ],
    ) else {
        return ToolResult::err("missing required arg: path (or file_path)");
    };
    let Some(content) = get_str_arg(
        args,
        &["content", "contents", "text", "data", "CodeContent"],
    ) else {
        return ToolResult::err("missing required arg: content (or contents/text)");
    };

    let abs = match resolve_path_in_workspace(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    let original_content = fs::read_to_string(&abs).unwrap_or_default();
    let change_id = get_str_arg(args, &["id", "change_id", "tool_call_id"])
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let tracking = prepare_tool_write_tracking(app_handle, &change_id, &abs, &original_content);

    if let Some(parent) = abs.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return ToolResult::err(format!("cannot create parent directory: {}", e));
        }
    }

    match fs::write(&abs, content.as_bytes()) {
        Ok(()) => {
            track_tool_write(app_handle, &abs, tracking);
            sync_after_tool_write(app_handle, &change_id, &abs, &path);
            ToolResult::ok(format!(
                "wrote {} bytes to {}",
                content.len(),
                abs.display()
            ))
        }
        Err(e) => ToolResult::err(format!("write failed: {}", e)),
    }
}

fn edit_file<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(path) = get_str_arg(
        args,
        &[
            "path",
            "file_path",
            "filepath",
            "filename",
            "TargetFile",
            "target_file",
        ],
    ) else {
        return ToolResult::err("missing required arg: path (or file_path)");
    };
    let Some(old_content) = get_str_arg(args, &["old_content", "old", "from"]) else {
        return ToolResult::err("missing required arg: old_content (or old/from)");
    };
    let Some(new_content) = get_str_arg(args, &["new_content", "new", "to"]) else {
        return ToolResult::err("missing required arg: new_content (or new/to)");
    };

    let abs = match validate_path_under_workspace(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    let content = match fs::read_to_string(&abs) {
        Ok(content) => content,
        Err(e) => return ToolResult::err(e.to_string()),
    };

    let updated = match apply_patch_to_string(&content, &old_content, &new_content) {
        Ok(updated) => updated,
        Err(e) => return ToolResult::err(e),
    };
    let change_id = get_str_arg(args, &["id", "change_id", "tool_call_id"])
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let tracking = prepare_tool_write_tracking(app_handle, &change_id, &abs, &content);

    match fs::write(&abs, updated.as_bytes()) {
        Ok(()) => {
            track_tool_write(app_handle, &abs, tracking);
            sync_after_tool_write(app_handle, &change_id, &abs, &path);
            ToolResult::ok(format!("Edited {}", path))
        }
        Err(e) => ToolResult::err(format!("write failed: {}", e)),
    }
}

fn parse_grep_timeout_ms(args: &HashMap<String, serde_json::Value>) -> u64 {
    args.get("timeout_ms")
        .and_then(|v| v.as_u64())
        .map(|value| value.clamp(GREP_TIMEOUT_MIN_MS, GREP_TIMEOUT_MAX_MS))
        .unwrap_or(GREP_TIMEOUT_DEFAULT_MS)
}

fn parse_grep_max_results(args: &HashMap<String, serde_json::Value>) -> usize {
    let max_results = get_bounded_usize_arg(
        args,
        &["max_results", "limit"],
        GREP_SEARCH_DEFAULT_MAX_RESULTS,
        GREP_SEARCH_MAX_RESULTS_CAP,
    );
    if max_results == 0 {
        GREP_SEARCH_DEFAULT_MAX_RESULTS
    } else {
        max_results
    }
}

fn build_grep_next_step_hint(include_dependencies: bool) -> String {
    if include_dependencies {
        "Narrow the search path, refine the pattern, or lower dependency scope to reduce grep timeout risk.".to_string()
    } else {
        "Narrow the search path or refine the pattern if grep results are too broad.".to_string()
    }
}

fn grep_search(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    _grep_timeout_enforced: bool,
) -> ToolResult {
    let Some(pattern) = get_str_arg(args, &["pattern", "query"]) else {
        return ToolResult::err("grep_search requires 'pattern'");
    };
    let path = get_str_arg(args, &["path"]).unwrap_or_else(|| ".".to_string());
    let include_dependencies = get_bool_arg(args, &["include_dependencies"], false);
    let timeout_ms = parse_grep_timeout_ms(args);
    let max_results = parse_grep_max_results(args);
    let force_timeout = get_bool_arg(args, &["__test_force_timeout"], false);

    let abs = match resolve_path_in_workspace(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    let regex = match Regex::new(&pattern) {
        Ok(regex) => regex,
        Err(e) => return ToolResult::err(format!("invalid regex pattern: {}", e)),
    };
    let ws = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let gitignore_filter = create_gitignore_filter(&ws);
    let started_at = Instant::now();
    let deadline = if force_timeout {
        Some(Instant::now())
    } else {
        Some(Instant::now() + Duration::from_millis(timeout_ms))
    };
    let mut partial_results = Vec::new();
    let mut out = String::new();
    let mut result_count = 0usize;
    let mut timed_out = false;

    let walker = WalkDir::new(&abs).follow_links(false).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let entry_path = entry.path();
        if entry.file_type().is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name == ".git")
        {
            return false;
        }
        if !include_dependencies {
            let rel_path = entry_path.strip_prefix(&ws).unwrap_or(entry_path);
            if rel_path.components().any(|component| {
                let part = component.as_os_str().to_string_lossy();
                DEPENDENCY_DIRS.contains(&part.as_ref())
            }) {
                return false;
            }
        }
        if let Some(filter) = &gitignore_filter {
            if filter.should_ignore(entry_path) {
                return false;
            }
        }
        true
    });

    'file_loop: for entry in walker.filter_map(Result::ok) {
        if let Some(limit) = deadline {
            if Instant::now() >= limit {
                timed_out = true;
                break 'file_loop;
            }
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if entry
            .metadata()
            .map(|meta| meta.len() > MAX_SEARCH_FILE_BYTES)
            .unwrap_or(true)
        {
            continue;
        }
        let entry_path = entry.path();

        let Ok(text) = fs::read_to_string(entry_path) else {
            continue;
        };

        for (idx, line) in text.lines().enumerate() {
            if let Some(limit) = deadline {
                if Instant::now() >= limit {
                    timed_out = true;
                    break 'file_loop;
                }
            }
            if regex.is_match(line) {
                let hit = format!(
                    "{}:{}:{}",
                    entry_path
                        .strip_prefix(&ws)
                        .unwrap_or(entry_path)
                        .display(),
                    idx + 1,
                    line
                );
                out.push_str(&hit);
                out.push('\n');
                partial_results.push(hit);
                result_count += 1;
                if result_count >= max_results {
                    break 'file_loop;
                }
                if force_timeout {
                    timed_out = true;
                    break 'file_loop;
                }
            }
        }
    }

    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    record_grep_search_metric(elapsed_ms, timed_out, result_count);

    if timed_out {
        let payload = serde_json::json!({
            "timed_out": true,
            "timeout_ms": timeout_ms,
            "partial_results": partial_results,
            "result_count": result_count,
            "searched_path": path,
            "next_step_hint": build_grep_next_step_hint(include_dependencies),
            "metrics": grep_search_metric_snapshot(),
        });
        return ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default());
    }

    ToolResult::ok(out)
}

fn codebase_search(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(query) = get_str_arg(args, &["query"]) else {
        return ToolResult::err(
            "codebase_search requires a 'query' argument. Example: {\"query\": \"struct User\"}",
        );
    };

    let file_pattern = get_str_arg(args, &["file_pattern"]);
    let max_results = args
        .get("max_results")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let timeout_ms = parse_grep_timeout_ms(args);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let abs = match fs::canonicalize(workspace_root) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };
    let re = match Regex::new(&query) {
        Ok(r) => r,
        Err(e) => return ToolResult::err(format!("invalid regex pattern: {}", e)),
    };
    let gitignore_filter = create_gitignore_filter(&abs);
    let mut results = Vec::new();
    let mut count = 0usize;
    let mut timed_out = false;

    let walker = WalkDir::new(&abs).follow_links(false).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        let path = entry.path();
        if entry.file_type().is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name == ".git")
        {
            return false;
        }
        let rel_path = path.strip_prefix(&abs).unwrap_or(path);
        if rel_path.components().any(|component| {
            let part = component.as_os_str().to_string_lossy();
            DEPENDENCY_DIRS.contains(&part.as_ref())
        }) {
            return false;
        }
        if let Some(filter) = &gitignore_filter {
            if filter.should_ignore(path) {
                return false;
            }
        }
        true
    });

    'search_loop: for entry in walker.filter_map(Result::ok) {
        if Instant::now() >= deadline {
            timed_out = true;
            break 'search_loop;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        if entry
            .metadata()
            .map(|meta| meta.len() > MAX_SEARCH_FILE_BYTES)
            .unwrap_or(true)
        {
            continue;
        }
        let path = entry.path();
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if let Some(pattern) = &file_pattern {
            let patterns: Vec<&str> = pattern.split(',').collect();
            let matches_pattern = patterns.iter().any(|p| {
                let p = p.trim();
                if p.starts_with("*.") || p.starts_with("*") {
                    file_name.ends_with(&p[1..])
                } else {
                    file_name == p
                }
            });
            if !matches_pattern {
                continue;
            }
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            if idx % 256 == 0 && Instant::now() >= deadline {
                timed_out = true;
                break 'search_loop;
            }
            if re.is_match(line) {
                if count >= max_results {
                    break;
                }
                let start = idx.saturating_sub(2);
                let end = (idx + 3).min(lines.len());
                let context_lines: Vec<String> = lines[start..end]
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        let line_num = start + i + 1;
                        let marker = if start + i == idx { ">>>" } else { "   " };
                        format!("{} {}: {}", marker, line_num, l)
                    })
                    .collect();
                results.push(format!(
                    "\n{}:{}:\n{}\n",
                    path.strip_prefix(&abs).unwrap_or(path).to_string_lossy(),
                    idx + 1,
                    context_lines.join("\n")
                ));
                count += 1;
            }
        }
        if count >= max_results {
            break;
        }
    }

    if results.is_empty() {
        if timed_out {
            return ToolResult::ok(format!(
                "Search timed out after {}ms with no matches found for query: '{}'",
                timeout_ms, query
            ));
        }
        return ToolResult::ok(format!("No matches found for query: '{}'", query));
    }

    let suffix = if timed_out {
        format!("\n\n(search timed out after {}ms; partial results shown)", timeout_ms)
    } else {
        String::new()
    };

    ToolResult::ok(format!(
        "Found {} matches for '{}' (showing up to {}):\n{}{}",
        count,
        query,
        max_results,
        results.join("\n"),
        suffix
    ))
}

fn language_service_from_app_handle<R: tauri::Runtime>(
    app_handle: Option<&tauri::AppHandle<R>>,
) -> Result<std::sync::Arc<crate::language_service::LanguageService>, String> {
    let Some(app_handle) = app_handle else {
        return Err("language service unavailable: missing app handle".to_string());
    };
    use tauri::Manager;
    app_handle
        .state::<crate::app_state::AppState>()
        .language_service()
}

fn list_directory(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let path = get_str_arg(args, &["path"]).unwrap_or_else(|| ".".to_string());
    let abs = match resolve_path_in_workspace(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    if !abs.exists() {
        return ToolResult::err(format!("path does not exist: {}", abs.display()));
    }
    if !abs.is_dir() {
        return ToolResult::err(format!("path is not a directory: {}", abs.display()));
    }

    let mut entries = Vec::new();
    let read_dir = match fs::read_dir(&abs) {
        Ok(iter) => iter,
        Err(e) => return ToolResult::err(format!("failed to read directory: {}", e)),
    };

    let ws = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    for entry in read_dir.filter_map(Result::ok) {
        let entry_path = entry.path();
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let rel = entry_path
            .strip_prefix(&ws)
            .unwrap_or(&entry_path)
            .to_string_lossy()
            .to_string();
        entries.push(serde_json::json!({
            "path": rel,
            "name": entry.file_name().to_string_lossy().to_string(),
            "is_dir": metadata.is_dir(),
            "size": if metadata.is_file() { Some(metadata.len()) } else { None::<u64> },
        }));
    }
    entries.sort_by(|a, b| {
        let a_name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let b_name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
        a_name.cmp(b_name)
    });

    ToolResult::ok(
        serde_json::to_string_pretty(&serde_json::json!({
            "path": path,
            "entries": entries,
        }))
        .unwrap_or_default(),
    )
}

fn symbol_path_arg(workspace_root: &Path, path: &str) -> Result<String, String> {
    let resolved = resolve_path_in_workspace(workspace_root, Path::new(path))?;
    let workspace = fs::canonicalize(workspace_root).map_err(|e| e.to_string())?;
    let relative = resolved
        .strip_prefix(&workspace)
        .map_err(|e| e.to_string())?;
    Ok(normalize_rel_path(relative))
}

/// Convert an internal zero-based source line to the model-facing one-based
/// coordinate contract. Character offsets remain zero-based.
fn model_line(line_zero_based: u32) -> u32 {
    crate::symbol_wire::model_line(line_zero_based)
}

/// Serialize a symbol as a REFERENCE (M5.14 Step 2 — "references, not text").
///
/// Bulk/list tools (search, related, references, graph, trace, edit-impact) use
/// this. It returns everything needed to LOCATE and identify the symbol — name,
/// type, file, line/char range, and byte range — plus the compact `signature`
/// (avg ~12 chars, a reference-grade summary worth inlining). It deliberately
/// does NOT embed the full `docstring` (sparse but up to several KB): a list of
/// N symbols must not balloon into a 100k-token wall of doc comments. `has_docstring`
/// tells the caller one exists; it reads the byte range to get it. The targeted
/// single-symbol `symbol_resolve` uses `symbol_to_json_full` to include it.
fn symbol_to_json(symbol: &crate::tree_sitter::Symbol) -> serde_json::Value {
    serde_json::to_value(crate::symbol_wire::WireSymbol::from(symbol))
        .expect("wire symbol must serialize")
}

/// Like `symbol_to_json` but embeds the full `docstring`. For TARGETED single-symbol
/// lookups (`symbol_resolve`) where the caller asked for exactly one thing, so the
/// doc comment is high-value and cannot bloat a list.
fn symbol_to_json_full(symbol: &crate::tree_sitter::Symbol) -> serde_json::Value {
    let mut value = symbol_to_json(symbol);
    value["docstring"] = serde_json::json!(symbol.docstring);
    value
}

fn support_level_name(level: crate::tree_sitter::SupportLevel) -> &'static str {
    match level {
        crate::tree_sitter::SupportLevel::Full => "full",
        crate::tree_sitter::SupportLevel::Partial => "partial",
    }
}

fn parser_kind_name(parser: crate::tree_sitter::ParserKind) -> &'static str {
    match parser {
        crate::tree_sitter::ParserKind::TreeSitter(_) => "tree_sitter",
        crate::tree_sitter::ParserKind::Projection { .. } => "projection",
        crate::tree_sitter::ParserKind::Scanner => "scanner",
        crate::tree_sitter::ParserKind::MarkdownHeadings => "markdown_headings",
    }
}

fn language_capability_json(
    capability: &crate::tree_sitter::LanguageCapability,
) -> serde_json::Value {
    serde_json::json!({
        "language": format!("{:?}", capability.language).to_lowercase(),
        "display_name": capability.display_name,
        "extensions": capability.extensions,
        "support_level": support_level_name(capability.support),
        "parser": parser_kind_name(capability.parser),
        "extractor_version": capability.extractor_version,
        "extracts": {
            "definitions": capability.extracts.definitions,
            "imports": capability.extracts.imports,
            "relationships": capability.extracts.relationships,
            "semantic_anchors": capability.extracts.semantic_anchors,
            "markdown_headings": capability.extracts.markdown_headings,
        }
    })
}

fn supported_symbol_language_capabilities_json() -> Vec<serde_json::Value> {
    crate::tree_sitter::Language::all_capabilities()
        .iter()
        .map(language_capability_json)
        .collect()
}

fn supported_symbol_extensions() -> Vec<&'static str> {
    crate::tree_sitter::Language::all_capabilities()
        .iter()
        .flat_map(|capability| capability.extensions.iter().copied())
        .collect()
}

fn language_support_for_path_json(path: &str) -> serde_json::Value {
    match crate::tree_sitter::Language::capability_for_path(path) {
        Some(capability) => {
            let mut value = language_capability_json(capability);
            value["supported"] = serde_json::json!(true);
            value
        }
        None => serde_json::json!({
            "supported": false,
            "language": null,
            "display_name": null,
            "extensions": [],
            "support_level": "unsupported",
            "parser": null,
            "extractor_version": null,
            "extracts": {
                "definitions": false,
                "imports": false,
                "relationships": false,
                "semantic_anchors": false,
                "markdown_headings": false,
            }
        }),
    }
}

fn language_support_meta_json(path: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "file": path
            .map(language_support_for_path_json)
            .unwrap_or(serde_json::Value::Null),
    })
}

fn language_support_schema_meta_json(path: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "file": path
            .map(language_support_for_path_json)
            .unwrap_or(serde_json::Value::Null),
        "supported_languages": supported_symbol_language_capabilities_json(),
    })
}

fn symbol_language_diagnostics(path: Option<&str>, result_count: usize) -> Vec<String> {
    let supported_extensions = supported_symbol_extensions().join(", ");
    let mut diagnostics = Vec::new();

    if let Some(path) = path {
        match crate::tree_sitter::Language::capability_for_path(path) {
            Some(capability) if capability.support != crate::tree_sitter::SupportLevel::Full => {
                diagnostics.push(format!(
                    "{} has {} symbol support via {}. Empty or sparse symbol results may reflect partial extraction rather than absence in source.",
                    path,
                    support_level_name(capability.support),
                    parser_kind_name(capability.parser),
                ));
            }
            Some(_) => {}
            None => diagnostics.push(format!(
                "{} is not supported by the Symbols Index. Supported structural extensions: {}. Use grep_search or codebase_search for arbitrary text, and semantic_anchor_search for routes, config keys, translation keys, CSS/theme tokens, and other literals.",
                path, supported_extensions
            )),
        }
    }

    if result_count == 0 {
        diagnostics.push(
            "No indexed symbols matched. Confirm the target file type is supported and the index is fresh; for unsupported files or literal tokens, use semantic_anchor_search, grep_search, or codebase_search.".to_string(),
        );
    }

    diagnostics
}

/// Track F — classify how much an (empty) graph/reference result can be
/// trusted. The classification describes how trustworthy ABSENCE is. Non-empty
/// results carry the field too — it then bounds how much can be read into
/// whatever was NOT returned.
///
/// Values: `partial_coverage` (the best classification any relationship-kind
/// query can currently earn — see below), `stale` (stale/missing files or
/// stale-ish health), `indexing` (index still building/checking),
/// `unsupported` (no extraction capability for the path), `unavailable`
/// (health unknown/cold).
///
/// `trustworthy_empty` remains a reserved value in the vocabulary (and in the
/// docs/spec) but is NEVER emitted for relationship-kind queries: a kind being
/// *modelled* by a language extractor is not the same as the kind being
/// *exhaustively covered*. Concretely:
/// - Rust calls inside macro token trees are never extracted, so an empty
///   incoming-call set does not prove "no callers";
/// - trust was judged only by the TARGET file's language — callers living in
///   unindexed/unsupported files (e.g. .svelte/.vue/.mdx) are invisible no
///   matter how good the target language's extractor is;
/// - Rust `usage` extraction covers file-local constants only.
///
/// Until a per-language, per-kind coverage certification exists, the honest
/// ceiling for a fresh, supported, non-truncated, nothing-suppressed empty is
/// `partial_coverage` (false negatives over false positives).
fn empty_result_trust(
    service: &crate::language_service::LanguageService,
    path: Option<&str>,
    queried_kinds: &[crate::tree_sitter::SymbolRelationshipType],
    returned: usize,
    truncated: bool,
    low_signal_suppressed: usize,
) -> &'static str {
    empty_result_trust_from_parts(
        &service.index_health_snapshot(),
        path,
        queried_kinds,
        returned,
        truncated,
        low_signal_suppressed,
    )
}

/// Track F — pure classification core of [`empty_result_trust`], separated so
/// the matrix is unit-testable without an `AppHandle` or a live index.
/// `_returned` and `_queried_kinds` are accepted for call-site uniformity (and
/// for a future per-kind coverage certification that could re-enable
/// `trustworthy_empty`); absence-trust is independent of how many rows
/// happened to be serialized (a truncated listing is already downgraded via
/// `truncated`).
fn empty_result_trust_from_parts(
    health: &crate::language_service::IndexHealthSnapshot,
    path: Option<&str>,
    _queried_kinds: &[crate::tree_sitter::SymbolRelationshipType],
    _returned: usize,
    truncated: bool,
    low_signal_suppressed: usize,
) -> &'static str {
    use crate::language_service::IndexHealthStatus;

    let capability = path.and_then(crate::tree_sitter::Language::capability_for_path);
    if path.is_some() && capability.is_none() {
        return "unsupported";
    }
    match health.status {
        IndexHealthStatus::Indexing | IndexHealthStatus::Checking => return "indexing",
        IndexHealthStatus::Stale | IndexHealthStatus::Partial => return "stale",
        IndexHealthStatus::Unknown | IndexHealthStatus::Error | IndexHealthStatus::Disabled | IndexHealthStatus::Stopping => return "unavailable",
        IndexHealthStatus::Fresh => {}
    }
    if health.stale_files > 0 || health.missing_files > 0 {
        return "stale";
    }
    // Suppressed low-signal edges mean the serialized view is not the full
    // known set; this forces `partial_coverage` even if a stronger claim were
    // ever re-enabled for the fresh/supported path below.
    if truncated || low_signal_suppressed > 0 {
        return "partial_coverage";
    }
    // Fresh index, nothing truncated, nothing suppressed, and (when a path is
    // present) a supported language. Even here the honest ceiling is
    // `partial_coverage`: relationship extraction is not exhaustive (macro
    // token trees, cross-language callers in unindexed files, file-local-only
    // usage edges — see the type-level doc comment). `trustworthy_empty` is
    // reserved for a future per-kind coverage certification.
    "partial_coverage"
}

fn symbol_outline_diagnostics(path: &str, total_symbols: usize) -> Vec<String> {
    let mut diagnostics = symbol_language_diagnostics(Some(path), usize::MAX);
    if total_symbols == 0 && crate::tree_sitter::Language::capability_for_path(path).is_some() {
        diagnostics.push(
            "No indexed symbols are available for this file. For partial languages this may be expected; otherwise confirm the index is fresh or fall back to read_file_range.".to_string(),
        );
    }
    diagnostics
}

fn paginate_tool_results<T>(items: Vec<T>, offset: usize, limit: usize) -> (Vec<T>, bool, usize) {
    let total_available = items.len();
    let has_more = total_available > offset.saturating_add(limit);
    let page = items.into_iter().skip(offset).take(limit).collect();
    (page, has_more, total_available)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    crate::utils::truncate_chars(value, max_chars)
}

fn symbol_inventory_entry_to_json(
    symbol: &crate::tree_sitter::Symbol,
    child_count: usize,
    include_docstrings: bool,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": symbol.id,
        "name": symbol.name,
        "qualified_name": symbol.qualified_name,
        "symbol_type": symbol.symbol_type.to_string(),
        "signature": symbol
            .signature
            .as_ref()
            .map(|signature| truncate_chars(signature, SYMBOL_TEXT_PREVIEW_CHARS)),
        "line_range": {
            "start_line": model_line(symbol.range.start.line),
            "end_line": model_line(symbol.range.end.line),
        },
        "range": {
            "start": {
                "line": model_line(symbol.range.start.line),
                "character": symbol.range.start.character,
            },
            "end": {
                "line": model_line(symbol.range.end.line),
                "character": symbol.range.end.character,
            }
        },
        "parent_id": symbol.parent_id,
        "child_count": child_count,
    });

    if include_docstrings {
        value["docstring"] = serde_json::json!(symbol
            .docstring
            .as_ref()
            .map(|docstring| truncate_chars(docstring, SYMBOL_TEXT_PREVIEW_CHARS)));
    }

    value
}

fn symbol_inventory_summary(symbols: &[crate::tree_sitter::Symbol]) -> serde_json::Value {
    let mut by_type = BTreeMap::<String, usize>::new();
    let mut top_level_symbols = 0usize;
    let mut symbols_with_children = 0usize;
    let mut child_counts = HashMap::<String, usize>::new();

    for symbol in symbols {
        *by_type.entry(symbol.symbol_type.to_string()).or_default() += 1;
        if symbol.parent_id.is_none() {
            top_level_symbols += 1;
        }
        if let Some(parent_id) = symbol.parent_id.as_ref() {
            *child_counts.entry(parent_id.clone()).or_default() += 1;
        }
    }

    for symbol in symbols {
        if child_counts.get(&symbol.id).copied().unwrap_or_default() > 0 {
            symbols_with_children += 1;
        }
    }

    serde_json::json!({
        "total_symbols": symbols.len(),
        "top_level_symbols": top_level_symbols,
        "symbols_with_children": symbols_with_children,
        "by_type": by_type,
    })
}

fn symbol_inventory_entries(
    symbols: &[crate::tree_sitter::Symbol],
    max_symbols: usize,
    include_docstrings: bool,
) -> Vec<serde_json::Value> {
    let mut child_counts = HashMap::<String, usize>::new();
    for symbol in symbols {
        if let Some(parent_id) = symbol.parent_id.as_ref() {
            *child_counts.entry(parent_id.clone()).or_default() += 1;
        }
    }

    let mut sorted = symbols.to_vec();
    sorted.sort_by_key(|symbol| (symbol.range.start.line, symbol.range.start.character));
    sorted
        .into_iter()
        .take(max_symbols)
        .map(|symbol| {
            let child_count = child_counts.get(&symbol.id).copied().unwrap_or_default();
            symbol_inventory_entry_to_json(&symbol, child_count, include_docstrings)
        })
        .collect()
}

fn select_outline_symbols(
    symbols: &[crate::tree_sitter::Symbol],
    nested: bool,
    include_imports: bool,
    include_locals: bool,
    max_depth: usize,
) -> Vec<crate::tree_sitter::Symbol> {
    use crate::tree_sitter::SymbolType;

    let by_id = symbols
        .iter()
        .map(|symbol| (symbol.id.as_str(), symbol))
        .collect::<HashMap<_, _>>();

    symbols
        .iter()
        .filter(|symbol| include_imports || symbol.symbol_type != SymbolType::Import)
        .filter(|symbol| {
            let mut depth = 0usize;
            let mut parent_id = symbol.parent_id.as_deref();
            let mut inside_local_scope = false;
            let mut seen = HashSet::new();
            while let Some(id) = parent_id {
                if !seen.insert(id) {
                    break;
                }
                let Some(parent) = by_id.get(id) else {
                    break;
                };
                depth = depth.saturating_add(1);
                inside_local_scope |=
                    matches!(parent.symbol_type, SymbolType::Function | SymbolType::Method);
                parent_id = parent.parent_id.as_deref();
            }

            (nested || depth == 0)
                && (!nested || depth <= max_depth)
                && (include_locals || !inside_local_scope)
        })
        .cloned()
        .collect()
}

fn semantic_anchor_result_to_json(
    result: &crate::symbol_index::SemanticAnchorResult,
) -> serde_json::Value {
    semantic_anchor_to_json(
        &result.anchor,
        Some(result.score),
        result.matched_terms,
        result.total_terms,
    )
}

fn semantic_anchor_to_json(
    anchor: &crate::symbol_index::SemanticAnchor,
    score: Option<f32>,
    matched_terms: Option<usize>,
    total_terms: Option<usize>,
) -> serde_json::Value {
    serde_json::json!({
        "id": anchor.id,
        "file_path": anchor.file_path,
        "kind": anchor.kind,
        "value": anchor.value,
        "line": model_line(anchor.line),
        "character": anchor.character,
        "owner_symbol_id": anchor.owner_symbol_id,
        "target_file_path": anchor.target_file_path,
        "target_name": anchor.target_name,
        "target_symbol_id": anchor.target_symbol_id,
        // M5.14 Step 2 — reference-not-text: `file_path` + `line`/`character` above
        // locate the anchor; the caller reads that line on demand rather than
        // receiving a stored snippet inline.
        "confidence": anchor.confidence,
        "score": score,
        // Track H — term coverage for the term-based anchor query modes
        // (`all_terms`/`any_terms`); `null` in `phrase` mode where term
        // accounting does not apply.
        "matched_terms": matched_terms,
        "total_terms": total_terms,
    })
}

fn symbol_reference_resolution_json(
    reference: &crate::symbol_index::SymbolReference,
) -> serde_json::Value {
    let resolved = reference.target_symbol_id.is_some()
        || reference.target_symbol.is_some()
        || reference.relationship_type == crate::tree_sitter::SymbolRelationshipType::Import;
    let mut value = relationship_resolution_json(
        reference.resolution_strategy.as_deref(),
        reference.resolution_confidence,
        resolved,
        reference.relationship_type,
        reference.receiver_type.as_deref(),
        reference.receiver_is_self,
    );
    value["import_path"] = serde_json::json!(reference.import_path.as_deref());
    value["imported_name"] = serde_json::json!(reference.imported_name.as_deref());
    value
}

fn relationship_resolution_json(
    stored_strategy: Option<&str>,
    stored_confidence: Option<f32>,
    resolved: bool,
    relationship_type: crate::tree_sitter::SymbolRelationshipType,
    receiver_type: Option<&str>,
    receiver_is_self: bool,
) -> serde_json::Value {
    let (strategy, confidence_score) = if let Some(strategy) = stored_strategy {
        (strategy, stored_confidence)
    } else if relationship_type == crate::tree_sitter::SymbolRelationshipType::Import {
        ("resolved_file_path", Some(0.9))
    } else if resolved {
        // Pre-provenance index rows can still contain a resolved target id. Do not
        // silently claim high confidence when the resolver strategy is unknown.
        ("legacy_resolved", None)
    } else {
        ("unresolved", None)
    };
    let confidence = match confidence_score {
        Some(score) if score >= 0.9 => "high",
        Some(score) if score >= 0.7 => "medium",
        Some(_) => "low",
        None if resolved => "unknown",
        None => "none",
    };

    serde_json::json!({
        "strategy": strategy,
        "confidence": confidence,
        // f32 scores serialize with float noise (0.95 -> 0.949999988...);
        // round to keep the model-facing JSON clean.
        "confidence_score": confidence_score
            .map(|score| (f64::from(score) * 1000.0).round() / 1000.0),
        "resolved": resolved,
        "receiver_type": receiver_type,
        "receiver_is_self": receiver_is_self,
    })
}

fn relationship_observation_json(
    observation_kind: crate::symbol_index::RelationshipObservationKind,
    source_file: &str,
    line: u32,
) -> serde_json::Value {
    serde_json::json!({
        "kind": observation_kind.as_str(),
        "confidence": "high",
        "confidence_score": 1.0,
        "source_file": source_file,
        "line": model_line(line),
    })
}

/// Track L — generic target names that make an UNRESOLVED reference edge
/// low-signal. Curated for reference-graph relevance (ubiquitous stdlib/runtime
/// helpers across the indexed languages); deliberately independent of the
/// search-side generic-term list, which serves a different purpose (query
/// ranking) and stays private to `symbol_index::search`.
const REFERENCE_GENERIC_TARGETS: &[&str] = &[
    "len",
    "clone",
    "push",
    "new",
    "get",
    "set",
    "insert",
    "remove",
    "map",
    "unwrap",
    "expect",
    "into",
    "from",
    "to_string",
    "format",
    "print",
    "println",
    "write",
    "read",
    "next",
    "iter",
    "collect",
    "join",
    "split",
    "parse",
    "clone_from",
    "default",
    "as_ref",
    "as_str",
    "is_empty",
    "contains",
    "send",
    "recv",
    "spawn",
    "lock",
    "await",
    "then",
    "catch",
    "log",
    "error",
    "warn",
    "info",
    "debug",
];

/// Track L — same "resolved" definition the serialized `resolution` block uses
/// (`symbol_reference_resolution_json`): a stored target id or symbol, or an
/// `import` edge whose target is a resolved file path.
fn reference_is_resolved(reference: &crate::symbol_index::SymbolReference) -> bool {
    reference.target_symbol_id.is_some()
        || reference.target_symbol.is_some()
        || reference.relationship_type == crate::tree_sitter::SymbolRelationshipType::Import
}

/// Track L — returns `true` when a reference edge is LOW signal: unresolved
/// (no target symbol id AND no target symbol) with a generic or very short
/// (< 3 chars) target name, unless the relationship is structurally meaningful
/// on its own (`import`/`implements`/`extends`). Suppression built on this is
/// presentation-only — the store keeps every observation.
fn classify_reference_signal(reference: &crate::symbol_index::SymbolReference) -> bool {
    if reference.target_symbol_id.is_some() || reference.target_symbol.is_some() {
        return false;
    }
    if matches!(
        reference.relationship_type,
        crate::tree_sitter::SymbolRelationshipType::Import
            | crate::tree_sitter::SymbolRelationshipType::Implements
            | crate::tree_sitter::SymbolRelationshipType::Extends
    ) {
        return false;
    }
    let normalized = reference.target_name.trim().to_ascii_lowercase();
    normalized.chars().count() < 3 || REFERENCE_GENERIC_TARGETS.contains(&normalized.as_str())
}

/// Track L — presentation-only suppression of low-signal edges from an already
/// DEDUPED reference group. Returns the kept edges and the number suppressed
/// (both counts are post-dedupe: one per distinct edge, not per raw
/// observation). With `include_low_signal` the input passes through untouched.
fn partition_low_signal_references(
    references: Vec<crate::symbol_index::SymbolReference>,
    include_low_signal: bool,
) -> (Vec<crate::symbol_index::SymbolReference>, usize) {
    if include_low_signal {
        return (references, 0);
    }
    let before = references.len();
    let kept = references
        .into_iter()
        .filter(|reference| !classify_reference_signal(reference))
        .collect::<Vec<_>>();
    let suppressed = before - kept.len();
    (kept, suppressed)
}

/// Track L — rank a reference group for presentation: resolved edges first,
/// then descending resolution confidence, then file path and line, then
/// target name and source symbol id.
///
/// The comparator is a TOTAL order over deduped edges (the dedupe key is
/// (source id, target_name, kind, line), and file path is derived from the
/// source id), so ranking — and therefore `offset`-based pagination — is
/// deterministic regardless of store order.
fn rank_reference_group(references: &mut [crate::symbol_index::SymbolReference]) {
    references.sort_by(|left, right| {
        reference_is_resolved(right)
            .cmp(&reference_is_resolved(left))
            .then_with(|| {
                right
                    .resolution_confidence
                    .unwrap_or(0.0)
                    .total_cmp(&left.resolution_confidence.unwrap_or(0.0))
            })
            .then_with(|| {
                left.source_symbol
                    .file_path
                    .cmp(&right.source_symbol.file_path)
            })
            .then_with(|| left.line.cmp(&right.line))
            .then_with(|| left.target_name.cmp(&right.target_name))
            .then_with(|| left.source_symbol.id.cmp(&right.source_symbol.id))
    });
}

/// Track L — turn per-relationship-kind reference groups (already deduped)
/// into their serialized form: suppress low-signal edges (unless
/// `include_low_signal`), rank each group (resolved first, confidence desc,
/// then file/line/target/id — a total order), page each group to
/// `[offset, offset + limit)` of its ranked post-suppression list, and account
/// every kept edge into the direction total and per-kind totals. Groups fully
/// emptied by suppression or paging are dropped. Suppression counts are
/// post-dedupe and pre-paging: one per distinct edge, never per raw
/// observation.
///
/// `offset` indexes the ranked post-suppression list per relationship group;
/// pages are stable only while the index is unchanged.
fn serialize_reference_groups(
    groups: BTreeMap<String, Vec<crate::symbol_index::SymbolReference>>,
    include_low_signal: bool,
    offset: usize,
    limit: usize,
    symbol_registry: &mut BTreeMap<String, serde_json::Value>,
    suppressed: &mut usize,
    direction_total: &mut usize,
    relationship_totals: &mut BTreeMap<String, usize>,
) -> BTreeMap<String, Vec<serde_json::Value>> {
    groups
        .into_iter()
        .filter_map(|(relationship_type, references)| {
            let (mut kept, group_suppressed) =
                partition_low_signal_references(references, include_low_signal);
            *suppressed += group_suppressed;
            if kept.is_empty() {
                return None;
            }
            rank_reference_group(&mut kept);
            let page_references = kept
                .iter()
                .skip(offset)
                .take(limit)
                .collect::<Vec<_>>();
            for reference in &page_references {
                register_reference_symbols(symbol_registry, reference);
            }
            let page = page_references
                .into_iter()
                .map(symbol_reference_to_json)
                .collect::<Vec<_>>();
            if page.is_empty() {
                return None;
            }
            *direction_total += page.len();
            *relationship_totals
                .entry(relationship_type.clone())
                .or_default() += page.len();
            Some((relationship_type, page))
        })
        .collect()
}

fn register_reference_symbols(
    registry: &mut BTreeMap<String, serde_json::Value>,
    reference: &crate::symbol_index::SymbolReference,
) {
    registry
        .entry(reference.source_symbol.id.clone())
        .or_insert_with(|| symbol_to_json(&reference.source_symbol));
    if let Some(target) = &reference.target_symbol {
        registry
            .entry(target.id.clone())
            .or_insert_with(|| symbol_to_json(target));
    }
}

/// Reconstruct a human-readable observed qualified target from qualifier
/// segments and the terminal name, e.g. `["crate", "store", "SymbolStore"]` +
/// `"new"` → `"crate::store::SymbolStore::new"`. Returns `None` when there are
/// no qualifier segments (bare or receiver calls — the terminal name alone is
/// already in `target_name`).
fn build_observed_qualified_target(
    qualifier_segments: &Option<Vec<String>>,
    terminal: &str,
) -> Option<String> {
    let segments = qualifier_segments.as_ref()?;
    if segments.is_empty() {
        return None;
    }
    let mut joined = segments.join("::");
    joined.push_str("::");
    joined.push_str(terminal);
    Some(joined)
}

fn symbol_reference_to_json(reference: &crate::symbol_index::SymbolReference) -> serde_json::Value {
    let observed_qualified_target =
        build_observed_qualified_target(&reference.qualifier_segments, &reference.target_name);
    serde_json::to_value(crate::symbol_wire::WireRelationshipEdge {
        source_symbol_id: reference.source_symbol.id.clone(),
        target_symbol_id: reference.target_symbol_id.clone(),
        target_name: reference.target_name.clone(),
        relationship_type: reference.relationship_type.to_string(),
        direction: None,
        traversal_direction: None,
        depth: None,
        line: model_line(reference.line),
        resolved: Some(reference.target_symbol_id.is_some()),
        cost: None,
        effective_confidence: None,
        observation: relationship_observation_json(
            reference.observation_kind,
            &reference.source_symbol.file_path,
            reference.line,
        ),
        resolution: symbol_reference_resolution_json(reference),
        byte_offset: reference.byte_offset,
        qualifier_segments: reference.qualifier_segments.clone(),
        call_form: reference.call_form.clone(),
        observed_qualified_target,
        unresolved_reason: reference.unresolved_reason.clone(),
    })
    .expect("wire relationship edge must serialize")
}

fn symbol_trace_edge_to_json(edge: &crate::language_service::SymbolTraceEdge) -> serde_json::Value {
    let resolution = relationship_resolution_json(
        edge.resolution_strategy.as_deref(),
        edge.resolution_confidence,
        edge.resolved,
        edge.relationship_type,
        edge.receiver_type.as_deref(),
        edge.receiver_is_self,
    );
    let observed_qualified_target =
        build_observed_qualified_target(&edge.qualifier_segments, &edge.target_name);
    serde_json::to_value(crate::symbol_wire::WireRelationshipEdge {
        source_symbol_id: edge.source_symbol.id.clone(),
        target_symbol_id: edge.target_symbol.as_ref().map(|symbol| symbol.id.clone()),
        target_name: edge.target_name.clone(),
        relationship_type: edge.relationship_type.to_string(),
        direction: Some(edge.direction.as_str().to_string()),
        traversal_direction: None,
        depth: Some(edge.depth),
        line: model_line(edge.line),
        resolved: Some(edge.resolved),
        cost: None,
        effective_confidence: None,
        observation: relationship_observation_json(
            edge.observation_kind,
            &edge.source_symbol.file_path,
            edge.line,
        ),
        resolution,
        byte_offset: edge.byte_offset,
        qualifier_segments: edge.qualifier_segments.clone(),
        call_form: edge.call_form.clone(),
        observed_qualified_target,
        unresolved_reason: edge.unresolved_reason.clone(),
    })
    .expect("wire trace edge must serialize")
}

fn symbol_path_edge_to_json(edge: &crate::language_service::SymbolPathEdge) -> serde_json::Value {
    serde_json::to_value(crate::symbol_wire::WireRelationshipEdge {
        source_symbol_id: edge.source_symbol.id.clone(),
        target_symbol_id: edge.target_symbol.as_ref().map(|symbol| symbol.id.clone()),
        target_name: edge.target_name.clone(),
        relationship_type: edge.relationship_type.to_string(),
        direction: None,
        traversal_direction: Some(edge.traversal_direction.as_str().to_string()),
        depth: None,
        line: model_line(edge.line),
        resolved: Some(edge.target_symbol.is_some()),
        cost: Some(edge.cost),
        effective_confidence: Some(edge.effective_confidence),
        observation: relationship_observation_json(
            edge.observation_kind,
            &edge.source_symbol.file_path,
            edge.line,
        ),
        resolution: relationship_resolution_json(
            edge.resolution_strategy.as_deref(),
            edge.resolution_confidence,
            edge.target_symbol.is_some(),
            edge.relationship_type,
            edge.receiver_type.as_deref(),
            edge.receiver_is_self,
        ),
        byte_offset: edge.byte_offset,
        qualifier_segments: edge.qualifier_segments.clone(),
        call_form: edge.call_form.clone(),
        observed_qualified_target: build_observed_qualified_target(
            &edge.qualifier_segments,
            &edge.target_name,
        ),
        unresolved_reason: edge.unresolved_reason.clone(),
    })
    .expect("wire path edge must serialize")
}

fn symbol_query_edge_to_json(
    edge: &crate::language_service::SymbolTraceEdge,
    seed_id: &str,
) -> serde_json::Value {
    let observed_qualified_target =
        build_observed_qualified_target(&edge.qualifier_segments, &edge.target_name);
    let mut value =
        serde_json::to_value(crate::symbol_wire::WireRelationshipEdge {
            source_symbol_id: edge.source_symbol.id.clone(),
            target_symbol_id: edge.target_symbol.as_ref().map(|symbol| symbol.id.clone()),
            target_name: edge.target_name.clone(),
            relationship_type: edge.relationship_type.to_string(),
            direction: None,
            traversal_direction: Some(edge.direction.as_str().to_string()),
            depth: Some(edge.depth),
            line: model_line(edge.line),
            resolved: Some(edge.resolved),
            cost: None,
            effective_confidence: None,
            observation: relationship_observation_json(
                edge.observation_kind,
                &edge.source_symbol.file_path,
                edge.line,
            ),
            resolution: relationship_resolution_json(
                edge.resolution_strategy.as_deref(),
                edge.resolution_confidence,
                edge.resolved,
                edge.relationship_type,
                edge.receiver_type.as_deref(),
                edge.receiver_is_self,
            ),
            byte_offset: edge.byte_offset,
            qualifier_segments: edge.qualifier_segments.clone(),
            call_form: edge.call_form.clone(),
            observed_qualified_target,
            unresolved_reason: edge.unresolved_reason.clone(),
        })
        .expect("wire query edge must serialize");
    if let Some(map) = value.as_object_mut() {
        map.insert(
            "seed_id".to_string(),
            serde_json::Value::String(seed_id.to_string()),
        );
    }
    value
}

fn trace_edge_effective_confidence(edge: &crate::language_service::SymbolTraceEdge) -> f32 {
    edge.resolution_confidence
        .unwrap_or(if edge.resolved { 0.75 } else { 0.0 })
        .clamp(0.0, 1.0)
}

fn related_symbol_to_json(related: &crate::language_service::RelatedSymbol) -> serde_json::Value {
    serde_json::json!({
        "symbol": symbol_to_json(&related.symbol),
        "relationship": related.relationship,
        "evidence": related_symbol_evidence_json(&related.relationship),
        "reason": related.reason,
        "score": related.score,
        "distance": related.distance,
    })
}

fn related_symbol_evidence_json(relationship: &str) -> serde_json::Value {
    let (kind, structural, confidence) = if relationship == "lexical_similarity" {
        ("identifier_token_overlap", false, "heuristic")
    } else if relationship.starts_with("incoming_") || relationship.starts_with("outgoing_") {
        ("graph_relationship", true, "high")
    } else {
        ("graph_context", true, "medium")
    };

    serde_json::json!({
        "kind": kind,
        "structural": structural,
        "confidence": confidence,
    })
}

fn relationship_type_values() -> Vec<crate::tree_sitter::SymbolRelationshipType> {
    vec![
        crate::tree_sitter::SymbolRelationshipType::Call,
        crate::tree_sitter::SymbolRelationshipType::Import,
        crate::tree_sitter::SymbolRelationshipType::Export,
        crate::tree_sitter::SymbolRelationshipType::Extends,
        crate::tree_sitter::SymbolRelationshipType::Implements,
        crate::tree_sitter::SymbolRelationshipType::Usage,
        crate::tree_sitter::SymbolRelationshipType::UsesType,
        crate::tree_sitter::SymbolRelationshipType::Handles,
    ]
}

fn parse_relationship_types_arg(
    args: &HashMap<String, serde_json::Value>,
) -> Result<Vec<crate::tree_sitter::SymbolRelationshipType>, String> {
    if let Some(kind) = get_str_arg(args, &["relationship", "relationship_type", "kind"]) {
        return Ok(vec![kind.parse()?]);
    }

    let values = get_string_array_arg(
        args,
        &[
            "relationships",
            "relationship_types",
            "relationship_kinds",
            "kinds",
        ],
    );
    let Some(values) = values else {
        return Ok(relationship_type_values());
    };

    let mut parsed = Vec::new();
    for value in values {
        parsed.push(value.parse()?);
    }
    if parsed.is_empty() {
        Ok(relationship_type_values())
    } else {
        Ok(parsed)
    }
}

/// Track H — wire name for an anchor query mode (`AnchorQueryMode` lives in
/// the store layer and has no serializer of its own).
fn anchor_query_mode_name(mode: crate::symbol_index::AnchorQueryMode) -> &'static str {
    match mode {
        crate::symbol_index::AnchorQueryMode::Phrase => "phrase",
        crate::symbol_index::AnchorQueryMode::AllTerms => "all_terms",
        crate::symbol_index::AnchorQueryMode::AnyTerms => "any_terms",
    }
}

/// Track H — parse the optional `mode` argument for semantic_anchor_search.
/// Missing means `phrase` (today's behavior); an unknown value is an explicit
/// error listing the valid modes rather than a silent default.
fn parse_anchor_query_mode_arg(
    args: &HashMap<String, serde_json::Value>,
) -> Result<crate::symbol_index::AnchorQueryMode, String> {
    let Some(raw) = get_str_arg(args, &["mode"]) else {
        return Ok(crate::symbol_index::AnchorQueryMode::Phrase);
    };
    crate::symbol_index::AnchorQueryMode::parse(&raw).ok_or_else(|| {
        format!(
            "unknown semantic_anchor_search mode '{raw}'; expected one of: phrase, all_terms, any_terms"
        )
    })
}

fn parse_symbol_trace_direction_arg(
    args: &HashMap<String, serde_json::Value>,
) -> Result<crate::language_service::SymbolTraceDirection, String> {
    let Some(direction) = get_str_arg(args, &["direction"]) else {
        return Ok(crate::language_service::SymbolTraceDirection::Both);
    };

    match direction.to_ascii_lowercase().as_str() {
        "incoming" | "inbound" | "in" => {
            Ok(crate::language_service::SymbolTraceDirection::Incoming)
        }
        "outgoing" | "outbound" | "out" => {
            Ok(crate::language_service::SymbolTraceDirection::Outgoing)
        }
        "both" => Ok(crate::language_service::SymbolTraceDirection::Both),
        _ => Err(format!(
            "unknown symbol_trace direction '{}'; expected incoming, outgoing, or both",
            direction
        )),
    }
}

fn is_reference_expansion_symbol(symbol: &crate::tree_sitter::Symbol) -> bool {
    matches!(
        symbol.symbol_type,
        crate::tree_sitter::SymbolType::Function
            | crate::tree_sitter::SymbolType::Method
            | crate::tree_sitter::SymbolType::Class
            | crate::tree_sitter::SymbolType::Struct
            | crate::tree_sitter::SymbolType::Interface
            | crate::tree_sitter::SymbolType::Type
            | crate::tree_sitter::SymbolType::Enum
            | crate::tree_sitter::SymbolType::Trait
            | crate::tree_sitter::SymbolType::Impl
            | crate::tree_sitter::SymbolType::Module
    )
}

#[derive(Default)]
struct ImpactFileAccumulator {
    score: u32,
    reasons: Vec<String>,
    suggested_ranges: Vec<serde_json::Value>,
    evidence_paths: Vec<Vec<serde_json::Value>>,
}

impl ImpactFileAccumulator {
    fn add_reason(&mut self, reason: String) {
        if !self.reasons.iter().any(|existing| existing == &reason) {
            self.reasons.push(reason);
        }
    }

    fn add_range(&mut self, range: serde_json::Value) {
        if self.suggested_ranges.len() < 6 {
            self.suggested_ranges.push(range);
        }
    }

    fn add_path(&mut self, path: Vec<serde_json::Value>) {
        if !path.is_empty() && self.evidence_paths.len() < 4 {
            self.evidence_paths.push(path);
        }
    }
}

fn impact_relationship_score(relationship_type: crate::tree_sitter::SymbolRelationshipType) -> u32 {
    match relationship_type {
        crate::tree_sitter::SymbolRelationshipType::Handles => 92,
        crate::tree_sitter::SymbolRelationshipType::Extends
        | crate::tree_sitter::SymbolRelationshipType::Implements => 88,
        crate::tree_sitter::SymbolRelationshipType::Call => 84,
        crate::tree_sitter::SymbolRelationshipType::Usage => 76,
        crate::tree_sitter::SymbolRelationshipType::UsesType => 72,
        crate::tree_sitter::SymbolRelationshipType::Export => 68,
        crate::tree_sitter::SymbolRelationshipType::Import => 60,
        crate::tree_sitter::SymbolRelationshipType::Contains
        | crate::tree_sitter::SymbolRelationshipType::ReadsEnv => 48,
    }
}

fn transitive_impact_score(edge: &crate::language_service::SymbolTraceEdge) -> u32 {
    let confidence = edge
        .resolution_confidence
        .unwrap_or(if edge.resolved { 0.75 } else { 0.4 })
        .clamp(0.0, 1.0);
    let confidence_factor = 0.6 + (confidence * 0.4);
    let depth_penalty = edge.depth.saturating_sub(1) as u32 * 12;
    ((impact_relationship_score(edge.relationship_type) as f32 * confidence_factor).round() as u32)
        .saturating_sub(depth_penalty)
        .max(20)
}

fn compact_impact_hop_json(edge: &crate::language_service::SymbolTraceEdge) -> serde_json::Value {
    serde_json::json!({
        "from": {
            "id": edge.source_symbol.id,
            "name": edge.source_symbol.name,
            "file_path": edge.source_symbol.file_path,
        },
        "to": edge.target_symbol.as_ref().map(|symbol| serde_json::json!({
            "id": symbol.id,
            "name": symbol.name,
            "file_path": symbol.file_path,
        })),
        "relationship_type": edge.relationship_type.to_string(),
        "line": model_line(edge.line),
        "observation": relationship_observation_json(
            edge.observation_kind,
            &edge.source_symbol.file_path,
            edge.line,
        ),
        "resolution": relationship_resolution_json(
            edge.resolution_strategy.as_deref(),
            edge.resolution_confidence,
            edge.resolved,
            edge.relationship_type,
            edge.receiver_type.as_deref(),
            edge.receiver_is_self,
        ),
    })
}

fn build_incoming_impact_path(
    source_symbol_id: &str,
    seed_symbol_id: &str,
    edge_by_source: &HashMap<String, crate::language_service::SymbolTraceEdge>,
    max_depth: usize,
) -> Vec<serde_json::Value> {
    let mut path = Vec::new();
    let mut current = source_symbol_id;
    let mut seen = HashSet::new();

    while current != seed_symbol_id && path.len() < max_depth && seen.insert(current.to_string()) {
        let Some(edge) = edge_by_source.get(current) else {
            break;
        };
        let Some(target) = edge.target_symbol.as_ref() else {
            break;
        };
        path.push(compact_impact_hop_json(edge));
        current = &target.id;
    }

    if current == seed_symbol_id {
        path
    } else {
        Vec::new()
    }
}

fn is_probable_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("/test/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
        || lower.starts_with("test/")
        || lower.starts_with("tests/")
        || lower.starts_with("__tests__/")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.ends_with("_test.rs")
}

fn is_impact_skip_path(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(
            part,
            ".git" | ".zblade" | "node_modules" | "target" | "dist" | "build" | ".next"
        )
    })
}

fn related_test_files_for_paths(
    workspace_root: &Path,
    paths: &[String],
    limit: usize,
) -> Vec<serde_json::Value> {
    let mut seen = HashSet::new();
    let stems = paths
        .iter()
        .filter_map(|path| {
            Path::new(path)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(|stem| stem.to_ascii_lowercase())
        })
        .collect::<Vec<_>>();
    let evidence_tokens = stems
        .iter()
        .flat_map(|stem| test_discovery_tokens(stem))
        .collect::<HashSet<_>>();
    let mut ranked = Vec::new();

    for entry in WalkDir::new(workspace_root)
        .follow_links(false)
        .max_depth(8)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(workspace_root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        if is_impact_skip_path(&rel) || !is_probable_test_path(&rel) || !seen.insert(rel.clone()) {
            continue;
        }
        let normalized_stem = normalized_test_stem(&rel);
        let exact_stem = stems.iter().find(|stem| **stem == normalized_stem);
        let overlap = test_discovery_tokens(&rel)
            .intersection(&evidence_tokens)
            .count();
        let score = if exact_stem.is_some() {
            100usize
        } else {
            overlap.saturating_mul(12)
        };
        if score < 12 {
            continue;
        }
        let reason = exact_stem.map_or_else(
            || format!("Test path shares {overlap} distinctive token(s) with impacted files"),
            |stem| format!("Test filename matches impacted source stem `{stem}`"),
        );
        ranked.push((score, rel, reason));
    }

    ranked.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    ranked
        .into_iter()
        .take(limit)
        .map(|(score, path, reason)| serde_json::json!({
            "path": path,
            "reason": reason,
            "score": score,
        }))
        .collect()
}

fn normalized_test_stem(path: &str) -> String {
    let file = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_ascii_lowercase();
    let without_extension = file.rsplit_once('.').map_or(file.as_str(), |(stem, _)| stem);
    let without_test_suffix = without_extension
        .strip_suffix(".test")
        .or_else(|| without_extension.strip_suffix(".spec"))
        .or_else(|| without_extension.strip_suffix(".e2e"))
        .or_else(|| without_extension.strip_suffix("_test"))
        .unwrap_or(without_extension);
    without_test_suffix
        .strip_prefix("test_")
        .unwrap_or(without_test_suffix)
        .to_string()
}

fn test_discovery_tokens(value: &str) -> HashSet<String> {
    const NOISE: &[&str] = &[
        "src", "lib", "test", "tests", "spec", "e2e", "build", "index", "main", "mod",
    ];
    value
        .split(|character: char| !character.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|token| token.len() >= 3 && !NOISE.contains(&token.as_str()))
        .collect()
}

fn impact_risk_level(
    impacted_file_count: usize,
    reference_count: usize,
    test_count: usize,
) -> String {
    if impacted_file_count >= 8 || reference_count >= 16 {
        "high".to_string()
    } else if impacted_file_count >= 3 || reference_count >= 4 || test_count == 0 {
        "medium".to_string()
    } else {
        "low".to_string()
    }
}

fn impact_confidence(index_fresh: bool, symbol_count: usize, impacted_file_count: usize) -> String {
    if index_fresh && symbol_count > 0 && impacted_file_count > 0 {
        "high".to_string()
    } else if symbol_count > 0 || impacted_file_count > 0 {
        "medium".to_string()
    } else {
        "low".to_string()
    }
}

/// Track E — shared unknown-ID rejection for every ID-taking symbol tool. An
/// unknown ID must never degrade into a "symbol not found" shrug or an empty
/// graph: the actionable error tells the model how to obtain a real ID and
/// forbids synthesizing one.
fn require_symbol_by_id(
    service: &crate::language_service::LanguageService,
    symbol_id: &str,
) -> Result<crate::tree_sitter::Symbol, String> {
    match service.get_symbol(symbol_id) {
        Ok(Some(symbol)) => Ok(symbol),
        Ok(None) => Err(format!(
            "The symbol ID '{symbol_id}' is not present in the current index. Run symbol_search or symbol_outline and copy an exact returned ID; do not synthesize one from a path or name."
        )),
        Err(err) => Err(err.to_string()),
    }
}

fn resolve_symbol_from_graph_args(
    workspace_root: &Path,
    service: &crate::language_service::LanguageService,
    args: &HashMap<String, serde_json::Value>,
) -> Result<crate::tree_sitter::Symbol, String> {
    if let Some(symbol_id) = get_str_arg(args, &["symbol_id", "id"]) {
        return require_symbol_by_id(service, &symbol_id);
    }

    let Some(file_path) = get_str_arg(args, &["path", "file", "file_path"]) else {
        return Err("symbol relationship tools require 'symbol_id' or 'path'".to_string());
    };
    let file_path = symbol_path_arg(workspace_root, &file_path)?;
    let qualified_name = get_str_arg(args, &["qualified_name"]);
    let name = get_str_arg(args, &["name", "query"]);
    if qualified_name.is_none() && name.is_none() {
        return Err(
            "symbol relationship tools require 'name' or 'qualified_name' when resolving by path"
                .to_string(),
        );
    }

    let symbols = service
        .get_file_symbols(&file_path)
        .map_err(|err| err.to_string())?;
    symbols
        .into_iter()
        .find(|symbol| {
            qualified_name
                .as_ref()
                .map(|value| &symbol.qualified_name == value)
                .unwrap_or(false)
                || name
                    .as_ref()
                    .map(|value| &symbol.name == value)
                    .unwrap_or(false)
        })
        // Track E — a path+name miss is a different claim than an unknown ID:
        // the file is indexed but holds no symbol with that name.
        .ok_or_else(|| {
            let selector = qualified_name.or(name).unwrap_or_default();
            format!(
                "No symbol named '{selector}' exists in '{file_path}' in the current index. Run symbol_outline on that file to list its indexed symbols, or symbol_search to locate it elsewhere."
            )
        })
}

fn resolve_symbol_path_endpoint(
    workspace_root: &Path,
    service: &crate::language_service::LanguageService,
    args: &HashMap<String, serde_json::Value>,
    prefix: &str,
) -> Result<crate::tree_sitter::Symbol, String> {
    let mut endpoint_args = HashMap::new();
    for (suffix, generic) in [
        ("symbol_id", "symbol_id"),
        ("path", "path"),
        ("file_path", "file_path"),
        ("qualified_name", "qualified_name"),
        ("name", "name"),
    ] {
        if let Some(value) = args.get(&format!("{prefix}_{suffix}")) {
            endpoint_args.insert(generic.to_string(), value.clone());
        }
    }

    if !endpoint_args.is_empty() {
        // Track E — keep the endpoint context on the shared resolution errors
        // so a symbol_path failure names which side (source/target) failed.
        return resolve_symbol_from_graph_args(workspace_root, service, &endpoint_args)
            .map_err(|err| format!("{prefix}: {err}"));
    }

    let query = get_str_arg(args, &[prefix])
        .ok_or_else(|| format!("symbol_path requires a {prefix} selector"))?;
    let results = service
        .search_symbols_filtered(&query, None, None, 8)
        .map_err(|error| error.to_string())?;
    if results.is_empty() {
        return Err(format!("no {prefix} symbol matches `{query}`"));
    }

    let exact = results
        .iter()
        .filter(|result| {
            result.symbol.name.eq_ignore_ascii_case(&query)
                || result.symbol.qualified_name.eq_ignore_ascii_case(&query)
        })
        .collect::<Vec<_>>();
    if exact.len() == 1 {
        return Ok(exact[0].symbol.clone());
    }

    let ambiguous = if exact.len() > 1 {
        exact
    } else {
        let runner_up_is_close = results
            .get(1)
            .is_some_and(|runner_up| (results[0].score - runner_up.score).abs() < 0.12);
        if results.len() == 1 || !runner_up_is_close && results[0].score >= 0.8 {
            return Ok(results[0].symbol.clone());
        }
        results.iter().collect::<Vec<_>>()
    };
    let candidates = ambiguous
        .into_iter()
        .take(5)
        .map(|result| {
            format!(
                "{} ({}) in {}",
                result.symbol.qualified_name, result.symbol.symbol_type, result.symbol.file_path
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "ambiguous {prefix} symbol `{query}`; use {prefix}_symbol_id or {prefix}_path with {prefix}_name. Candidates: {candidates}"
    ))
}

fn compact_outline_nodes_for_parent(
    by_parent: &HashMap<Option<String>, Vec<crate::tree_sitter::Symbol>>,
    parent_id: Option<&str>,
    max_nodes: usize,
    max_depth: usize,
    depth: usize,
    emitted_nodes: &mut usize,
) -> Vec<serde_json::Value> {
    if *emitted_nodes >= max_nodes || depth >= max_depth {
        return Vec::new();
    }

    let mut symbols = by_parent
        .get(&parent_id.map(|id| id.to_string()))
        .cloned()
        .unwrap_or_default();
    symbols.sort_by_key(|symbol| (symbol.range.start.line, symbol.range.start.character));

    let mut nodes = Vec::new();
    for symbol in symbols {
        if *emitted_nodes >= max_nodes {
            break;
        }

        *emitted_nodes += 1;
        let child_count = by_parent
            .get(&Some(symbol.id.clone()))
            .map(Vec::len)
            .unwrap_or_default();
        let children = compact_outline_nodes_for_parent(
            by_parent,
            Some(&symbol.id),
            max_nodes,
            max_depth,
            depth + 1,
            emitted_nodes,
        );
        let children_returned = children.len();
        nodes.push(serde_json::json!({
            "id": symbol.id,
            "name": symbol.name,
            "qualified_name": symbol.qualified_name,
            "symbol_type": symbol.symbol_type.to_string(),
            "line_range": {
                "start_line": model_line(symbol.range.start.line),
                "end_line": model_line(symbol.range.end.line),
            },
            "child_count": child_count,
            "children": children,
            "children_truncated": child_count > children_returned,
        }));
    }

    nodes
}

const SYMBOL_SEARCH_CONNECTED_RESULT_CAP: usize = 10;
const SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP: usize = 3;

fn symbol_search_connected_preview(
    service: &crate::language_service::LanguageService,
    symbol: &crate::tree_sitter::Symbol,
) -> serde_json::Value {
    let mut incoming = Vec::new();
    let mut outgoing = Vec::new();
    let mut errors = Vec::new();
    let mut incoming_truncated = false;
    let mut outgoing_truncated = false;

    for relationship in relationship_type_values() {
        match service.get_symbol_graph(symbol, relationship, SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP)
        {
            Ok(graph) => {
                for reference in graph.incoming {
                    if incoming.len() >= SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP {
                        incoming_truncated = true;
                        break;
                    }
                    incoming.push(symbol_search_connection_json(&reference, "incoming"));
                }

                for reference in graph.outgoing {
                    if outgoing.len() >= SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP {
                        outgoing_truncated = true;
                        break;
                    }
                    outgoing.push(symbol_search_connection_json(&reference, "outgoing"));
                }
            }
            Err(err) => errors.push(serde_json::json!({
                "relationship_type": relationship.to_string(),
                "error": err.to_string(),
            })),
        }

        if incoming.len() >= SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP
            && outgoing.len() >= SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP
        {
            incoming_truncated = true;
            outgoing_truncated = true;
            break;
        }
    }

    serde_json::json!({
        "incoming": incoming,
        "outgoing": outgoing,
        "incoming_count_returned": incoming.len(),
        "outgoing_count_returned": outgoing.len(),
        "truncated": incoming_truncated || outgoing_truncated,
        "errors": errors,
    })
}

fn symbol_search_connection_json(
    reference: &crate::symbol_index::SymbolReference,
    direction: &str,
) -> serde_json::Value {
    let connected_symbol = if direction == "incoming" {
        Some(&reference.source_symbol)
    } else {
        reference.target_symbol.as_ref()
    };

    let mut value = serde_json::json!({
        "direction": direction,
        "relationship_type": reference.relationship_type.to_string(),
        "target_name": &reference.target_name,
        "target_symbol_id": &reference.target_symbol_id,
        "line": model_line(reference.line),
        "observation": relationship_observation_json(
            reference.observation_kind,
            &reference.source_symbol.file_path,
            reference.line,
        ),
        "resolution": symbol_reference_resolution_json(reference),
        "symbol": connected_symbol.map(|symbol| serde_json::json!({
            "id": &symbol.id,
            "name": &symbol.name,
            "qualified_name": &symbol.qualified_name,
            "symbol_type": symbol.symbol_type.to_string(),
            "file_path": &symbol.file_path,
            "line": model_line(symbol.range.start.line),
        })),
    });

    // Qualified Rust call observation fields.
    if let Some(offset) = reference.byte_offset {
        value["byte_offset"] = serde_json::json!(offset);
    }
    if let Some(segments) = &reference.qualifier_segments {
        if !segments.is_empty() {
            value["qualifier_segments"] = serde_json::json!(segments);
        }
    }
    if let Some(form) = &reference.call_form {
        value["call_form"] = serde_json::json!(form);
    }
    if let Some(observed) =
        build_observed_qualified_target(&reference.qualifier_segments, &reference.target_name)
    {
        value["observed_qualified_target"] = serde_json::json!(observed);
    }
    if let Some(reason) = &reference.unresolved_reason {
        value["unresolved_reason"] = serde_json::json!(reason);
    }

    value
}

fn symbol_search_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(query) = get_str_arg(args, &["query"]) else {
        return ToolResult::err("symbol_search requires 'query'");
    };
    if query.trim().is_empty() {
        return ToolResult::err(
            "symbol_search requires a non-empty 'query'. Use an exact identifier or a concise concept; use symbol_outline to list symbols in a known file.",
        );
    }
    let limit = parse_bounded_usize_arg(args, "limit", 5, 100);
    let offset = parse_bounded_usize_arg(args, "offset", 0, SYMBOL_SEARCH_MAX_OFFSET);
    let fetch_limit = offset.saturating_add(limit).saturating_add(1);
    let file_path = get_str_arg(args, &["path", "file", "file_path"]);
    let file_pattern = get_str_arg(args, &["file_pattern", "path_pattern"]);
    let name_pattern = get_str_arg(args, &["name_pattern"]);
    let qualified_name_pattern =
        get_str_arg(args, &["qualified_name_pattern", "qualified_pattern"]);
    let include_connected = get_bool_arg(args, &["include_connected"], false);
    let explain = get_bool_arg(args, &["explain"], false);
    let symbol_types = match get_str_arg(args, &["kind", "symbol_type"]) {
        Some(kind) => match kind.parse::<crate::tree_sitter::SymbolType>() {
            Ok(symbol_type) => Some(vec![symbol_type]),
            Err(_) => return ToolResult::err(format!("unknown symbol kind: {}", kind)),
        },
        None => None,
    };
    let file_filter = match file_path {
        Some(path) => match symbol_path_arg(workspace_root, &path) {
            Ok(path) => Some(path),
            Err(err) => return ToolResult::err(err),
        },
        None => None,
    };
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let started = Instant::now();
    let file_is_unsupported = file_filter
        .as_deref()
        .is_some_and(|path| crate::tree_sitter::Language::capability_for_path(path).is_none());
    // Bare queries (no file filter, no structural patterns) go through the
    // self-healing search path: it repairs a stale index and falls back to
    // literal + semantic-anchor matches on empty/low-confidence results, and
    // reports what it did via `search_health`. Pattern/file-filtered queries keep
    // the plain path — self-healing is gated to `file_path.is_none()` regardless.
    let self_healing_applies = !file_is_unsupported
        && file_filter.is_none()
        && file_pattern.is_none()
        && name_pattern.is_none()
        && qualified_name_pattern.is_none();
    let (results, healing_report) = if file_is_unsupported {
        (Vec::new(), None)
    } else if self_healing_applies {
        match service.search_symbols_filtered_self_healing(&query, None, symbol_types, fetch_limit)
        {
            Ok(outcome) => (outcome.results, Some(outcome.healing)),
            Err(err) => return ToolResult::err(err.to_string()),
        }
    } else {
        match service.search_symbols_filtered_with_patterns(
            &query,
            file_filter.as_deref(),
            symbol_types,
            file_pattern.as_deref(),
            name_pattern.as_deref(),
            qualified_name_pattern.as_deref(),
            fetch_limit,
        ) {
            Ok(results) => (results, None),
            Err(err) => return ToolResult::err(err.to_string()),
        }
    };
    let available_count = results.len();
    let initial_top_score = results.first().map(|result| result.score);
    let (results, has_more, total_available) = paginate_tool_results(results, offset, limit);
    let result_count = results.len();
    let total_lower_bound = offset
        .saturating_add(result_count)
        .saturating_add(usize::from(has_more));
    let diagnostic_result_count = if available_count > 0 { 1 } else { 0 };
    let search_diagnostics =
        symbol_language_diagnostics(file_filter.as_deref(), diagnostic_result_count);
    let search_health = match healing_report {
        Some(healing) => merge_language_diagnostics(
            serde_json::to_value(&healing).unwrap_or_else(|_| serde_json::json!({})),
            &search_diagnostics,
        ),
        None => serde_json::json!({
            "enabled": false,
            "triggered": false,
            "reason": null,
            "confidence": symbol_search_confidence(available_count, initial_top_score),
            "initial_result_count": available_count,
            "initial_top_score": initial_top_score,
            "reran_after_reindex": false,
            "reindexed_files": [],
            "removed_files": [],
            "literal_matches": [],
            "semantic_anchor_matches": [],
            "diagnostics": search_diagnostics,
            "health_before": null,
            "health_after": null,
        }),
    };
    let language_support = language_support_meta_json(file_filter.as_deref());
    let payload = serde_json::json!({
        "query": query,
        "results": results.iter().enumerate().map(|(index, result)| {
            let mut value = symbol_to_json(&result.symbol);
            value["score"] = serde_json::json!(result.score);
            if explain {
                value["score_breakdown"] = serde_json::json!(
                    crate::symbol_index::search::explain_symbol_score(&result.symbol, &query)
                );
            }
            if include_connected && index < SYMBOL_SEARCH_CONNECTED_RESULT_CAP {
                value["connected"] = symbol_search_connected_preview(&service, &result.symbol);
            } else if include_connected {
                value["connected"] = serde_json::Value::Null;
                value["connected_truncated"] = serde_json::json!(true);
            }
            value
        }).collect::<Vec<_>>(),
        "_meta": {
            "tool": "symbol_search",
            "count": result_count,
            "offset": offset,
            "limit": limit,
            "has_more": has_more,
            "total_known": false,
            "total_lower_bound": total_lower_bound,
            "candidate_count": total_available,
            "filters": {
                "path": file_filter.clone(),
                "file_pattern": file_pattern.clone(),
                "name_pattern": name_pattern.clone(),
                "qualified_name_pattern": qualified_name_pattern.clone(),
                "explain": explain,
                "include_connected": include_connected,
                "connected_result_cap": if include_connected { Some(SYMBOL_SEARCH_CONNECTED_RESULT_CAP) } else { None::<usize> },
                "connected_direction_cap": if include_connected { Some(SYMBOL_SEARCH_CONNECTED_DIRECTION_CAP) } else { None::<usize> },
            },
            "timing_ms": started.elapsed().as_millis(),
            "source": "language_service",
            "index_health": service.index_health_snapshot(),
            "search_health": search_health,
            "language_support": language_support,
            "truncated": false
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

/// Append language-support diagnostics to a serialized self-healing search
/// report's own `diagnostics` array so the `symbol_search` tool surfaces both
/// (the report's process notes and any "unsupported file / use grep" hints)
/// instead of dropping one. Returns `health` unchanged when there is nothing to
/// merge or the payload has no `diagnostics` array.
fn merge_language_diagnostics(
    mut health: serde_json::Value,
    language_diagnostics: &[String],
) -> serde_json::Value {
    if !language_diagnostics.is_empty() {
        if let Some(existing) = health.get_mut("diagnostics").and_then(|d| d.as_array_mut()) {
            existing.extend(
                language_diagnostics
                    .iter()
                    .cloned()
                    .map(serde_json::Value::from),
            );
        }
    }
    health
}

fn symbol_search_confidence(result_count: usize, top_score: Option<f32>) -> &'static str {
    let top_score = top_score.unwrap_or(0.0);
    if result_count == 0 {
        "empty"
    } else if top_score >= 0.85 {
        "high"
    } else if top_score >= 0.55 {
        "medium"
    } else {
        "low"
    }
}

fn semantic_anchor_search_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(query) = get_str_arg(args, &["query"]) else {
        return ToolResult::err("semantic_anchor_search requires 'query'");
    };
    let limit = parse_bounded_usize_arg(args, "limit", 20, 100);
    let mode = match parse_anchor_query_mode_arg(args) {
        Ok(mode) => mode,
        Err(err) => return ToolResult::err(err),
    };
    let file_path = get_str_arg(args, &["path", "file", "file_path"]);
    let file_filter = match file_path {
        Some(path) => match symbol_path_arg(workspace_root, &path) {
            Ok(path) => Some(path),
            Err(err) => return ToolResult::err(err),
        },
        None => None,
    };
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let started = Instant::now();
    let outcome =
        match service.search_semantic_anchors_mode(&query, file_filter.as_deref(), limit, mode) {
            Ok(outcome) => outcome,
            Err(err) => return ToolResult::err(err.to_string()),
        };
    let count = outcome.results.len();
    // Track H — an empty-normalizing query must stay distinguishable from a
    // legitimate no-match; the store reports which one happened.
    let match_state = if outcome.empty_query {
        "empty_query"
    } else if count == 0 {
        "no_match"
    } else {
        "matched"
    };
    let payload = serde_json::json!({
        "query": query,
        "path": file_filter,
        "anchors": outcome.results.iter().map(semantic_anchor_result_to_json).collect::<Vec<_>>(),
        "_meta": {
            "tool": "semantic_anchor_search",
            "count": count,
            "mode": anchor_query_mode_name(outcome.mode),
            "total_terms": outcome.total_terms,
            "match_state": match_state,
            "timing_ms": started.elapsed().as_millis(),
            "source": "language_service",
            "index_health": service.index_health_snapshot(),
            "language_support": language_support_meta_json(file_filter.as_deref()),
            "truncated": false
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_resolve_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let started = Instant::now();
    let resolved = if let Some(symbol_id) = get_str_arg(args, &["symbol_id", "id"]) {
        // Track E — shared unknown-ID rejection with recovery guidance.
        match require_symbol_by_id(&service, &symbol_id) {
            Ok(symbol) => symbol,
            Err(err) => return ToolResult::err(err),
        }
    } else {
        let Some(file_path) = get_str_arg(args, &["path", "file", "file_path"]) else {
            return ToolResult::err("symbol_resolve requires 'symbol_id' or 'path'");
        };
        let file_path = match symbol_path_arg(workspace_root, &file_path) {
            Ok(path) => path,
            Err(err) => return ToolResult::err(err),
        };
        let qualified_name = get_str_arg(args, &["qualified_name"]);
        let name = get_str_arg(args, &["name"]);
        if qualified_name.is_none() && name.is_none() {
            return ToolResult::err(
                "symbol_resolve requires 'name' or 'qualified_name' when resolving by path"
                    .to_string(),
            );
        }
        let symbols = match service.get_file_symbols(&file_path) {
            Ok(symbols) => symbols,
            Err(err) => return ToolResult::err(err.to_string()),
        };
        let Some(symbol) = symbols.into_iter().find(|symbol| {
            qualified_name
                .as_ref()
                .map(|value| &symbol.qualified_name == value)
                .unwrap_or(false)
                || name
                    .as_ref()
                    .map(|value| &symbol.name == value)
                    .unwrap_or(false)
        }) else {
            // Track E — path+name miss: the file is indexed but holds no such
            // symbol (distinct claim from an unknown ID).
            let selector = qualified_name.or(name).unwrap_or_default();
            return ToolResult::err(format!(
                "No symbol named '{selector}' exists in '{file_path}' in the current index. Run symbol_outline on that file to list its indexed symbols, or symbol_search to locate it elsewhere."
            ));
        };
        symbol
    };

    let mut payload = symbol_to_json_full(&resolved);
    payload["_meta"] = serde_json::json!({
        "tool": "symbol_resolve",
        "timing_ms": started.elapsed().as_millis(),
        "source": "language_service",
        "index_health": service.index_health_snapshot(),
        "language_support": language_support_meta_json(Some(&resolved.file_path)),
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_outline_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(path) = get_str_arg(args, &["path", "file", "file_path"]) else {
        return ToolResult::err("symbol_outline requires 'path'");
    };
    let path = match symbol_path_arg(workspace_root, &path) {
        Ok(path) => path,
        Err(err) => return ToolResult::err(err),
    };
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let started = Instant::now();
    if crate::tree_sitter::Language::capability_for_path(&path).is_none() {
        let payload = serde_json::json!({
            "path": path,
            "summary": {},
            "symbols": [],
            "outline": serde_json::Value::Null,
            "_meta": {
                "tool": "symbol_outline",
                "source": "language_service",
                "timing_ms": started.elapsed().as_millis(),
                "index_health": service.index_health_snapshot(),
                "language_support": language_support_meta_json(Some(&path)),
                "diagnostics": symbol_outline_diagnostics(&path, 0),
                "line_count": null,
                "total_symbols": 0,
                "returned_symbols": 0,
                "truncated": false,
                "symbols_truncated": false,
                "outline_nodes_returned": 0,
                "outline_truncated": false,
                "include_outline": false,
                "include_docstrings": false,
                "max_symbols": 0,
                "max_outline_nodes": 0,
                "max_outline_depth": 0,
                "guidance": "Use grep_search or codebase_search for unsupported file types. Use semantic_anchor_search for indexed literals such as routes, config keys, translation keys, and CSS/theme tokens."
            }
        });
        return ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default());
    }
    let nested = get_bool_arg(args, &["nested", "include_outline"], false);
    let include_imports = get_bool_arg(args, &["include_imports"], false);
    let include_locals = get_bool_arg(args, &["include_locals"], false);
    let include_docstrings = get_bool_arg(args, &["include_docstrings", "include_docs"], false);
    let max_symbols = get_bounded_usize_arg(
        args,
        &["max_symbols", "limit"],
        SYMBOL_OUTLINE_DEFAULT_MAX_SYMBOLS,
        SYMBOL_OUTLINE_MAX_SYMBOLS_CAP,
    );
    let max_outline_nodes = get_bounded_usize_arg(
        args,
        &["max_outline_nodes", "outline_limit"],
        SYMBOL_OUTLINE_DEFAULT_MAX_NODES,
        SYMBOL_OUTLINE_MAX_NODES_CAP,
    );
    let max_outline_depth = get_bounded_usize_arg(
        args,
        &["max_outline_depth", "outline_depth"],
        SYMBOL_OUTLINE_DEFAULT_MAX_DEPTH,
        SYMBOL_OUTLINE_MAX_DEPTH_CAP,
    );
    let symbols = match service.get_file_symbols(&path) {
        Ok(symbols) => symbols,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let indexed_file = match service.indexed_file_record(&path) {
        Ok(record) => record,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let total_symbols = symbols.len();
    let summary = symbol_inventory_summary(&symbols);
    let selected_symbols = select_outline_symbols(
        &symbols,
        nested,
        include_imports,
        include_locals,
        max_outline_depth,
    );
    let matching_symbols = selected_symbols.len();
    let inventory_symbols =
        symbol_inventory_entries(&selected_symbols, max_symbols, include_docstrings);

    let mut by_parent: HashMap<Option<String>, Vec<crate::tree_sitter::Symbol>> = HashMap::new();
    for symbol in selected_symbols.iter().cloned() {
        by_parent
            .entry(symbol.parent_id.clone())
            .or_default()
            .push(symbol);
    }
    let mut outline_nodes_returned = 0usize;
    let outline = if nested {
        serde_json::Value::Array(compact_outline_nodes_for_parent(
            &by_parent,
            None,
            max_outline_nodes,
            max_outline_depth,
            0,
            &mut outline_nodes_returned,
        ))
    } else {
        serde_json::Value::Null
    };
    let outline_truncated = nested && outline_nodes_returned < matching_symbols;
    let diagnostics = symbol_outline_diagnostics(&path, total_symbols);
    let payload = serde_json::json!({
        "path": path,
        "summary": summary,
        "symbols": inventory_symbols,
        "outline": outline,
        "_meta": {
            "tool": "symbol_outline",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "index_health": service.index_health_snapshot(),
            "language_support": language_support_meta_json(Some(&path)),
            "diagnostics": diagnostics,
            "line_count": indexed_file.as_ref().and_then(|record| record.line_count),
            "total_symbols": total_symbols,
            "matching_symbols": matching_symbols,
            "returned_symbols": matching_symbols.min(max_symbols),
            "truncated": matching_symbols > max_symbols || outline_truncated,
            "symbols_truncated": matching_symbols > max_symbols,
            "outline_nodes_returned": outline_nodes_returned,
            "outline_truncated": outline_truncated,
            "nested": nested,
            "include_outline": nested,
            "include_imports": include_imports,
            "include_locals": include_locals,
            "include_docstrings": include_docstrings,
            "max_symbols": max_symbols,
            "max_outline_nodes": max_outline_nodes,
            "max_outline_depth": max_outline_depth,
            "guidance": if matching_symbols > max_symbols || outline_truncated {
                "Use symbol_search to narrow candidates and symbol_resolve for full details on a specific symbol."
            } else {
                "Use symbol_resolve for full details on a specific symbol."
            }
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_related_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let symbol = match resolve_symbol_from_graph_args(workspace_root, &service, args) {
        Ok(symbol) => symbol,
        Err(err) => return ToolResult::err(err),
    };
    let limit = parse_bounded_usize_arg(args, "limit", 24, 100);
    let started = Instant::now();
    let related = match service.get_related_symbols(&symbol, limit) {
        Ok(related) => related,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let payload = serde_json::json!({
        "seed": symbol_to_json(&symbol),
        "related": related.iter().map(related_symbol_to_json).collect::<Vec<_>>(),
        "_meta": {
            "tool": "symbol_related",
            "count": related.len(),
            "timing_ms": started.elapsed().as_millis(),
            "source": "language_service",
            "index_health": service.index_health_snapshot(),
            "language_support": language_support_meta_json(Some(&symbol.file_path)),
            "truncated": related.len() >= limit,
            // Track F — relatedness is kind-agnostic (graph context + lexical
            // heuristics), so an empty answer can never claim exhaustive
            // `trustworthy_empty`.
            "returned": related.len(),
            // get_related_symbols is a capped heuristic aggregation, never an
            // exhaustive enumeration — the true total is never known, even
            // when fewer than `limit` rows came back.
            "total_known": false,
            "total_lower_bound": related.len(),
            "empty_result_trust": empty_result_trust(
                &service,
                Some(symbol.file_path.as_str()),
                &[],
                related.len(),
                related.len() >= limit,
                0,
            ),
            "diagnostics": if related.is_empty() {
                symbol_language_diagnostics(Some(&symbol.file_path), 0)
            } else {
                Vec::new()
            },
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_references_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let started = Instant::now();
    let limit = parse_bounded_usize_arg(args, "limit", 20, 100);
    // Pagination: `offset` indexes the ranked post-suppression list of each
    // relationship group (dedupe -> suppression -> ranking, then skip). Pages
    // are stable only while the index is unchanged. The store fetch is widened
    // to `limit + offset` so later pages can actually be recovered.
    let cursor_offset = get_str_arg(args, &["cursor"]).and_then(|cursor| {
        cursor
            .strip_prefix("references:")
            .and_then(|value| value.parse::<usize>().ok())
    });
    if args.contains_key("cursor") && cursor_offset.is_none() {
        return ToolResult::err("invalid symbol_references cursor");
    }
    let offset = cursor_offset.unwrap_or_else(|| {
        get_bounded_usize_arg(args, &["offset"], 0, SYMBOL_SEARCH_MAX_OFFSET)
    });
    let direction = get_str_arg(args, &["direction"])
        .unwrap_or_else(|| "both".to_string())
        .to_ascii_lowercase();
    if !matches!(direction.as_str(), "incoming" | "outgoing" | "both") {
        return ToolResult::err("symbol_references direction must be incoming, outgoing, or both");
    }
    let fetch_limit = limit.saturating_add(offset);
    let max_symbols = get_bounded_usize_arg(args, &["max_symbols"], 24, 100);
    let relationships = match parse_relationship_types_arg(args) {
        Ok(values) => values,
        Err(err) => return ToolResult::err(err),
    };

    let target_symbols = if get_str_arg(args, &["symbol_id", "id"]).is_some()
        || get_str_arg(args, &["name", "qualified_name"]).is_some()
    {
        match resolve_symbol_from_graph_args(workspace_root, &service, args) {
            Ok(symbol) => vec![symbol],
            Err(err) => return ToolResult::err(err),
        }
    } else {
        let Some(file_path) = get_str_arg(args, &["path", "file", "file_path"]) else {
            return ToolResult::err(
                "symbol_references requires 'symbol_id', 'name' with 'path', or 'path'".to_string(),
            );
        };
        let file_path = match symbol_path_arg(workspace_root, &file_path) {
            Ok(path) => path,
            Err(err) => return ToolResult::err(err),
        };
        let symbols = match service.get_file_symbols(&file_path) {
            Ok(symbols) => symbols,
            Err(err) => return ToolResult::err(err.to_string()),
        };
        symbols
            .into_iter()
            .filter(is_reference_expansion_symbol)
            .take(max_symbols)
            .collect::<Vec<_>>()
    };

    if target_symbols.is_empty() {
        return ToolResult::err("no expandable symbols found".to_string());
    }

    let include_low_signal = get_bool_arg(args, &["include_low_signal"], false);
    let mut total_incoming = 0usize;
    let mut total_outgoing = 0usize;
    let mut total_low_signal_suppressed = 0usize;
    let mut references_truncated = false;
    let mut relationship_totals = BTreeMap::<String, usize>::new();
    let mut symbol_registry = target_symbols
        .iter()
        .map(|symbol| (symbol.id.clone(), symbol_to_json(symbol)))
        .collect::<BTreeMap<_, _>>();
    let expansions = target_symbols
        .iter()
        .map(|symbol| {
            let mut incoming = BTreeMap::<String, Vec<crate::symbol_index::SymbolReference>>::new();
            let mut outgoing = BTreeMap::<String, Vec<crate::symbol_index::SymbolReference>>::new();
            let mut seen_incoming = HashSet::<(String, String, String, u32)>::new();
            let mut seen_outgoing = HashSet::<(String, String, String, u32)>::new();

            for relationship in &relationships {
                let graph = match service.get_symbol_graph(symbol, *relationship, fetch_limit) {
                    Ok(graph) => graph,
                    Err(err) => {
                        return serde_json::json!({
                            "symbol": symbol_to_json(symbol),
                            "error": err.to_string(),
                        })
                    }
                };
                // The per-relationship store query caps at `fetch_limit`
                // (limit + offset); hitting it means the complete edge set is
                // not known.
                references_truncated |=
                    graph.incoming.len() >= fetch_limit || graph.outgoing.len() >= fetch_limit;

                for reference in graph.incoming {
                    if direction == "outgoing" {
                        continue;
                    }
                    let key = (
                        reference.source_symbol.id.clone(),
                        reference.target_name.clone(),
                        reference.relationship_type.to_string(),
                        reference.line,
                    );
                    if seen_incoming.insert(key) {
                        incoming
                            .entry(reference.relationship_type.to_string())
                            .or_default()
                            .push(reference);
                    }
                }

                for reference in graph.outgoing {
                    if direction == "incoming" {
                        continue;
                    }
                    let key = (
                        reference.source_symbol.id.clone(),
                        reference.target_name.clone(),
                        reference.relationship_type.to_string(),
                        reference.line,
                    );
                    if seen_outgoing.insert(key) {
                        outgoing
                            .entry(reference.relationship_type.to_string())
                            .or_default()
                            .push(reference);
                    }
                }
            }

            // Track L — presentation-only: suppress low-signal edges by
            // default and rank each relationship group (resolved first).
            let mut low_signal_suppressed = 0usize;
            let mut incoming_count = 0usize;
            let mut outgoing_count = 0usize;
            let incoming = serialize_reference_groups(
                incoming,
                include_low_signal,
                offset,
                limit,
                &mut symbol_registry,
                &mut low_signal_suppressed,
                &mut incoming_count,
                &mut relationship_totals,
            );
            let outgoing = serialize_reference_groups(
                outgoing,
                include_low_signal,
                offset,
                limit,
                &mut symbol_registry,
                &mut low_signal_suppressed,
                &mut outgoing_count,
                &mut relationship_totals,
            );
            total_incoming += incoming_count;
            total_outgoing += outgoing_count;
            total_low_signal_suppressed += low_signal_suppressed;

            serde_json::json!({
                "symbol_id": symbol.id,
                "incoming": incoming,
                "outgoing": outgoing,
                "summary": {
                    "incoming_count": incoming_count,
                    "outgoing_count": outgoing_count,
                    "relationship_count": incoming_count + outgoing_count,
                    // Post-dedupe count of distinct low-signal edges hidden
                    // from this expansion (0 with include_low_signal).
                    "low_signal_suppressed": low_signal_suppressed,
                }
            })
        })
        .collect::<Vec<_>>();

    let returned = total_incoming + total_outgoing;
    // A paged view (offset > 0) is by construction not the complete listing,
    // so it can never claim `total_known` (the summary counts are page counts).
    let truncated = references_truncated || target_symbols.len() >= max_symbols || offset > 0;
    let next_cursor = references_truncated
        .then(|| format!("references:{}", offset.saturating_add(limit)));
    let path_context = target_symbols
        .first()
        .map(|symbol| symbol.file_path.as_str());
    // Track F — empty-result honesty: separate what was serialized from what
    // is definitely known and how much an empty answer can be trusted.
    let diagnostics = if returned == 0 {
        symbol_language_diagnostics(path_context, 0)
    } else {
        Vec::new()
    };
    let payload = serde_json::json!({
        "symbols": symbol_registry.into_values().collect::<Vec<_>>(),
        "expansions": expansions,
        "next_cursor": next_cursor,
        "summary": {
            "symbols_expanded": target_symbols.len(),
            "incoming_count": total_incoming,
            "outgoing_count": total_outgoing,
            "relationship_count": total_incoming + total_outgoing,
            "by_relationship_type": relationship_totals,
        },
        "_meta": {
            "tool": "symbol_references",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "index_health": service.index_health_snapshot(),
            "relationship_types": relationships.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "limit_per_relationship": limit,
            // Pagination position: `offset` indexes the ranked
            // post-suppression list per relationship group; pages are stable
            // only while the index is unchanged.
            "offset": offset,
            "direction": direction,
            "max_symbols": max_symbols,
            "include_low_signal": include_low_signal,
            // Post-dedupe count of distinct edges hidden as low-signal across
            // every expanded symbol (presentation-only; the store keeps them).
            "low_signal_suppressed": total_low_signal_suppressed,
            "returned": returned,
            "total_known": !truncated,
            // Serialized edges plus suppressed-but-known edges: facts that
            // definitely exist regardless of truncation.
            "total_lower_bound": returned + total_low_signal_suppressed,
            "empty_result_trust": empty_result_trust(
                &service,
                path_context,
                &relationships,
                returned,
                truncated,
                total_low_signal_suppressed,
            ),
            "diagnostics": diagnostics,
            "language_support": language_support_meta_json(path_context),
            "truncated_symbols": target_symbols.len() >= max_symbols,
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn edit_impact_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let started = Instant::now();
    let limit = parse_bounded_usize_arg(args, "limit", 20, 100);
    let max_symbols = get_bounded_usize_arg(args, &["max_symbols"], 24, 100);
    let max_depth = get_bounded_usize_arg(args, &["depth", "max_depth"], 2, 4).max(1);
    let trace_edge_limit = get_bounded_usize_arg(args, &["edge_limit"], 160, 400);
    let per_node_limit = get_bounded_usize_arg(args, &["per_node_limit"], 16, 50);
    let include_low_signal = get_bool_arg(args, &["include_low_signal"], false);
    let relationship_types = relationship_type_values();
    let explicit_symbol = get_str_arg(args, &["symbol_id", "id"]).is_some()
        || get_str_arg(args, &["name", "qualified_name"]).is_some();

    let target_path = match get_str_arg(args, &["path", "file", "file_path"]) {
        Some(path) => match symbol_path_arg(workspace_root, &path) {
            Ok(path) => Some(path),
            Err(err) => return ToolResult::err(err),
        },
        None => None,
    };

    let target_symbols = if explicit_symbol {
        match resolve_symbol_from_graph_args(workspace_root, &service, args) {
            Ok(symbol) => vec![symbol],
            Err(err) => return ToolResult::err(err),
        }
    } else if let Some(path) = target_path.as_deref() {
        match service.get_file_symbols(path) {
            Ok(symbols) => symbols
                .into_iter()
                .filter(is_reference_expansion_symbol)
                .take(max_symbols)
                .collect::<Vec<_>>(),
            Err(err) => return ToolResult::err(err.to_string()),
        }
    } else {
        return ToolResult::err("edit_impact requires 'path' or a symbol selector".to_string());
    };

    if target_symbols.is_empty() {
        return ToolResult::err("no impact-analysis symbols found".to_string());
    }

    let mut impacted = BTreeMap::<String, ImpactFileAccumulator>::new();
    let mut reference_count = 0usize;
    let mut transitive_reference_count = 0usize;
    let mut traced_edge_count = 0usize;
    let mut low_signal_suppressed = 0usize;
    let mut trace_truncated = false;
    let mut seen_reference_edges = HashSet::<(String, String, String, u32)>::new();
    let mut seen_suppressed_edges = HashSet::<(String, String, String, u32)>::new();
    let mut symbol_payloads = Vec::new();

    for symbol in &target_symbols {
        let direct_target = impacted.entry(symbol.file_path.clone()).or_default();
        direct_target.score = direct_target.score.max(100);
        direct_target.add_reason("Direct edit target".to_string());
        direct_target.add_range(serde_json::json!({
            "start_line": model_line(symbol.range.start.line),
            "end_line": model_line(symbol.range.end.line),
            "reason": format!("Target symbol `{}`", symbol.name),
        }));

        let mut incoming_count = 0usize;
        let mut transitive_incoming_count = 0usize;
        let mut outgoing_count = 0usize;
        let mut relationship_counts = BTreeMap::<String, usize>::new();

        let remaining_trace_edges = trace_edge_limit.saturating_sub(traced_edge_count);
        if remaining_trace_edges > 0 {
            let trace = service.trace_symbol_graph(
                symbol,
                &relationship_types,
                crate::language_service::SymbolTraceDirection::Incoming,
                max_depth,
                remaining_trace_edges.min(200),
                per_node_limit,
            ).ok();

            if let Some(trace) = trace {
                trace_truncated |= trace.truncated;
                traced_edge_count = traced_edge_count.saturating_add(trace.edges.len());
                let mut edge_by_source = HashMap::new();
                for edge in &trace.edges {
                    edge_by_source
                        .entry(edge.source_symbol.id.clone())
                        .or_insert_with(|| edge.clone());
                }

                for edge in &trace.edges {
                    let target_id = edge
                        .target_symbol
                        .as_ref()
                        .map(|target| target.id.clone())
                        .unwrap_or_else(|| edge.target_name.clone());
                    let key = (
                        edge.source_symbol.id.clone(),
                        target_id,
                        edge.relationship_type.to_string(),
                        edge.line,
                    );
                    if !seen_reference_edges.insert(key) {
                        continue;
                    }

                    reference_count += 1;
                    incoming_count += 1;
                    if edge.depth > 1 {
                        transitive_reference_count += 1;
                        transitive_incoming_count += 1;
                    }
                    let relationship_name = edge.relationship_type.to_string();
                    *relationship_counts
                        .entry(relationship_name.clone())
                        .or_default() += 1;

                    let entry = impacted
                        .entry(edge.source_symbol.file_path.clone())
                        .or_default();
                    entry.score = entry.score.max(transitive_impact_score(edge));
                    entry.add_reason(format!(
                        "Depth {} incoming {} path to `{}`",
                        edge.depth, relationship_name, symbol.name
                    ));
                    entry.add_range(serde_json::json!({
                        "start_line": model_line(edge.line).saturating_sub(8).max(1),
                        "end_line": model_line(edge.line).saturating_add(24),
                        "reason": format!("Depth {} {} impact path", edge.depth, relationship_name),
                    }));
                    entry.add_path(build_incoming_impact_path(
                        &edge.source_symbol.id,
                        &symbol.id,
                        &edge_by_source,
                        max_depth,
                    ));
                }
            }
        } else {
            trace_truncated = true;
        }

        for relationship in &relationship_types {
            let graph = match service.get_symbol_graph(symbol, *relationship, limit) {
                Ok(graph) => graph,
                Err(_) => continue,
            };

            for reference in graph.outgoing {
                let relationship_name = reference.relationship_type.to_string();
                // Track L — classify low-signal OUTGOING dependency edges only
                // (incoming callers are the product and are never suppressed).
                // Counted with its own dedupe set (post-dedupe: one per
                // distinct edge) so suppressed edges never consume keys in
                // `seen_reference_edges` and cannot shadow later trace edges.
                // Presentation-only: the store keeps the observation.
                if !include_low_signal && classify_reference_signal(&reference) {
                    let suppressed_key = (
                        reference.source_symbol.id.clone(),
                        reference.target_name.clone(),
                        relationship_name.clone(),
                        reference.line,
                    );
                    if seen_suppressed_edges.insert(suppressed_key) {
                        low_signal_suppressed += 1;
                    }
                    continue;
                }
                let related_path = reference
                    .target_symbol
                    .as_ref()
                    .map(|symbol| symbol.file_path.clone())
                    .or_else(|| {
                        (reference.relationship_type
                            == crate::tree_sitter::SymbolRelationshipType::Import)
                            .then(|| reference.target_name.clone())
                    });
                let Some(related_path) = related_path else {
                    continue;
                };
                if related_path == symbol.file_path {
                    continue;
                }
                let target_key = reference
                    .target_symbol_id
                    .clone()
                    .unwrap_or_else(|| reference.target_name.clone());
                let key = (
                    reference.source_symbol.id.clone(),
                    target_key,
                    relationship_name.clone(),
                    reference.line,
                );
                if !seen_reference_edges.insert(key) {
                    continue;
                }

                reference_count += 1;
                outgoing_count += 1;
                *relationship_counts
                    .entry(relationship_name.clone())
                    .or_default() += 1;
                let entry = impacted.entry(related_path.clone()).or_default();
                let confidence = reference.resolution_confidence.unwrap_or(
                    if reference.target_symbol_id.is_some() {
                        0.75
                    } else {
                        0.4
                    },
                );
                let score = ((impact_relationship_score(reference.relationship_type)
                    .saturating_sub(10)) as f32
                    * (0.6 + confidence.clamp(0.0, 1.0) * 0.4))
                    .round() as u32;
                entry.score = entry.score.max(score);
                entry.add_reason(format!(
                    "Outgoing {} dependency from `{}`",
                    relationship_name, symbol.name
                ));
            }
        }

        symbol_payloads.push(serde_json::json!({
            "symbol": symbol_to_json(symbol),
            "incoming_count": incoming_count,
            "transitive_incoming_count": transitive_incoming_count,
            "outgoing_count": outgoing_count,
            "relationship_counts": relationship_counts,
        }));
    }

    let mut impacted_files = impacted
        .into_iter()
        .map(|(path, impact)| {
            serde_json::json!({
                "path": path,
                "score": impact.score,
                "reasons": impact.reasons,
                "suggested_ranges": impact.suggested_ranges,
                "evidence_paths": impact.evidence_paths,
            })
        })
        .collect::<Vec<_>>();
    impacted_files.sort_by(|a, b| {
        b["score"]
            .as_u64()
            .cmp(&a["score"].as_u64())
            .then_with(|| a["path"].as_str().cmp(&b["path"].as_str()))
    });
    let impacted_total = impacted_files.len();
    impacted_files.truncate(limit);

    let impacted_paths = impacted_files
        .iter()
        .filter_map(|file| file["path"].as_str().map(ToString::to_string))
        .collect::<Vec<_>>();
    let likely_tests = related_test_files_for_paths(workspace_root, &impacted_paths, limit.min(12));
    let health = service.index_health_snapshot();
    let index_fresh = matches!(
        health.status,
        crate::language_service::IndexHealthStatus::Fresh
    );
    let risk = impact_risk_level(impacted_files.len(), reference_count, likely_tests.len());
    let confidence = impact_confidence(index_fresh, target_symbols.len(), impacted_files.len());
    let recommended_next_steps = vec![
        "Read evidence_paths and suggested_ranges for high-score impacted files before editing"
            .to_string(),
        "Run or inspect likely_tests after the change".to_string(),
        "Increase depth only when the bounded impact paths leave the blast radius unclear"
            .to_string(),
    ];
    let language_support_path = target_path.as_deref().or_else(|| {
        target_symbols
            .first()
            .map(|symbol| symbol.file_path.as_str())
    });

    let payload = serde_json::json!({
        "target": {
            "path": target_path,
            "symbols": symbol_payloads,
        },
        "impact": {
            "risk": risk,
            "confidence": confidence,
            "impacted_files": impacted_files,
            "likely_tests": likely_tests,
            "reference_count": reference_count,
            "transitive_reference_count": transitive_reference_count,
            "max_depth": max_depth,
            "trace_truncated": trace_truncated,
            "recommended_next_steps": recommended_next_steps,
        },
        "_meta": {
            "tool": "edit_impact",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "index_health": health,
            "limit": limit,
            "max_symbols": max_symbols,
            "max_depth": max_depth,
            "edge_limit": trace_edge_limit,
            "traced_edge_count": traced_edge_count,
            "per_node_limit": per_node_limit,
            "relationship_types": relationship_types.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "language_support": language_support_meta_json(language_support_path),
            "include_low_signal": include_low_signal,
            // Post-dedupe count of distinct low-signal OUTGOING dependency
            // edges hidden from the impact aggregation (incoming callers are
            // never suppressed; presentation-only, the store keeps them).
            "low_signal_suppressed": low_signal_suppressed,
            // Track F — impacted files serialized now vs. definitely known.
            "returned": impacted_files.len(),
            "total_known": !(trace_truncated || impacted_total > limit),
            "total_lower_bound": impacted_total,
            "empty_result_trust": empty_result_trust(
                &service,
                language_support_path,
                &relationship_types,
                impacted_files.len(),
                trace_truncated || impacted_total > limit,
                low_signal_suppressed,
            ),
            "diagnostics": if impacted_files.is_empty() {
                symbol_language_diagnostics(language_support_path, 0)
            } else {
                Vec::new()
            },
            "truncated_files": impacted_paths.len() >= limit,
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_graph_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let symbol = match resolve_symbol_from_graph_args(workspace_root, &service, args) {
        Ok(symbol) => symbol,
        Err(err) => return ToolResult::err(err),
    };
    let relationship = match get_str_arg(args, &["relationship", "relationship_type", "kind"]) {
        Some(kind) => match kind.parse::<crate::tree_sitter::SymbolRelationshipType>() {
            Ok(value) => value,
            Err(err) => return ToolResult::err(err),
        },
        None => crate::tree_sitter::SymbolRelationshipType::Call,
    };
    let limit = parse_bounded_usize_arg(args, "limit", 20, 100);
    let include_low_signal = get_bool_arg(args, &["include_low_signal"], false);
    let started = Instant::now();
    let graph = match service.get_symbol_graph(&symbol, relationship, limit) {
        Ok(graph) => graph,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    // Truncation authority is the store fetch, judged BEFORE presentation-only
    // suppression trims the lists further.
    let truncated = graph.incoming.len() >= limit || graph.outgoing.len() >= limit;
    // Track L — presentation-only low-signal suppression (post-dedupe counts;
    // the store keeps every observation).
    let (incoming, incoming_suppressed) =
        partition_low_signal_references(graph.incoming, include_low_signal);
    let (outgoing, outgoing_suppressed) =
        partition_low_signal_references(graph.outgoing, include_low_signal);
    let mut symbol_registry = BTreeMap::from([(
        graph.symbol.id.clone(),
        symbol_to_json(&graph.symbol),
    )]);
    for reference in incoming.iter().chain(&outgoing) {
        register_reference_symbols(&mut symbol_registry, reference);
    }
    let low_signal_suppressed = incoming_suppressed + outgoing_suppressed;
    let returned = incoming.len() + outgoing.len();
    let diagnostics = if returned == 0 {
        symbol_language_diagnostics(Some(&graph.symbol.file_path), 0)
    } else {
        Vec::new()
    };
    let payload = serde_json::json!({
        "seed_symbol_id": graph.symbol.id,
        "symbols": symbol_registry.into_values().collect::<Vec<_>>(),
        "incoming": incoming.iter().map(symbol_reference_to_json).collect::<Vec<_>>(),
        "outgoing": outgoing.iter().map(symbol_reference_to_json).collect::<Vec<_>>(),
        "relationship_type": relationship.to_string(),
        "_meta": {
            "tool": "symbol_graph",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "index_health": service.index_health_snapshot(),
            "language_support": language_support_meta_json(Some(&graph.symbol.file_path)),
            "limit": limit,
            "include_low_signal": include_low_signal,
            // Post-dedupe count of distinct edges hidden as low-signal.
            "low_signal_suppressed": low_signal_suppressed,
            "returned": returned,
            "total_known": !truncated,
            // Serialized edges plus suppressed-but-known edges.
            "total_lower_bound": returned + low_signal_suppressed,
            "empty_result_trust": empty_result_trust(
                &service,
                Some(&graph.symbol.file_path),
                std::slice::from_ref(&relationship),
                returned,
                truncated,
                low_signal_suppressed,
            ),
            "diagnostics": diagnostics,
            "truncated": truncated,
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_trace_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let symbol = match resolve_symbol_from_graph_args(workspace_root, &service, args) {
        Ok(symbol) => symbol,
        Err(err) => return ToolResult::err(err),
    };
    let relationships = match parse_relationship_types_arg(args) {
        Ok(values) => values,
        Err(err) => return ToolResult::err(err),
    };
    let direction = match parse_symbol_trace_direction_arg(args) {
        Ok(direction) => direction,
        Err(err) => return ToolResult::err(err),
    };
    let max_depth = parse_bounded_usize_arg(args, "depth", 2, 4);
    let edge_limit = get_bounded_usize_arg(args, &["edge_limit", "limit"], 80, 200);
    let per_node_limit = get_bounded_usize_arg(args, &["per_node_limit"], 16, 50);
    let started = Instant::now();
    let trace = match service.trace_symbol_graph(
        &symbol,
        &relationships,
        direction,
        max_depth,
        edge_limit,
        per_node_limit,
    ) {
        Ok(trace) => trace,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let mut symbol_registry = BTreeMap::from([(
        trace.seed.id.clone(),
        symbol_to_json(&trace.seed),
    )]);
    for node in &trace.nodes {
        symbol_registry
            .entry(node.symbol.id.clone())
            .or_insert_with(|| symbol_to_json(&node.symbol));
    }
    for edge in &trace.edges {
        symbol_registry
            .entry(edge.source_symbol.id.clone())
            .or_insert_with(|| symbol_to_json(&edge.source_symbol));
        if let Some(target) = &edge.target_symbol {
            symbol_registry
                .entry(target.id.clone())
                .or_insert_with(|| symbol_to_json(target));
        }
    }
    let payload = serde_json::json!({
        "seed_symbol_id": trace.seed.id,
        "symbols": symbol_registry.into_values().collect::<Vec<_>>(),
        "nodes": trace.nodes.iter().map(|node| serde_json::json!({
            "symbol_id": node.symbol.id,
            "depth": node.depth,
        })).collect::<Vec<_>>(),
        "edges": trace.edges.iter().map(symbol_trace_edge_to_json).collect::<Vec<_>>(),
        "summary": {
            "node_count": trace.nodes.len(),
            "edge_count": trace.edges.len(),
            "max_depth": trace.max_depth,
            "unresolved_edge_count": trace.unresolved_edges,
            "truncated": trace.truncated,
        },
        "_meta": {
            "tool": "symbol_trace",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "index_health": service.index_health_snapshot(),
            "language_support": language_support_meta_json(Some(&trace.seed.file_path)),
            "direction": direction.as_str(),
            "relationship_types": relationships.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "edge_limit": edge_limit,
            "per_node_limit": per_node_limit,
            // Track F — the trace hard-caps inside the service (edge/per-node
            // budgets); `summary.truncated` is the authority on completeness.
            "returned": trace.edges.len(),
            "total_known": !trace.truncated,
            "total_lower_bound": trace.edges.len(),
            "empty_result_trust": empty_result_trust(
                &service,
                Some(&trace.seed.file_path),
                &relationships,
                trace.edges.len(),
                trace.truncated,
                0,
            ),
            "diagnostics": if trace.edges.is_empty() {
                symbol_language_diagnostics(Some(&trace.seed.file_path), 0)
            } else {
                Vec::new()
            },
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

struct SymbolQuerySeed {
    symbol: crate::tree_sitter::Symbol,
    score: f32,
    matched_terms: BTreeSet<String>,
}

struct SymbolQueryNode {
    symbol: crate::tree_sitter::Symbol,
    depth: usize,
    seed_ids: BTreeSet<String>,
}

fn collect_symbol_query_seeds(
    service: &crate::language_service::LanguageService,
    query: &str,
    max_seeds: usize,
) -> Result<Vec<SymbolQuerySeed>, String> {
    let mut terms = vec![query.to_string()];
    terms.extend(extract_objective_keywords(query));
    terms.truncate(9);
    let mut seeds = HashMap::<String, SymbolQuerySeed>::new();

    for (term_index, term) in terms.iter().enumerate() {
        let results = service
            .search_symbols_filtered(term, None, None, max_seeds.saturating_mul(6).max(12))
            .map_err(|error| error.to_string())?;
        for result in results {
            let exact = result.symbol.name.eq_ignore_ascii_case(term)
                || result.symbol.qualified_name.eq_ignore_ascii_case(term);
            let adjusted_score = (result.score
                + if term_index == 0 { 0.08 } else { 0.0 }
                + if exact { 0.2 } else { 0.0 })
            .min(1.2);
            let entry = seeds
                .entry(result.symbol.id.clone())
                .or_insert_with(|| SymbolQuerySeed {
                    symbol: result.symbol.clone(),
                    score: adjusted_score,
                    matched_terms: BTreeSet::new(),
                });
            entry.score = entry.score.max(adjusted_score);
            entry.matched_terms.insert(term.clone());
        }
    }

    let mut seeds = seeds.into_values().collect::<Vec<_>>();
    seeds.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| right.matched_terms.len().cmp(&left.matched_terms.len()))
            .then_with(|| left.symbol.qualified_name.cmp(&right.symbol.qualified_name))
    });
    seeds.truncate(max_seeds);
    Ok(seeds)
}

#[allow(clippy::too_many_arguments)]
fn build_symbol_query_context(
    service: &crate::language_service::LanguageService,
    query: &str,
    relationships: &[crate::tree_sitter::SymbolRelationshipType],
    direction: crate::language_service::SymbolTraceDirection,
    max_depth: usize,
    requested_edge_limit: usize,
    requested_node_limit: usize,
    per_node_limit: usize,
    max_seeds: usize,
    min_confidence: f32,
    token_budget: usize,
) -> Result<serde_json::Value, String> {
    let seeds = collect_symbol_query_seeds(service, query, max_seeds)?;
    let token_edge_limit = (token_budget / 100).max(1);
    let token_node_limit = (token_budget / 90).max(max_seeds).max(1);
    let edge_limit = requested_edge_limit.min(token_edge_limit).max(1);
    let node_limit = requested_node_limit.min(token_node_limit).max(max_seeds);
    let mut nodes = HashMap::<String, SymbolQueryNode>::new();
    let mut accepted_edges = Vec::<(String, crate::language_service::SymbolTraceEdge)>::new();
    let mut seen_edges = HashSet::new();
    let mut examined_edges = 0usize;
    let mut filtered_low_confidence = 0usize;
    let mut truncated = false;

    for seed in &seeds {
        nodes
            .entry(seed.symbol.id.clone())
            .or_insert_with(|| SymbolQueryNode {
                symbol: seed.symbol.clone(),
                depth: 0,
                seed_ids: BTreeSet::from([seed.symbol.id.clone()]),
            })
            .seed_ids
            .insert(seed.symbol.id.clone());

        let remaining_edges = edge_limit.saturating_sub(accepted_edges.len());
        if remaining_edges == 0 {
            truncated = true;
            break;
        }
        let trace = service
            .trace_symbol_graph(
                &seed.symbol,
                relationships,
                direction,
                max_depth,
                remaining_edges.min(200),
                per_node_limit,
            )
            .map_err(|error| error.to_string())?;
        examined_edges = examined_edges.saturating_add(trace.edges.len());
        truncated |= trace.truncated;
        let mut reachable = HashSet::from([seed.symbol.id.clone()]);
        let mut edges = trace.edges;
        edges.sort_by_key(|edge| edge.depth);

        for edge in edges {
            if accepted_edges.len() >= edge_limit {
                truncated = true;
                break;
            }
            if trace_edge_effective_confidence(&edge) < min_confidence {
                filtered_low_confidence += 1;
                continue;
            }

            let next_symbol = match edge.direction {
                crate::language_service::SymbolTraceDirection::Incoming => {
                    let Some(target) = edge.target_symbol.as_ref() else {
                        continue;
                    };
                    if !reachable.contains(&target.id) {
                        continue;
                    }
                    edge.source_symbol.clone()
                }
                crate::language_service::SymbolTraceDirection::Outgoing => {
                    if !reachable.contains(&edge.source_symbol.id) {
                        continue;
                    }
                    let Some(target) = edge.target_symbol.clone() else {
                        continue;
                    };
                    target
                }
                crate::language_service::SymbolTraceDirection::Both => continue,
            };

            if !nodes.contains_key(&next_symbol.id) && nodes.len() >= node_limit {
                truncated = true;
                continue;
            }
            let target_key = edge
                .target_symbol
                .as_ref()
                .map(|target| target.id.clone())
                .unwrap_or_else(|| edge.target_name.clone());
            let edge_key = (
                edge.source_symbol.id.clone(),
                target_key,
                edge.relationship_type,
                edge.line,
            );
            reachable.insert(next_symbol.id.clone());
            let node = nodes
                .entry(next_symbol.id.clone())
                .or_insert_with(|| SymbolQueryNode {
                    symbol: next_symbol,
                    depth: edge.depth,
                    seed_ids: BTreeSet::new(),
                });
            node.depth = node.depth.min(edge.depth);
            node.seed_ids.insert(seed.symbol.id.clone());
            if seen_edges.insert(edge_key) {
                accepted_edges.push((seed.symbol.id.clone(), edge));
            }
        }
    }

    let mut node_values = nodes.into_values().collect::<Vec<_>>();
    node_values.sort_by(|left, right| {
        left.depth
            .cmp(&right.depth)
            .then_with(|| left.symbol.qualified_name.cmp(&right.symbol.qualified_name))
    });
    let semantic_context_limit = (token_budget / 250).clamp(2, 16);
    let semantic_context = service
        .get_semantic_context_for_symbols(
            &node_values
                .iter()
                .map(|node| node.symbol.id.clone())
                .collect::<Vec<_>>(),
            semantic_context_limit,
        )
        .map_err(|error| error.to_string())?;
    let seed_values = seeds
        .iter()
        .map(|seed| {
            serde_json::json!({
                "symbol": symbol_to_json(&seed.symbol),
                "score": seed.score,
                "matched_terms": seed.matched_terms,
            })
        })
        .collect::<Vec<_>>();
    let node_values = node_values
        .iter()
        .map(|node| {
            serde_json::json!({
                "symbol": symbol_to_json(&node.symbol),
                "depth": node.depth,
                "seed_ids": node.seed_ids,
            })
        })
        .collect::<Vec<_>>();
    let edge_values = accepted_edges
        .iter()
        .map(|(seed_id, edge)| symbol_query_edge_to_json(edge, seed_id))
        .collect::<Vec<_>>();

    Ok(serde_json::json!({
        "query": query,
        "seeds": seed_values,
        "nodes": node_values,
        "edges": edge_values,
        "semantic_context": semantic_context
            .iter()
            .map(|anchor| semantic_anchor_to_json(anchor, None, None, None))
            .collect::<Vec<_>>(),
        "summary": {
            "seed_count": seeds.len(),
            "node_count": node_values.len(),
            "edge_count": edge_values.len(),
            "semantic_context_count": semantic_context.len(),
            "examined_edge_count": examined_edges,
            "filtered_low_confidence": filtered_low_confidence,
            "truncated": truncated,
        },
        "budget": {
            "token_budget": token_budget,
            "node_limit": node_limit,
            "edge_limit": edge_limit,
        }
    }))
}

fn symbol_path_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let source = match resolve_symbol_path_endpoint(workspace_root, &service, args, "source") {
        Ok(symbol) => symbol,
        Err(err) => return ToolResult::err(err),
    };
    let target = match resolve_symbol_path_endpoint(workspace_root, &service, args, "target") {
        Ok(symbol) => symbol,
        Err(err) => return ToolResult::err(err),
    };
    let relationships = match parse_relationship_types_arg(args) {
        Ok(values) => values,
        Err(err) => return ToolResult::err(err),
    };
    let direction = match parse_symbol_trace_direction_arg(args) {
        Ok(direction) => direction,
        Err(err) => return ToolResult::err(err),
    };
    let max_hops = get_bounded_usize_arg(args, &["max_hops", "depth"], 6, 8).max(1);
    let edge_limit = get_bounded_usize_arg(args, &["edge_limit", "limit"], 300, 500).max(1);
    let per_node_limit = get_bounded_usize_arg(args, &["per_node_limit"], 20, 50).max(1);
    let min_confidence = get_bounded_f32_arg(args, &["min_confidence"], 0.5, 0.0, 1.0);
    let started = Instant::now();
    let path = match service.find_symbol_path(
        &source,
        &target,
        &relationships,
        direction,
        max_hops,
        edge_limit,
        per_node_limit,
        min_confidence,
    ) {
        Ok(path) => path,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let path_found = source.id == target.id || !path.edges.is_empty();
    let mut symbol_registry = BTreeMap::from([
        (path.source.id.clone(), symbol_to_json(&path.source)),
        (path.target.id.clone(), symbol_to_json(&path.target)),
    ]);
    for edge in &path.edges {
        symbol_registry
            .entry(edge.source_symbol.id.clone())
            .or_insert_with(|| symbol_to_json(&edge.source_symbol));
        if let Some(target) = &edge.target_symbol {
            symbol_registry
                .entry(target.id.clone())
                .or_insert_with(|| symbol_to_json(target));
        }
    }
    let payload = serde_json::json!({
        "source_symbol_id": path.source.id,
        "target_symbol_id": path.target.id,
        "symbols": symbol_registry.into_values().collect::<Vec<_>>(),
        "path_found": path_found,
        "edges": path.edges.iter().map(symbol_path_edge_to_json).collect::<Vec<_>>(),
        "summary": {
            "hop_count": path.edges.len(),
            "total_cost": path.total_cost,
            "visited_node_count": path.visited_nodes,
            "considered_edge_count": path.considered_edges,
            "truncated": path.truncated,
        },
        "_meta": {
            "tool": "symbol_path",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "index_health": service.index_health_snapshot(),
            "source_language_support": language_support_for_path_json(&path.source.file_path),
            "target_language_support": language_support_for_path_json(&path.target.file_path),
            "direction": direction.as_str(),
            "relationship_types": relationships.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "max_hops": max_hops,
            "edge_limit": edge_limit,
            "per_node_limit": per_node_limit,
            "min_confidence": min_confidence,
            // Track F — empty-result honesty for "no path found": a bounded
            // search that truncated cannot prove absence.
            "returned": path.edges.len(),
            "total_known": !path.truncated,
            "total_lower_bound": path.edges.len(),
            "empty_result_trust": empty_result_trust(
                &service,
                Some(path.source.file_path.as_str()),
                &relationships,
                path.edges.len(),
                path.truncated,
                0,
            ),
            "diagnostics": if path.edges.is_empty() {
                symbol_language_diagnostics(Some(&path.source.file_path), 0)
            } else {
                Vec::new()
            },
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_query_tool<R: tauri::Runtime>(
    _workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let Some(query) = get_str_arg(args, &["query", "question", "task"]) else {
        return ToolResult::err("symbol_query requires 'query'");
    };
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let relationships = match parse_relationship_types_arg(args) {
        Ok(values) => values,
        Err(err) => return ToolResult::err(err),
    };
    let direction = match parse_symbol_trace_direction_arg(args) {
        Ok(direction) => direction,
        Err(err) => return ToolResult::err(err),
    };
    let max_depth = get_bounded_usize_arg(args, &["depth", "max_depth"], 2, 4).max(1);
    let edge_limit = get_bounded_usize_arg(args, &["edge_limit", "limit"], 120, 300);
    let node_limit = get_bounded_usize_arg(args, &["node_limit", "max_nodes"], 120, 200);
    let per_node_limit = get_bounded_usize_arg(args, &["per_node_limit"], 16, 50);
    let max_seeds = get_bounded_usize_arg(args, &["max_seeds"], 3, 5).max(1);
    let min_confidence = get_bounded_f32_arg(args, &["min_confidence"], 0.5, 0.0, 1.0);
    let token_budget = get_bounded_usize_arg(args, &["token_budget"], 2_000, 8_000).max(400);
    let started = Instant::now();
    let mut payload = match build_symbol_query_context(
        &service,
        &query,
        &relationships,
        direction,
        max_depth,
        edge_limit,
        node_limit,
        per_node_limit,
        max_seeds,
        min_confidence,
        token_budget,
    ) {
        Ok(payload) => payload,
        Err(err) => return ToolResult::err(err),
    };
    payload["_meta"] = serde_json::json!({
        "tool": "symbol_query",
        "source": "language_service",
        "timing_ms": started.elapsed().as_millis(),
        "index_health": service.index_health_snapshot(),
        "direction": direction.as_str(),
        "relationship_types": relationships.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "max_depth": max_depth,
        "per_node_limit": per_node_limit,
        "min_confidence": min_confidence,
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_architecture_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let scope = match get_str_arg(args, &["scope", "path", "directory"]) {
        Some(path) => match symbol_path_arg(workspace_root, &path) {
            Ok(path) if path == "." || path.is_empty() => None,
            Ok(path) => Some(path),
            Err(err) => return ToolResult::err(err),
        },
        None => None,
    };
    let relationship_types = match parse_relationship_types_arg(args) {
        Ok(relationship_types) => relationship_types,
        Err(err) => return ToolResult::err(err),
    };
    let requested_max_modules =
        get_bounded_usize_arg(args, &["max_modules", "module_limit"], 160, 1_000).max(2);
    let requested_max_edges =
        get_bounded_usize_arg(args, &["max_edges", "edge_limit"], 320, 2_000).max(1);
    let requested_max_communities =
        get_bounded_usize_arg(args, &["max_communities"], 20, 50).max(1);
    let min_confidence = get_bounded_f32_arg(args, &["min_confidence"], 0.5, 0.0, 1.0);
    let token_budget = get_bounded_usize_arg(args, &["token_budget"], 5_000, 12_000).max(1_000);
    let max_modules = requested_max_modules.min((token_budget / 100).max(16));
    let max_edges = requested_max_edges.min((token_budget / 140).max(20));
    let max_communities = requested_max_communities.min((token_budget / 350).max(4));
    let started = Instant::now();
    let snapshot = match service.build_architecture_snapshot(
        scope.as_deref(),
        &relationship_types,
        min_confidence,
        max_modules,
        max_edges,
        max_communities,
    ) {
        Ok(snapshot) => snapshot,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let mut payload = serde_json::to_value(&snapshot).unwrap_or_else(|_| serde_json::json!({}));
    payload["_meta"] = serde_json::json!({
        "tool": "symbol_architecture",
        "source": "language_service",
        "timing_ms": started.elapsed().as_millis(),
        "index_health": service.index_health_snapshot(),
        "algorithm": "confidence_weighted_file_graph_with_deterministic_modularity_local_moving",
        "relationship_types": relationship_types.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "token_budget": token_budget,
        "requested_limits": {
            "max_modules": requested_max_modules,
            "max_edges": requested_max_edges,
            "max_communities": requested_max_communities,
        },
        "applied_limits": {
            "max_modules": max_modules,
            "max_edges": max_edges,
            "max_communities": max_communities,
        },
        "min_confidence": min_confidence,
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

fn symbol_schema_tool<R: tauri::Runtime>(
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    let service = match language_service_from_app_handle(app_handle) {
        Ok(service) => service,
        Err(err) => return ToolResult::err(err),
    };
    let scope_path = args
        .get("path")
        .or_else(|| args.get("scope"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let started = Instant::now();
    let schema = match service.index_schema_snapshot_for_path(scope_path) {
        Ok(schema) => schema,
        Err(err) => return ToolResult::err(err.to_string()),
    };
    let scope_meta = schema.scope.as_ref().map(|scope| {
        serde_json::json!({
            "requested_path": scope.requested_path,
            "normalized_path": scope.normalized_path,
            "root_totals": scope.root_totals,
            "scoped_totals": schema.totals,
        })
    });
    let payload = serde_json::json!({
        "schema": schema,
        "_meta": {
            "tool": "symbol_schema",
            "source": "language_service",
            "timing_ms": started.elapsed().as_millis(),
            "scope": scope_meta,
            "index_health": service.index_health_snapshot(),
            "language_support": language_support_schema_meta_json(scope_path),
        }
    });
    ToolResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

// Reject patch pairs that cannot change the file so callers never write
// unchanged content back and report a successful edit.
fn validate_patch_pair(old_text: &str, new_text: &str) -> Result<(), String> {
    if old_text == new_text {
        return Err(
            "patch makes no changes: old_text and new_text are identical. Re-read the current content with read_file_range and retry with the actual text to replace.".to_string(),
        );
    }
    if old_text.is_empty() {
        return Err(
            "old_text is empty. apply_patch only replaces existing text: provide non-empty old_text copied exactly from the file, or use write_file to create or fully rewrite a file.".to_string(),
        );
    }
    Ok(())
}

pub fn apply_patch_to_string(
    content: &str,
    old_text: &str,
    new_text: &str,
) -> Result<String, String> {
    validate_patch_pair(old_text, new_text)?;

    let mut exact_matches = content.match_indices(old_text);
    if let Some((pos, _)) = exact_matches.next() {
        if exact_matches.next().is_some() {
            return Err(
                "Ambiguous match: old_text appears multiple times (exact match). Please provide more unique context."
                    .to_string(),
            );
        }

        let mut out = String::with_capacity(content.len() - old_text.len() + new_text.len());
        out.push_str(&content[..pos]);
        out.push_str(new_text);
        out.push_str(&content[pos + old_text.len()..]);
        return Ok(out);
    }

    if let Some(result) = apply_patch_whitespace_recovery(content, old_text, new_text) {
        return result;
    }

    Err(old_text_not_found_error(content, old_text))
}

// Recovery shift between the file's leading indentation and old_text's.
// The file's indentation always wins: the shift observed on the matched
// lines is re-applied to new_text, so a recovered patch can never
// re-indent code relative to its surroundings.
#[derive(Debug, Clone, PartialEq)]
enum IndentShift {
    Unchanged,
    Add(String),
    Remove(String),
}

fn leading_whitespace(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

// Byte span (start, end-excluding-line-terminator) of every line.
fn content_line_spans(content: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    for segment in content.split_inclusive('\n') {
        let end = start + segment.len();
        let text = segment.strip_suffix('\n').unwrap_or(segment);
        let text = text.strip_suffix('\r').unwrap_or(text);
        spans.push((start, start + text.len()));
        start = end;
    }
    if spans.is_empty() {
        spans.push((0, content.len()));
    }
    spans
}

// Returns the uniform indent shift if every window line equals the
// corresponding old_text line ignoring trailing whitespace, and (when
// allow_indent_shift is set) one consistent leading-indentation change.
fn window_indent_shift(
    window: &[&str],
    old_lines: &[&str],
    allow_indent_shift: bool,
) -> Option<IndentShift> {
    let mut shift: Option<IndentShift> = None;
    for (file_line, old_line) in window.iter().zip(old_lines.iter()) {
        let file_trimmed = file_line.trim_end();
        let old_trimmed = old_line.trim_end();
        if !allow_indent_shift {
            if file_trimmed != old_trimmed {
                return None;
            }
            continue;
        }
        if file_trimmed.trim_start() != old_trimmed.trim_start() {
            return None;
        }
        if file_trimmed.trim_start().is_empty() {
            // Blank lines do not constrain the shift.
            continue;
        }
        let file_lead = leading_whitespace(file_trimmed);
        let old_lead = leading_whitespace(old_trimmed);
        let line_shift = if file_lead == old_lead {
            IndentShift::Unchanged
        } else if let Some(prefix) = file_lead.strip_suffix(old_lead) {
            IndentShift::Add(prefix.to_string())
        } else {
            IndentShift::Remove(old_lead.strip_suffix(file_lead)?.to_string())
        };
        match &shift {
            None => shift = Some(line_shift),
            Some(existing) if *existing == line_shift => {}
            Some(_) => return None,
        }
    }
    Some(shift.unwrap_or(IndentShift::Unchanged))
}

fn apply_indent_shift(new_text: &str, shift: &IndentShift) -> String {
    let lines: Vec<String> = new_text
        .lines()
        .map(|line| match shift {
            IndentShift::Unchanged => line.to_string(),
            IndentShift::Add(prefix) => {
                if line.trim().is_empty() {
                    line.to_string()
                } else {
                    format!("{prefix}{line}")
                }
            }
            IndentShift::Remove(prefix) => line
                .strip_prefix(prefix.as_str())
                .unwrap_or(line)
                .to_string(),
        })
        .collect();
    lines.join("\n")
}

// Line-based whitespace recovery, attempted only after an exact match
// fails. Pass 1 tolerates trailing-whitespace drift; pass 2 additionally
// allows one uniform leading-indentation shift, re-applied to new_text.
// Content differences beyond whitespace never match, and an ambiguous
// normalized match is an error rather than a guess.
fn apply_patch_whitespace_recovery(
    content: &str,
    old_text: &str,
    new_text: &str,
) -> Option<Result<String, String>> {
    let old_lines: Vec<&str> = old_text.lines().collect();
    if old_lines.is_empty() || old_lines.iter().all(|line| line.trim().is_empty()) {
        return None;
    }
    let line_spans = content_line_spans(content);
    if line_spans.len() < old_lines.len() {
        return None;
    }
    let content_lines: Vec<&str> = line_spans
        .iter()
        .map(|&(start, end)| &content[start..end])
        .collect();

    for allow_indent_shift in [false, true] {
        let mut found: Option<(usize, IndentShift)> = None;
        let mut match_count = 0usize;
        for start in 0..=(content_lines.len() - old_lines.len()) {
            let window = &content_lines[start..start + old_lines.len()];
            if let Some(shift) = window_indent_shift(window, &old_lines, allow_indent_shift) {
                match_count += 1;
                if found.is_none() {
                    found = Some((start, shift));
                }
            }
        }
        if match_count > 1 {
            return Some(Err(format!(
                "Ambiguous match: old_text matches {match_count} locations after whitespace normalization. Please provide more unique context."
            )));
        }
        if let Some((start, shift)) = found {
            let region_start = line_spans[start].0;
            let region_end = line_spans[start + old_lines.len() - 1].1;
            let replacement = apply_indent_shift(new_text, &shift);
            let mut out = String::with_capacity(
                content.len() - (region_end - region_start) + replacement.len(),
            );
            out.push_str(&content[..region_start]);
            out.push_str(&replacement);
            out.push_str(&content[region_end..]);
            return Some(Ok(out));
        }
    }
    None
}

/// Fold Unicode punctuation confusables to ASCII for DIAGNOSIS only — never
/// for applying a patch (we cannot know whether a punctuation difference in
/// new_text is intended, so auto-recovery could silently downgrade the file's
/// typography). Returns the folded string plus a byte map from folded offsets
/// back to original offsets (with an end sentinel).
fn fold_punctuation_confusables(text: &str) -> (String, Vec<usize>) {
    let mut folded = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len() + 1);
    for (offset, ch) in text.char_indices() {
        let replacement: &str = match ch {
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
            | '\u{2212}' => "-",
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => "'",
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => "\"",
            '\u{00A0}' | '\u{2007}' | '\u{202F}' => " ",
            '\u{2026}' => "...",
            _ => {
                let before = folded.len();
                folded.push(ch);
                for _ in before..folded.len() {
                    map.push(offset);
                }
                continue;
            }
        };
        for _ in 0..replacement.len() {
            map.push(offset);
        }
        folded.push_str(replacement);
    }
    map.push(text.len());
    (folded, map)
}

/// When exact and whitespace-normalized matching both fail, check whether the
/// ONLY difference is Unicode punctuation (em/en dashes vs '-', curly vs
/// straight quotes, NBSP vs space, ellipsis). Models routinely ASCII-fold
/// these when retyping text, then burn turns on inscrutable "not found"
/// errors. Returns a precise description of the first differing characters.
fn punctuation_confusable_hint(content: &str, old_text: &str) -> Option<String> {
    let (folded_content, content_map) = fold_punctuation_confusables(content);
    let (folded_old, _) = fold_punctuation_confusables(old_text);
    if folded_old.is_empty() {
        return None;
    }
    let mut matches = folded_content.match_indices(&folded_old);
    let (pos, _) = matches.next()?;
    if matches.next().is_some() {
        return Some(
            "Multiple regions match old_text when Unicode punctuation (dashes, curly quotes, non-breaking spaces, ellipses) is normalized — the file uses punctuation variants old_text does not. Copy the text exactly from read_file_range.".to_string(),
        );
    }
    let start = content_map[pos];
    let end = content_map[pos + folded_old.len()];
    let region = content.get(start..end)?;
    let line = content[..start].bytes().filter(|byte| *byte == b'\n').count() + 1;
    // Char-wise zip drifts after a fold that changes char counts ('…' vs
    // "..."), but the FIRST difference — the actionable one — is exact.
    let mut differences = Vec::new();
    for (file_char, old_char) in region.chars().zip(old_text.chars()) {
        if file_char != old_char {
            differences.push(format!(
                "file has '{file_char}' (U+{:04X}) where old_text has '{old_char}' (U+{:04X})",
                file_char as u32, old_char as u32
            ));
            if differences.len() >= 3 {
                break;
            }
        }
    }
    if differences.is_empty() {
        return None;
    }
    Some(format!(
        "A near-identical region exists at line {line} differing only in Unicode punctuation: {}.",
        differences.join("; ")
    ))
}

fn old_text_not_found_error(content: &str, old_text: &str) -> String {
    let mut message = format!(
        "old_text not found in file (searched {} chars) after exact and whitespace-normalized matching.",
        old_text.len()
    );
    if let Some(hint) = punctuation_confusable_hint(content, old_text) {
        message.push(' ');
        message.push_str(&hint);
    } else if let Some(anchor) = old_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        if let Some(line_index) = content.lines().position(|line| line.trim() == anchor) {
            message.push_str(&format!(
                " The first line of old_text does appear at line {}, but the surrounding lines differ from the file.",
                line_index + 1
            ));
        }
    }
    message.push_str(
        " Re-read the current content with read_file_range and retry with old_text copied exactly from it.",
    );
    message
}

fn line_window_byte_range(
    content: &str,
    start_line: usize,
    end_line: Option<usize>,
) -> Result<(usize, usize), String> {
    if start_line == 0 {
        return Err("start_line must be 1-indexed".to_string());
    }

    let last_line = content.lines().count().max(1);
    let start = start_line.min(last_line);
    let end = end_line.unwrap_or(start).max(start).min(last_line);
    let mut current_line = 1;
    let mut start_byte = 0;
    let mut end_byte = content.len();

    for (idx, ch) in content.char_indices() {
        if current_line == start {
            start_byte = idx;
            break;
        }
        if ch == '\n' {
            current_line += 1;
        }
    }

    current_line = 1;
    for (idx, ch) in content.char_indices() {
        if current_line > end {
            end_byte = idx;
            break;
        }
        if ch == '\n' {
            current_line += 1;
        }
    }

    Ok((start_byte, end_byte))
}

pub fn apply_patch_to_string_with_line_hint(
    content: &str,
    old_text: &str,
    new_text: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<String, String> {
    validate_patch_pair(old_text, new_text)?;
    let Some(start_line) = start_line else {
        return apply_patch_to_string(content, old_text, new_text);
    };
    let (window_start, window_end) = line_window_byte_range(content, start_line, end_line)?;
    let window = &content[window_start..window_end];

    let mut exact_matches = window.match_indices(old_text);
    if let Some((relative_pos, _)) = exact_matches.next() {
        if exact_matches.next().is_some() {
            return Err(format!(
                "Ambiguous match: old_text appears multiple times within line hint {}-{}. Please provide more unique context.",
                start_line,
                end_line.unwrap_or(start_line)
            ));
        }

        let pos = window_start + relative_pos;
        let mut out = String::with_capacity(content.len() - old_text.len() + new_text.len());
        out.push_str(&content[..pos]);
        out.push_str(new_text);
        out.push_str(&content[pos + old_text.len()..]);
        return Ok(out);
    }

    if let Some(result) = apply_patch_whitespace_recovery(window, old_text, new_text) {
        return result.map(|patched_window| {
            let mut out =
                String::with_capacity(content.len() - window.len() + patched_window.len());
            out.push_str(&content[..window_start]);
            out.push_str(&patched_window);
            out.push_str(&content[window_end..]);
            out
        });
    }

    Err(format!(
        "old_text not found in hinted line range {}-{} (searched {} chars) after exact and whitespace-normalized matching. Re-read the current content with read_file_range and retry with old_text copied exactly from it.",
        start_line,
        end_line.unwrap_or(start_line),
        old_text.len()
    ))
}

#[derive(Debug, Clone)]
struct PatchHunk {
    old_text: String,
    new_text: String,
    start_line: Option<usize>,
    end_line: Option<usize>,
}

fn apply_multi_patch_to_string(content: &str, patches: &[PatchHunk]) -> Result<String, String> {
    if patches.is_empty() {
        return Err("No patches provided".to_string());
    }

    let mut working = content.to_string();
    for (idx, patch) in patches.iter().enumerate() {
        match apply_patch_to_string_with_line_hint(
            &working,
            &patch.old_text,
            &patch.new_text,
            patch.start_line,
            patch.end_line,
        ) {
            Ok(new_content) => working = new_content,
            Err(e) => {
                return Err(format!("Patch {} failed (no changes made): {}", idx + 1, e));
            }
        }
    }

    Ok(working)
}

struct SemanticPatchWrite {
    file_path: String,
    abs_path: PathBuf,
    original_content: String,
    new_content: String,
}

struct StagedSemanticPatchWrite {
    write: SemanticPatchWrite,
    temp_path: PathBuf,
    backup_path: PathBuf,
}

fn semantic_patch_sidecar_path(
    abs_path: &Path,
    stage_id: &str,
    idx: usize,
    suffix: &str,
) -> PathBuf {
    let file_name = abs_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("semantic-patch");
    let sidecar_name = format!(
        ".{}.zblade-semantic-{}-{}.{}",
        file_name, stage_id, idx, suffix
    );
    abs_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(sidecar_name)
}

fn write_synced_file(path: &Path, content: &str) -> Result<(), String> {
    let mut file = fs::File::create(path)
        .map_err(|error| format!("create {} failed: {}", path.display(), error))?;
    file.write_all(content.as_bytes())
        .map_err(|error| format!("write {} failed: {}", path.display(), error))?;
    file.sync_all()
        .map_err(|error| format!("sync {} failed: {}", path.display(), error))
}

fn cleanup_semantic_patch_stage_files(staged_writes: &[StagedSemanticPatchWrite]) {
    for staged in staged_writes {
        let _ = fs::remove_file(&staged.temp_path);
        let _ = fs::remove_file(&staged.backup_path);
    }
}

fn cleanup_semantic_patch_backups(staged_writes: &[StagedSemanticPatchWrite]) {
    for staged in staged_writes {
        let _ = fs::remove_file(&staged.backup_path);
    }
}

fn stage_semantic_patch_writes(
    writes: Vec<SemanticPatchWrite>,
) -> Result<Vec<StagedSemanticPatchWrite>, String> {
    let stage_id = uuid::Uuid::new_v4().simple().to_string();
    let mut staged_writes = Vec::with_capacity(writes.len());

    for (idx, write) in writes.into_iter().enumerate() {
        let temp_path = semantic_patch_sidecar_path(&write.abs_path, &stage_id, idx, "tmp");
        let backup_path = semantic_patch_sidecar_path(&write.abs_path, &stage_id, idx, "bak");

        if let Err(error) = write_synced_file(&temp_path, &write.new_content) {
            let _ = fs::remove_file(&temp_path);
            cleanup_semantic_patch_stage_files(&staged_writes);
            return Err(format!("Failed to stage {}: {}", write.file_path, error));
        }

        staged_writes.push(StagedSemanticPatchWrite {
            write,
            temp_path,
            backup_path,
        });
    }

    Ok(staged_writes)
}

fn parse_semantic_patch_args(
    args: &HashMap<String, serde_json::Value>,
) -> Result<Option<crate::semantic_patch::SemanticPatch>, String> {
    let Some(patch_value) = args.get("semantic_patch").or_else(|| args.get("patch")) else {
        return Ok(None);
    };

    if !patch_value.is_object() {
        return Err("semantic_patch must be an object".to_string());
    }

    serde_json::from_value::<crate::semantic_patch::SemanticPatch>(patch_value.clone())
        .map(Some)
        .map_err(|error| format!("invalid semantic_patch payload: {}", error))
}

fn collect_semantic_patch_writes(
    workspace_root: &Path,
    result: crate::semantic_patch::ApplyResult,
) -> Result<Vec<SemanticPatchWrite>, String> {
    let mut writes = Vec::with_capacity(1 + result.additional_changes.len());
    let mut seen_paths = std::collections::HashSet::with_capacity(1 + result.additional_changes.len());

    let primary_abs = validate_path_under_workspace(workspace_root, Path::new(&result.file_path))?;
    seen_paths.insert(primary_abs.clone());
    writes.push(SemanticPatchWrite {
        file_path: result.file_path,
        abs_path: primary_abs,
        original_content: result.original_content,
        new_content: result.new_content,
    });

    for change in result.additional_changes {
        let abs_path = validate_path_under_workspace(workspace_root, Path::new(&change.file_path))?;
        if !seen_paths.insert(abs_path.clone()) {
            return Err(format!(
                "semantic patch produced duplicate write target: {}",
                change.file_path
            ));
        }
        writes.push(SemanticPatchWrite {
            file_path: change.file_path,
            abs_path,
            original_content: change.original_content,
            new_content: change.new_content,
        });
    }

    Ok(writes)
}

fn rollback_semantic_patch_writes(
    service: &std::sync::Arc<crate::language_service::LanguageService>,
    staged_writes: &[StagedSemanticPatchWrite],
    applied_count: usize,
) {
    for staged in staged_writes.iter().take(applied_count).rev() {
        let _ = fs::remove_file(&staged.write.abs_path);
        if fs::rename(&staged.backup_path, &staged.write.abs_path).is_err() {
            let _ = fs::write(&staged.write.abs_path, &staged.write.original_content);
        }
        let _ = service.did_save(&staged.write.file_path, &staged.write.original_content);
    }
    cleanup_semantic_patch_stage_files(staged_writes);
}

fn apply_semantic_patch_writes_with_service<F>(
    workspace_root: &Path,
    service: &std::sync::Arc<crate::language_service::LanguageService>,
    patch: &crate::semantic_patch::SemanticPatch,
    before_commit: F,
) -> Result<Vec<SemanticPatchWrite>, String>
where
    F: FnOnce(&[SemanticPatchWrite]),
{
    let _work = service.lifetime.enter().map_err(|error| error.to_string())?;
    let applier = crate::semantic_patch::PatchApplier::new(service.clone());
    let result = applier.apply(patch).map_err(|error| error.to_string())?;
    let writes = collect_semantic_patch_writes(workspace_root, result)?;
    before_commit(&writes);
    service.lifetime.check().map_err(|error| error.to_string())?;
    let staged_writes = stage_semantic_patch_writes(writes)?;
    let mut applied_count = 0usize;

    for staged in &staged_writes {
        if let Err(error) = fs::rename(&staged.write.abs_path, &staged.backup_path) {
            rollback_semantic_patch_writes(service, &staged_writes, applied_count);
            return Err(format!(
                "Failed to backup {}: {}",
                staged.write.file_path, error
            ));
        }
        if let Err(error) = fs::rename(&staged.temp_path, &staged.write.abs_path) {
            let _ = fs::rename(&staged.backup_path, &staged.write.abs_path);
            rollback_semantic_patch_writes(service, &staged_writes, applied_count);
            return Err(format!(
                "Failed to commit {}: {}",
                staged.write.file_path, error
            ));
        }
        applied_count += 1;
    }

    for staged in &staged_writes {
        if let Err(error) = service.did_save(&staged.write.file_path, &staged.write.new_content) {
            rollback_semantic_patch_writes(service, &staged_writes, applied_count);
            return Err(format!(
                "Failed to index {}: {}",
                staged.write.file_path, error
            ));
        }
    }

    cleanup_semantic_patch_backups(&staged_writes);
    Ok(staged_writes
        .into_iter()
        .map(|staged| staged.write)
        .collect())
}

#[cfg(test)]
fn apply_semantic_patch_with_service(
    workspace_root: &Path,
    service: &std::sync::Arc<crate::language_service::LanguageService>,
    patch: &crate::semantic_patch::SemanticPatch,
) -> Result<Vec<String>, String> {
    Ok(
        apply_semantic_patch_writes_with_service(workspace_root, service, patch, |_| {})?
            .into_iter()
            .map(|write| write.file_path)
            .collect(),
    )
}

fn emit_change_applied_for_paths<R: tauri::Runtime>(
    app_handle: &tauri::AppHandle<R>,
    change_id: &str,
    file_paths: &[String],
) {
    if file_paths.is_empty() {
        return;
    }

    use tauri::Emitter;

    crate::blade_event_scheduler::queue_refresh_explorer(app_handle);
    let _ = app_handle.emit(
        crate::events::event_names::CHANGE_APPLIED,
        crate::events::ChangeAppliedPayload {
            change_id: change_id.to_string(),
            file_path: file_paths[0].clone(),
            file_paths: file_paths.to_vec(),
        },
    );
}

pub(crate) fn sync_after_tool_write<R: tauri::Runtime>(
    app_handle: Option<&tauri::AppHandle<R>>,
    change_id: &str,
    abs_path: &Path,
    display_path: &str,
) {
    if let Some(handle) = app_handle {
        crate::file_state_sync::sync_from_disk_after_write(handle, abs_path);
        let changed_paths = vec![display_path.to_string()];
        emit_change_applied_for_paths(handle, change_id, &changed_paths);
    }
}

pub(crate) struct ToolWriteTracking {
    pub(crate) change_id: String,
    snapshot_id: String,
    base_content: String,
}

pub(crate) fn prepare_tool_write_tracking<R: tauri::Runtime>(
    app_handle: Option<&tauri::AppHandle<R>>,
    change_id: &str,
    abs_path: &Path,
    original_content: &str,
) -> Option<ToolWriteTracking> {
    let handle = app_handle?;
    use tauri::Manager;
    let state = handle.state::<crate::app_state::AppState>();

    if let Some(existing_change) = state
        .uncommitted_changes
        .get_by_path(&abs_path.to_path_buf())
    {
        let base_content = state
            .history_service()
            .ok()
            .and_then(|history_service| {
                history_service
                    .get_snapshot_content(&existing_change.snapshot_id)
                    .ok()
            })
            .unwrap_or_else(|| original_content.to_string());
        return Some(ToolWriteTracking {
            change_id: existing_change.id,
            snapshot_id: existing_change.snapshot_id,
            base_content,
        });
    }

    let history_service = match state.history_service() {
        Ok(service) => service,
        Err(error) => {
            eprintln!(
                "[HISTORY] Failed to initialize history service for {}: {}",
                abs_path.display(),
                error
            );
            return None;
        }
    };

    let snapshot = if abs_path.exists() {
        history_service.create_snapshot(abs_path, Some(change_id.to_string()))
    } else {
        history_service.create_missing_file_snapshot(abs_path, Some(change_id.to_string()))
    };

    match snapshot {
        Ok(entry) => {
            use tauri::Emitter;
            let snapshot_id = entry.id.clone();
            let _ = handle.emit(
                crate::events::event_names::HISTORY_ENTRY_ADDED,
                crate::events::HistoryEntryAddedPayload { entry },
            );
            Some(ToolWriteTracking {
                change_id: change_id.to_string(),
                snapshot_id,
                base_content: original_content.to_string(),
            })
        }
        Err(error) => {
            eprintln!(
                "[HISTORY] Failed to create snapshot for {}: {}",
                abs_path.display(),
                error
            );
            None
        }
    }
}

pub(crate) fn track_tool_write<R: tauri::Runtime>(
    app_handle: Option<&tauri::AppHandle<R>>,
    abs_path: &Path,
    tracking: Option<ToolWriteTracking>,
) {
    let Some(handle) = app_handle else {
        return;
    };
    let Some(tracking) = tracking else {
        return;
    };

    use tauri::Manager;
    let state = handle.state::<crate::app_state::AppState>();
    let new_content = fs::read_to_string(abs_path).unwrap_or_default();
    let diff =
        crate::uncommitted_changes::generate_unified_diff(&tracking.base_content, &new_content);
    let (added, removed) = crate::uncommitted_changes::count_diff_stats(&diff);

    let uncommitted = crate::uncommitted_changes::UncommittedChange {
        id: tracking.change_id,
        file_path: abs_path.to_path_buf(),
        snapshot_id: tracking.snapshot_id,
        unified_diff: diff,
        added_lines: added,
        removed_lines: removed,
        timestamp: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
        file_modified_ms: crate::uncommitted_changes::file_modified_ms(&abs_path.to_path_buf()),
    };

    state.uncommitted_changes.track(uncommitted);
}

fn apply_edit_tool<R: tauri::Runtime>(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
    app_handle: Option<&tauri::AppHandle<R>>,
) -> ToolResult {
    match parse_semantic_patch_args(args) {
        Ok(Some(patch)) => {
            let service = match language_service_from_app_handle(app_handle) {
                Ok(service) => service,
                Err(err) => return ToolResult::err(err),
            };

            let mut tracking = Vec::<(PathBuf, Option<ToolWriteTracking>)>::new();
            return match apply_semantic_patch_writes_with_service(
                workspace_root,
                &service,
                &patch,
                |writes| {
                    tracking = writes
                        .iter()
                        .map(|write| {
                            (
                                write.abs_path.clone(),
                                prepare_tool_write_tracking(
                                    app_handle,
                                    &patch.id,
                                    &write.abs_path,
                                    &write.original_content,
                                ),
                            )
                        })
                        .collect();
                },
            ) {
                Ok(writes) => {
                    if let Some(handle) = app_handle {
                        for (abs_path, item) in tracking {
                            track_tool_write(app_handle, &abs_path, item);
                            crate::file_state_sync::sync_from_disk_after_write(handle, &abs_path);
                        }
                        let paths = writes
                            .iter()
                            .map(|write| write.file_path.clone())
                            .collect::<Vec<_>>();
                        emit_change_applied_for_paths(handle, &patch.id, &paths);
                    }

                    let paths = writes
                        .into_iter()
                        .map(|write| write.file_path)
                        .collect::<Vec<_>>();
                    ToolResult::ok(format!("Applied semantic patch to {}", paths.join(", ")))
                }
                Err(err) => ToolResult::err(err),
            };
        }
        Ok(None) => {}
        Err(err) => return ToolResult::err(err),
    }

    let Some(path) = get_str_arg(args, &["path", "file_path", "filepath", "filename"]) else {
        return ToolResult::err("missing required arg: path (or file_path)");
    };

    let abs = match validate_path_under_workspace(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    match fs::metadata(&abs) {
        Ok(meta) if meta.len() > MAX_TOOL_READ_FILE_BYTES => {
            return ToolResult::err(format!(
                "file exceeds maximum read size ({} bytes > {} bytes): {}",
                meta.len(),
                MAX_TOOL_READ_FILE_BYTES,
                path
            ));
        }
        Ok(_) => {}
        Err(e) => return ToolResult::err(e.to_string()),
    }

    let content = match fs::read_to_string(&abs) {
        Ok(s) => s,
        Err(e) => return ToolResult::err(e.to_string()),
    };
    let change_id = get_str_arg(args, &["id", "change_id", "tool_call_id"])
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // Check for new multi-patch format first
    if let Some(patches_value) = args.get("patches") {
        if let Some(patches_array) = patches_value.as_array() {
            // Parse patches array
            let mut patches = Vec::new();

            for (idx, patch_value) in patches_array.iter().enumerate() {
                let Some(patch_obj) = patch_value.as_object() else {
                    return ToolResult::err(format!("Patch {} is not an object", idx + 1));
                };

                let Some(old_text) = patch_obj.get("old_text").and_then(|v| v.as_str()) else {
                    return ToolResult::err(format!("Patch {} missing old_text", idx + 1));
                };

                let Some(new_text) = patch_obj.get("new_text").and_then(|v| v.as_str()) else {
                    return ToolResult::err(format!("Patch {} missing new_text", idx + 1));
                };

                if let Err(e) = validate_patch_pair(old_text, new_text) {
                    return ToolResult::err(format!("Patch {} invalid: {}", idx + 1, e));
                }

                let start_line = patch_obj
                    .get("start_line")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);
                let end_line = patch_obj
                    .get("end_line")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize);

                patches.push(PatchHunk {
                    old_text: old_text.to_string(),
                    new_text: new_text.to_string(),
                    start_line,
                    end_line,
                });
            }

            if patches.is_empty() {
                return ToolResult::err("patches array is empty");
            }

            // Apply multi-patch atomically
            match apply_multi_patch_to_string(&content, &patches) {
                Ok(new_content) => {
                    if new_content == content {
                        return ToolResult::err(
                            "patch makes no changes: resulting content is identical to the current file",
                        );
                    }
                    let tracking =
                        prepare_tool_write_tracking(app_handle, &change_id, &abs, &content);
                    match fs::write(&abs, new_content.as_bytes()) {
                        Ok(()) => {
                            track_tool_write(app_handle, &abs, tracking);
                            sync_after_tool_write(app_handle, &change_id, &abs, &path);
                            let count = patches.len();
                            ToolResult::ok(format!(
                                "Applied {} patch{} atomically to {}",
                                count,
                                if count == 1 { "" } else { "es" },
                                path
                            ))
                        }
                        Err(e) => ToolResult::err(format!("Failed to write file: {}", e)),
                    }
                }
                Err(e) => ToolResult::err(e),
            }
        } else {
            ToolResult::err("patches must be an array")
        }
    } else {
        // Legacy single-patch format
        let Some(old_text) = get_str_arg(args, &["old_text", "old_content", "old", "from"]) else {
            return ToolResult::err(
                "missing required arg: old_text (or old_content/old/from) or patches array",
            );
        };
        let Some(new_text) = get_str_arg(args, &["new_text", "new_content", "new", "to"]) else {
            return ToolResult::err("missing required arg: new_text (or new_content/new/to)");
        };
        let start_line = args
            .get("start_line")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);
        let end_line = args
            .get("end_line")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize);

        if let Err(e) = validate_patch_pair(&old_text, &new_text) {
            return ToolResult::err(e);
        }

        match apply_patch_to_string_with_line_hint(
            &content, &old_text, &new_text, start_line, end_line,
        ) {
            Ok(new_content) => {
                if new_content == content {
                    return ToolResult::err(
                        "patch makes no changes: resulting content is identical to the current file",
                    );
                }
                let tracking = prepare_tool_write_tracking(app_handle, &change_id, &abs, &content);
                match fs::write(&abs, new_content.as_bytes()) {
                    Ok(()) => {
                        track_tool_write(app_handle, &abs, tracking);
                        sync_after_tool_write(app_handle, &change_id, &abs, &path);
                        ToolResult::ok(format!("Applied edit to {}", path))
                    }
                    Err(e) => ToolResult::err(e.to_string()),
                }
            }
            Err(e) => ToolResult::err(e),
        }
    }
}

/// Default limit for directory entries (inspired by Codex's 25, but slightly higher)
const DEFAULT_LIST_LIMIT: usize = 50;
/// Maximum limit to prevent abuse
const MAX_LIST_LIMIT: usize = 200;
/// Default depth for directory traversal
const DEFAULT_LIST_DEPTH: usize = 2;
/// Indentation spaces per depth level (like Codex)
const INDENT_SPACES: usize = 2;

/// Directories to always ignore regardless of gitignore settings
/// (inspired by opencode, cline, roo-code)
const DIRS_TO_ALWAYS_IGNORE: &[&str] = &[
    "node_modules",
    "__pycache__",
    ".git",
    "target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    "vendor",
    ".venv",
    "venv",
    "env",
    ".cargo",
    ".rustup",
    "tmp",
    "temp",
    ".cache",
    "cache",
    "coverage",
    ".coverage",
    "logs",
    "Pods",
    ".idea",
    ".vscode",
    "obj",
    "bin",
    ".zig-cache",
    "zig-out",
];

fn get_workspace_structure(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
) -> ToolResult {
    let path = get_str_arg(args, &["path", "dir", "directory"]).unwrap_or_else(|| ".".to_string());
    let depth = args
        .get("max_depth")
        .or_else(|| args.get("depth"))
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_LIST_DEPTH as u64) as usize;
    let include_hidden = get_bool_arg(args, &["include_hidden"], false);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_LIST_LIMIT as u64) as usize;
    let limit = limit.min(MAX_LIST_LIMIT); // Cap at maximum

    let abs = match validate_path_under_workspace(workspace_root, Path::new(&path)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    // Load gitignore filter if enabled in project settings
    let gitignore_filter = create_gitignore_filter(workspace_root);

    // Collect entries with BFS traversal (like Codex)
    let mut entries: Vec<ListEntry> = Vec::new();
    collect_dir_entries(
        &abs,
        &abs,
        depth,
        include_hidden,
        gitignore_filter.as_ref(),
        &mut entries,
    );

    // Sort entries by path for consistent output
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    // Apply limit
    let truncated = entries.len() > limit;
    let entries: Vec<_> = entries.into_iter().take(limit).collect();

    // Format output (clean indented style like Codex)
    let mut output = format!("Directory: {}\n", abs.to_string_lossy());
    for entry in &entries {
        let indent = " ".repeat(entry.depth * INDENT_SPACES);
        let suffix = if entry.is_dir { "/" } else { "" };
        output.push_str(&format!("{}{}{}\n", indent, entry.name, suffix));
    }

    if truncated {
        output.push_str(&format!(
            "\n(showing {} of more entries, use a more specific path or increase limit)\n",
            limit
        ));
    }

    ToolResult::ok(output)
}

#[derive(Debug)]
struct ListEntry {
    name: String,
    rel_path: String,
    depth: usize,
    is_dir: bool,
}

fn collect_dir_entries(
    base_path: &Path,
    current_path: &Path,
    max_depth: usize,
    include_hidden: bool,
    gitignore_filter: Option<&GitignoreFilter>,
    entries: &mut Vec<ListEntry>,
) {
    let rel_to_base = current_path
        .strip_prefix(base_path)
        .unwrap_or(Path::new(""));
    let current_depth = rel_to_base.components().count();

    if current_depth >= max_depth {
        return;
    }

    let Ok(read_dir) = fs::read_dir(current_path) else {
        return;
    };

    let mut items: Vec<_> = read_dir.filter_map(Result::ok).collect();
    items.sort_by_key(|e| e.file_name());

    for entry in items {
        let name = entry.file_name().to_string_lossy().to_string();

        // Always skip certain directories regardless of gitignore or include_hidden
        if DIRS_TO_ALWAYS_IGNORE.contains(&name.as_str()) {
            continue;
        }

        // Skip hidden files/dirs unless explicitly requested
        if !include_hidden && name.starts_with('.') {
            continue;
        }

        let entry_path = entry.path();

        // Check gitignore filter
        if let Some(filter) = gitignore_filter {
            if filter.should_ignore(&entry_path) {
                continue;
            }
        }

        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let rel_path = entry_path
            .strip_prefix(base_path)
            .unwrap_or(&entry_path)
            .to_string_lossy()
            .to_string();

        entries.push(ListEntry {
            name: name.clone(),
            rel_path: rel_path.clone(),
            depth: current_depth,
            is_dir,
        });

        // Recurse into directories
        if is_dir {
            collect_dir_entries(
                base_path,
                &entry_path,
                max_depth,
                include_hidden,
                gitignore_filter,
                entries,
            );
        }
    }
}

fn find_files(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(pattern) = get_str_arg(args, &["pattern"]) else {
        return ToolResult::err("missing required arg: pattern");
    };

    let ws = match fs::canonicalize(workspace_root) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };

    let base_arg = get_str_arg(args, &["path"]).unwrap_or_else(|| ".".to_string());
    let search_path = match validate_path_under_workspace(workspace_root, Path::new(&base_arg)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .map(|d| d as usize);

    let mut results = Vec::new();
    let walker = if let Some(depth) = max_depth {
        WalkDir::new(&search_path)
            .follow_links(false)
            .max_depth(depth)
    } else {
        WalkDir::new(&search_path).follow_links(false)
    };

    for entry in walker.into_iter().filter_map(|e| e.ok()) {
        if let Some(name) = entry.file_name().to_str() {
            if name.contains(pattern.as_str()) {
                if let Ok(rel_path) = entry.path().strip_prefix(&ws) {
                    results.push(rel_path.display().to_string());
                }
            }
        }
    }

    ToolResult::ok(results.join("\n"))
}

fn find_files_glob(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(pattern) = get_str_arg(args, &["pattern", "glob"]) else {
        return ToolResult::err("missing required arg: pattern");
    };

    let ws = match fs::canonicalize(workspace_root) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };

    // Optional base path within workspace
    let base_arg = get_str_arg(args, &["path"]).unwrap_or_else(|| ".".to_string());
    let abs_base = match validate_path_under_workspace(workspace_root, Path::new(&base_arg)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    let trimmed_pattern = pattern.trim();
    if trimmed_pattern.is_empty() {
        return ToolResult::err("glob pattern cannot be empty");
    }
    let has_drive_prefix = trimmed_pattern.as_bytes().len() >= 2
        && trimmed_pattern.as_bytes()[0].is_ascii_alphabetic()
        && trimmed_pattern.as_bytes()[1] == b':';
    if Path::new(trimmed_pattern).is_absolute()
        || trimmed_pattern.starts_with('/')
        || trimmed_pattern.starts_with('\\')
        || has_drive_prefix
    {
        return ToolResult::err(
            "glob pattern must be relative to the workspace (rooted or drive-prefixed patterns are not allowed)",
        );
    }
    if trimmed_pattern
        .split(['/', '\\'])
        .any(|component| component == "..")
    {
        return ToolResult::err("glob pattern cannot contain parent directory traversal ('..')");
    }

    // Escape literal glob metacharacters in the workspace base path (e.g. `[`, `]`, `*`, `?`)
    // before combining with the user's relative glob pattern.
    let escaped_base = glob::Pattern::escape(&abs_base.to_string_lossy());
    let full_pattern = PathBuf::from(escaped_base).join(trimmed_pattern);
    let pattern_str = full_pattern.to_string_lossy();

    let case_sensitive = args
        .get("case_sensitive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut matches = Vec::new();
    let mut count = 0;
    const MAX_RESULTS: usize = 200;

    let options = glob::MatchOptions {
        case_sensitive,
        require_literal_separator: false,
        require_literal_leading_dot: false,
    };

    match glob::glob_with(&pattern_str, options) {
        Ok(paths) => {
            for entry in paths {
                match entry {
                    Ok(path) => {
                        let Ok(canonical) = fs::canonicalize(&path) else {
                            continue;
                        };
                        if !canonical.starts_with(&ws) || !canonical.is_file() {
                            continue;
                        }
                        let rel = canonical
                            .strip_prefix(&ws)
                            .unwrap_or(&canonical)
                            .to_string_lossy()
                            .to_string();
                        matches.push(rel);
                        count += 1;
                    }
                    Err(e) => eprintln!("Glob error: {:?}", e),
                }
                if count >= MAX_RESULTS {
                    break;
                }
            }
        }
        Err(e) => return ToolResult::err(format!("Invalid glob pattern: {}", e)),
    }

    if matches.is_empty() {
        return ToolResult::ok("No matching files found.");
    }

    let mut output = matches.join("\n");
    if count >= MAX_RESULTS {
        output.push_str(&format!("\n... (truncated after {} results)", MAX_RESULTS));
    }

    ToolResult::ok(output)
}

fn create_directory(
    workspace_root: &Path,
    args: &HashMap<String, serde_json::Value>,
) -> ToolResult {
    let Some(path_str) = get_str_arg(args, &["path"]) else {
        return ToolResult::err("missing required arg: path");
    };

    let path = match resolve_path_in_workspace(workspace_root, Path::new(&path_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    match fs::create_dir_all(&path) {
        Ok(_) => ToolResult::ok(format!("Created directory: {}", path.display())),
        Err(e) => ToolResult::err(format!("Failed to create directory: {}", e)),
    }
}

fn delete_file(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(path_str) = get_str_arg(args, &["path"]) else {
        return ToolResult::err("missing required arg: path");
    };

    let ws = match fs::canonicalize(workspace_root) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };

    let path = match resolve_link_entry_in_workspace(workspace_root, Path::new(&path_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    if path == ws {
        return ToolResult::err("cannot delete workspace root");
    }

    let metadata = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) => return ToolResult::err(format!("Failed to delete file: {}", e)),
    };
    let recursive = args
        .get("recursive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if metadata.file_type().is_dir() {
        if !recursive {
            return ToolResult::err("recursive flag required to delete directories");
        }
        match fs::remove_dir_all(&path) {
            Ok(_) => ToolResult::ok(format!("Deleted directory: {}", path.display())),
            Err(e) => ToolResult::err(format!("Failed to delete directory: {}", e)),
        }
    } else {
        match fs::remove_file(&path) {
            Ok(_) => ToolResult::ok(format!("Deleted file: {}", path.display())),
            Err(e) => ToolResult::err(format!("Failed to delete file: {}", e)),
        }
    }
}

fn move_file(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(source_str) = get_str_arg(args, &["source"]) else {
        return ToolResult::err("missing required arg: source");
    };
    let Some(dest_str) = get_str_arg(args, &["destination"]) else {
        return ToolResult::err("missing required arg: destination");
    };

    let ws = match fs::canonicalize(workspace_root) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };

    let source = match resolve_link_entry_in_workspace(workspace_root, Path::new(&source_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    if source == ws {
        return ToolResult::err("cannot move workspace root");
    }
    if fs::symlink_metadata(&source).is_err() {
        return ToolResult::err(format!("source path does not exist: {}", source.display()));
    }

    let dest = match resolve_path_in_workspace(workspace_root, Path::new(&dest_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    if dest == ws {
        return ToolResult::err("cannot move onto workspace root");
    }

    match fs::rename(&source, &dest) {
        Ok(_) => ToolResult::ok(format!("Moved {} to {}", source.display(), dest.display())),
        Err(e) => ToolResult::err(format!("Failed to move file: {}", e)),
    }
}

fn copy_file(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(source_str) = get_str_arg(args, &["source"]) else {
        return ToolResult::err("missing required arg: source");
    };
    let Some(dest_str) = get_str_arg(args, &["destination"]) else {
        return ToolResult::err("missing required arg: destination");
    };

    let ws = match fs::canonicalize(workspace_root) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(format!("cannot canonicalize workspace: {}", e)),
    };

    let source = match validate_path_under_workspace(workspace_root, Path::new(&source_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    let dest = match resolve_path_in_workspace(workspace_root, Path::new(&dest_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };

    if source.is_dir() {
        // Recursive directory copy
        match copy_dir_recursive(&ws, &source, &dest) {
            Ok(_) => ToolResult::ok(format!(
                "Copied directory {} to {}",
                source.display(),
                dest.display()
            )),
            Err(e) => ToolResult::err(format!("Failed to copy directory: {}", e)),
        }
    } else {
        match fs::copy(&source, &dest) {
            Ok(_) => ToolResult::ok(format!("Copied {} to {}", source.display(), dest.display())),
            Err(e) => ToolResult::err(format!("Failed to copy file: {}", e)),
        }
    }
}

fn copy_dir_recursive(ws: &Path, src: &Path, dst: &Path) -> std::io::Result<()> {
    let canonical_src = fs::canonicalize(src)?;
    let safe_dst = resolve_path_in_workspace(ws, dst)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
    if safe_dst == canonical_src || safe_dst.starts_with(&canonical_src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "cannot copy directory {} into itself ({})",
                canonical_src.display(),
                safe_dst.display()
            ),
        ));
    }
    fs::create_dir_all(&safe_dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = resolve_path_in_workspace(ws, &safe_dst.join(entry.file_name()))
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;

        if ty.is_symlink() {
            let resolved_src = validate_path_under_workspace(ws, &src_path)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
            if resolved_src.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing to recursively copy symlinked directory: {}",
                        src_path.display()
                    ),
                ));
            }
            fs::copy(&resolved_src, &dst_path)?;
        } else if ty.is_dir() {
            copy_dir_recursive(ws, &src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn get_file_info(workspace_root: &Path, args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(path_str) = get_str_arg(args, &["path"]) else {
        return ToolResult::err("missing required arg: path");
    };

    let path = match validate_path_under_workspace(workspace_root, Path::new(&path_str)) {
        Ok(p) => p,
        Err(e) => return ToolResult::err(e),
    };
    match fs::metadata(&path) {
        Ok(metadata) => {
            let info = serde_json::json!({
                "path": path.display().to_string(),
                "size": metadata.len(),
                "is_directory": metadata.is_dir(),
                "is_file": metadata.is_file(),
                "modified": metadata.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs()),
                "readonly": metadata.permissions().readonly(),
            });
            ToolResult::ok(serde_json::to_string_pretty(&info).unwrap_or_default())
        }
        Err(e) => ToolResult::err(format!("Failed to get file info: {}", e)),
    }
}

fn open_file(args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(path) = get_str_arg(args, &["path"]) else {
        return ToolResult::err("missing required arg: path");
    };

    let line = args
        .get("line")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);

    // This tool returns a special format that the frontend will intercept
    // and use to open the file in the editor
    let mut result = serde_json::json!({
        "action": "open_file",
        "path": path,
    });

    if let Some(line_num) = line {
        result["line"] = serde_json::json!(line_num);
    }

    ToolResult::ok(serde_json::to_string(&result).unwrap_or_default())
}

fn goto_line(args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(line) = args.get("line").and_then(|v| v.as_u64()) else {
        return ToolResult::err("missing required arg: line");
    };

    let column = args.get("column").and_then(|v| v.as_u64());

    let mut result = serde_json::json!({
        "action": "goto_line",
        "line": line,
    });

    if let Some(col) = column {
        result["column"] = serde_json::json!(col);
    }

    ToolResult::ok(serde_json::to_string(&result).unwrap_or_default())
}

fn get_selection(editor_state: Option<&EditorState>) -> ToolResult {
    let Some(state) = editor_state else {
        return ToolResult::err("editor state not available");
    };

    // For now, return a placeholder - this needs to be implemented in the frontend
    // to actually track selection state
    let result = serde_json::json!({
        "action": "get_selection",
        "selection": state.active_file.as_ref().map(|_| "<selection not yet implemented>"),
    });

    ToolResult::ok(serde_json::to_string(&result).unwrap_or_default())
}

fn replace_selection(args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(content) = get_str_arg(args, &["content"]) else {
        return ToolResult::err("missing required arg: content");
    };

    let result = serde_json::json!({
        "action": "replace_selection",
        "content": content,
    });

    ToolResult::ok(serde_json::to_string(&result).unwrap_or_default())
}

fn insert_at_cursor(args: &HashMap<String, serde_json::Value>) -> ToolResult {
    let Some(content) = get_str_arg(args, &["content"]) else {
        return ToolResult::err("missing required arg: content");
    };

    let result = serde_json::json!({
        "action": "insert_at_cursor",
        "content": content,
    });

    ToolResult::ok(serde_json::to_string(&result).unwrap_or_default())
}
