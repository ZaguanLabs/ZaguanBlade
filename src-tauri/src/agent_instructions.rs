use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

const AGENTS_FILE_NAME: &str = "AGENTS.md";
const MAX_AGENT_INSTRUCTIONS_CHARS: usize = 32_000;
/// Cap raw file reads so a huge AGENTS.md or `@include` target cannot consume
/// unbounded RAM before the 32,000-char instruction budget is applied.
const MAX_AGENT_INSTRUCTION_FILE_BYTES: u64 = (MAX_AGENT_INSTRUCTIONS_CHARS as u64) * 4 + 4096;
const INCLUDE_EXTENSIONS: &[&str] = &["md", "txt", "rst", "adoc"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentInstructions {
    pub content: Option<String>,
    pub files: Vec<String>,
    pub includes: Vec<String>,
    pub truncated: bool,
}

#[derive(Default)]
struct LoadState {
    agent_files: HashSet<PathBuf>,
    include_files: HashSet<PathBuf>,
    budget_exhausted: bool,
}

pub fn load_agent_instructions(
    workspace_root: &Path,
    candidate_paths: &[String],
) -> AgentInstructions {
    let Some(canonical_root) = canonical_dir(workspace_root) else {
        return AgentInstructions::default();
    };

    let agent_paths = discover_agent_files(&canonical_root, candidate_paths);
    if agent_paths.is_empty() {
        return AgentInstructions::default();
    }

    let mut state = LoadState::default();
    let mut content = String::new();
    let mut files = Vec::new();
    let mut includes = Vec::new();

    for path in agent_paths {
        let Some(canonical_path) = canonical_file(&path) else {
            continue;
        };
        if !state.agent_files.insert(canonical_path.clone()) {
            continue;
        }

        let Some(raw) = read_text_file(&canonical_path) else {
            continue;
        };
        let relative = display_path(&canonical_root, &canonical_path);
        let expanded = expand_includes(
            &canonical_root,
            &canonical_path,
            &raw,
            &mut state,
            &mut includes,
        );
        if expanded.trim().is_empty() {
            continue;
        }

        files.push(relative.clone());
        if !content.is_empty() {
            content.push_str("\n\n");
        }
        content.push_str("## ");
        content.push_str(&relative);
        content.push_str("\n\n");
        content.push_str(expanded.trim());
        if content.chars().count() > MAX_AGENT_INSTRUCTIONS_CHARS {
            state.budget_exhausted = true;
            break;
        }
    }

    let (content, truncated) =
        truncate_chars(content.trim().to_string(), MAX_AGENT_INSTRUCTIONS_CHARS);
    AgentInstructions {
        content: (!content.is_empty()).then_some(content),
        files,
        includes,
        truncated,
    }
}

/// Absolute canonical paths of the `AGENTS.md` files that apply to
/// `candidate_paths`, root-first. Warmup context prefetch ships these
/// per-file (path + raw content + hash), unlike [`load_agent_instructions`],
/// which merges them into one prompt block with `@include` expansion.
pub fn discover_agent_file_paths(
    workspace_root: &Path,
    candidate_paths: &[String],
) -> Vec<PathBuf> {
    let Some(canonical_root) = canonical_dir(workspace_root) else {
        return Vec::new();
    };
    discover_agent_files(&canonical_root, candidate_paths)
}

fn discover_agent_files(workspace_root: &Path, candidate_paths: &[String]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();

    push_agent_file(workspace_root, workspace_root, &mut paths, &mut seen);

    for candidate in candidate_paths {
        let Some(relative) = normalize_candidate_path(workspace_root, candidate) else {
            continue;
        };
        let mut dir = relative
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(PathBuf::new);
        if relative.extension().is_none() {
            dir = relative;
        }

        let mut current = PathBuf::new();
        for component in dir.components() {
            let Component::Normal(part) = component else {
                continue;
            };
            current.push(part);
            push_agent_file(
                workspace_root,
                &workspace_root.join(&current),
                &mut paths,
                &mut seen,
            );
        }
    }

    paths
}

fn push_agent_file(
    workspace_root: &Path,
    dir: &Path,
    paths: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
) {
    let path = dir.join(AGENTS_FILE_NAME);
    if !path.is_file() {
        return;
    }
    let Some(canonical_path) = canonical_file(&path) else {
        return;
    };
    if !canonical_path.starts_with(workspace_root) || !seen.insert(canonical_path.clone()) {
        return;
    }
    paths.push(canonical_path);
}

enum IncludeOutcome {
    Included(String),
    RejectedEscape,
    Unresolved,
}

fn expand_includes(
    workspace_root: &Path,
    source_path: &Path,
    content: &str,
    state: &mut LoadState,
    includes: &mut Vec<String>,
) -> String {
    let mut out = String::with_capacity(content.len());
    let mut in_code_fence = false;

    for segment in content.split_inclusive('\n') {
        let trimmed = segment.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_fence = !in_code_fence;
            out.push_str(segment);
            continue;
        }
        if in_code_fence || state.budget_exhausted {
            out.push_str(segment);
            continue;
        }

        let replaced = include_regex().replace_all(segment, |captures: &regex::Captures<'_>| {
            let full_match = captures.get(0).map(|m| m.as_str()).unwrap_or_default();
            if state.budget_exhausted {
                return full_match.to_string();
            }
            let prefix = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
            let include_ref = captures.get(2).map(|m| m.as_str()).unwrap_or_default();
            match load_include(workspace_root, source_path, include_ref, state, includes) {
                IncludeOutcome::Included(replacement) => format!("{prefix}{replacement}"),
                IncludeOutcome::RejectedEscape => prefix.to_string(),
                // Preserve literal `@docs/example.md` or repeated `@rules.md`
                // references instead of silently erasing prompt text.
                IncludeOutcome::Unresolved => full_match.to_string(),
            }
        });
        out.push_str(&replaced);
        if out.chars().count() > MAX_AGENT_INSTRUCTIONS_CHARS {
            state.budget_exhausted = true;
        }
    }

    out
}

fn load_include(
    workspace_root: &Path,
    source_path: &Path,
    include_ref: &str,
    state: &mut LoadState,
    includes: &mut Vec<String>,
) -> IncludeOutcome {
    let ref_path = Path::new(include_ref);
    if !is_allowed_include_extension(ref_path) {
        return IncludeOutcome::Unresolved;
    }
    let Some(include_path) = resolve_include_path(workspace_root, source_path, include_ref) else {
        return IncludeOutcome::RejectedEscape;
    };
    let Some(canonical_path) = canonical_file(&include_path) else {
        return IncludeOutcome::Unresolved;
    };
    if !canonical_path.starts_with(workspace_root) {
        return IncludeOutcome::RejectedEscape;
    }
    if !state.include_files.insert(canonical_path.clone()) {
        return IncludeOutcome::Unresolved;
    }

    let Some(raw) = read_text_file(&canonical_path) else {
        return IncludeOutcome::Unresolved;
    };
    let expanded = expand_includes(workspace_root, &canonical_path, &raw, state, includes);
    if expanded.trim().is_empty() {
        return IncludeOutcome::Unresolved;
    }

    let relative = display_path(workspace_root, &canonical_path);
    includes.push(relative.clone());
    IncludeOutcome::Included(format!(
        "\n\n### Included from {}\n\n{}\n",
        relative,
        expanded.trim()
    ))
}

fn resolve_include_path(
    workspace_root: &Path,
    source_path: &Path,
    include_ref: &str,
) -> Option<PathBuf> {
    let ref_path = Path::new(include_ref);
    if !is_allowed_include_extension(ref_path) {
        return None;
    }

    let base_dir = source_path.parent()?;
    let resolved = normalize_relative_path(base_dir.join(ref_path))?;
    if resolved.starts_with(workspace_root) {
        Some(resolved)
    } else {
        None
    }
}

fn normalize_candidate_path(workspace_root: &Path, candidate: &str) -> Option<PathBuf> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }

    let path = Path::new(trimmed);
    let absolute = if path.is_absolute() {
        normalize_relative_path(path.to_path_buf())?
    } else {
        normalize_relative_path(workspace_root.join(path))?
    };
    let relative = absolute.strip_prefix(workspace_root).ok()?;
    Some(relative.to_path_buf())
}

fn normalize_relative_path(path: PathBuf) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return None;
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Some(normalized)
}

fn canonical_dir(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok().filter(|path| path.is_dir())
}

fn canonical_file(path: &Path) -> Option<PathBuf> {
    if fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
        return None;
    }
    fs::canonicalize(path).ok().filter(|path| path.is_file())
}

fn read_text_file(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_AGENT_INSTRUCTION_FILE_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.contains(&0) {
        return None;
    }
    // If truncated mid-UTF-8 codepoint at the hard byte cap, trim trailing incomplete bytes.
    while !bytes.is_empty() && std::str::from_utf8(&bytes).is_err() {
        if bytes.len() <= 4 {
            return None;
        }
        bytes.pop();
    }
    let content = String::from_utf8(bytes).ok()?;
    Some(content)
}

fn is_allowed_include_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            INCLUDE_EXTENSIONS
                .iter()
                .any(|allowed| extension.eq_ignore_ascii_case(allowed))
        })
        .unwrap_or(false)
}

fn include_regex() -> &'static Regex {
    static INCLUDE_REGEX: OnceLock<Regex> = OnceLock::new();
    INCLUDE_REGEX.get_or_init(|| {
        Regex::new(r"(^|[\s(])@([A-Za-z0-9_./-]+\.(?i:md|txt|rst|adoc))\b")
            .expect("valid AGENTS.md include regex")
    })
}

fn display_path(workspace_root: &Path, path: &Path) -> String {
    path.strip_prefix(workspace_root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn truncate_chars(value: String, max_chars: usize) -> (String, bool) {
    crate::utils::truncate_chars_flagged(value, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn missing_agents_returns_empty() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_agent_instructions(dir.path(), &[]);

        assert!(loaded.content.is_none());
        assert!(loaded.files.is_empty());
        assert!(loaded.includes.is_empty());
    }

    #[test]
    fn loads_root_and_nested_agents_in_order() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("AGENTS.md"), "root rules");
        write(&dir.path().join("src/AGENTS.md"), "src rules");
        write(&dir.path().join("src/ui/AGENTS.md"), "ui rules");

        let loaded = load_agent_instructions(dir.path(), &["src/ui/Button.tsx".to_string()]);
        let content = loaded.content.unwrap();

        assert_eq!(
            loaded.files,
            vec!["AGENTS.md", "src/AGENTS.md", "src/ui/AGENTS.md"]
        );
        assert!(content.find("root rules").unwrap() < content.find("src rules").unwrap());
        assert!(content.find("src rules").unwrap() < content.find("ui rules").unwrap());
    }

    #[test]
    fn dedupes_shared_ancestors_for_multiple_candidates() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("AGENTS.md"), "root");
        write(&dir.path().join("src/AGENTS.md"), "src");

        let loaded = load_agent_instructions(
            dir.path(),
            &["src/a.ts".to_string(), "src/b.ts".to_string()],
        );

        assert_eq!(loaded.files, vec!["AGENTS.md", "src/AGENTS.md"]);
    }

    #[test]
    fn expands_relative_and_nested_includes() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("AGENTS.md"),
            "Before @docs/workflow.md After",
        );
        write(
            &dir.path().join("docs/workflow.md"),
            "Workflow @details/checks.txt",
        );
        write(&dir.path().join("docs/details/checks.txt"), "Run tests");

        let loaded = load_agent_instructions(dir.path(), &[]);
        let content = loaded.content.unwrap();

        assert!(content.contains("Before"));
        assert!(content.contains("Workflow"));
        assert!(content.contains("Run tests"));
        assert_eq!(
            loaded.includes,
            vec!["docs/details/checks.txt", "docs/workflow.md"]
        );
    }

    #[test]
    fn include_cycles_stop_silently() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("AGENTS.md"), "@a.md");
        write(&dir.path().join("a.md"), "A @b.md");
        write(&dir.path().join("b.md"), "B @a.md");

        let loaded = load_agent_instructions(dir.path(), &[]);
        let content = loaded.content.unwrap();

        assert!(content.contains("A"));
        assert!(content.contains("B"));
        assert_eq!(loaded.includes, vec!["b.md", "a.md"]);
    }

    #[test]
    fn ignores_out_of_workspace_candidates_and_includes() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(&dir.path().join("AGENTS.md"), "root @../outside.md");
        write(&outside.path().join("AGENTS.md"), "outside");

        let loaded = load_agent_instructions(
            dir.path(),
            &[outside.path().join("file.rs").to_string_lossy().to_string()],
        );

        let content = loaded.content.unwrap();
        assert!(content.contains("root"));
        assert!(!content.contains("outside"));
        assert_eq!(loaded.files, vec!["AGENTS.md"]);
        assert!(loaded.includes.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlinked_instruction_files() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("real.md"), "linked");
        std::os::unix::fs::symlink(dir.path().join("real.md"), dir.path().join("AGENTS.md"))
            .unwrap();

        let loaded = load_agent_instructions(dir.path(), &[]);

        assert!(loaded.content.is_none());
        assert!(loaded.files.is_empty());
    }

    #[test]
    fn preserves_unresolved_and_code_fenced_include_tokens() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("AGENTS.md"),
            "See example @docs/example.md and real @rules.md plus repeated @rules.md.\n```md\n@rules.md\n```\n",
        );
        write(&dir.path().join("rules.md"), "Always test.");

        let loaded = load_agent_instructions(dir.path(), &[]);
        let content = loaded.content.unwrap();
        assert!(content.contains("@docs/example.md"));
        assert!(content.contains("Always test."));
        assert!(content.contains("plus repeated @rules.md."));
        assert!(content.contains("```md\n@rules.md\n```"));
    }
}
