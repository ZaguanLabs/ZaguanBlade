use std::path::Path;

/// Parse @command syntax and extract tool name and query
/// Returns (actual_message, Option<(tool_name, query)>)
pub fn parse_command(message: &str) -> (String, Option<(String, String)>) {
    let trimmed = message.trim();

    // Check if message starts with @command
    if trimmed.starts_with("@research ") {
        let query = trimmed.strip_prefix("@research ").unwrap().to_string();
        return (message.to_string(), Some(("research".to_string(), query)));
    } else if trimmed.starts_with("@search ") {
        let query = trimmed.strip_prefix("@search ").unwrap().to_string();
        return (message.to_string(), Some(("search".to_string(), query)));
    } else if trimmed.starts_with("@web ") {
        let query = trimmed.strip_prefix("@web ").unwrap().to_string();
        return (message.to_string(), Some(("fetch_url".to_string(), query)));
    }

    // No command found, return original message
    (message.to_string(), None)
}

pub fn extract_root_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Reject compound commands, subshells, redirections, pipelines, backgrounding,
    // or multiline commands so approval UIs never misrepresent chained execution.
    if trimmed.chars().any(|c| {
        matches!(
            c,
            '|' | ';' | '&' | '`' | '>' | '<' | '(' | ')' | '\n' | '\r'
        )
    }) || trimmed.contains("$(")
        || trimmed.contains("${")
    {
        return None;
    }

    let first = trimmed.split_whitespace().next()?;
    // Reject inline env assignments, flags, quoted tokens, or variable expansions.
    if first.is_empty()
        || first.contains('=')
        || first.contains('$')
        || first.starts_with('-')
        || first.starts_with('\'')
        || first.starts_with('"')
    {
        return None;
    }

    let basename = Path::new(first)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();

    // Never strip privilege escalation wrappers, command launchers, or shell
    // interpreters to an inner binary name.
    const UNSAFE_ROOT_WRAPPERS: &[&str] = &[
        "sudo",
        "doas",
        "su",
        "pkexec",
        "env",
        "command",
        "time",
        "nice",
        "nohup",
        "timeout",
        "xargs",
        "sh",
        "bash",
        "zsh",
        "dash",
        "ash",
        "ksh",
        "csh",
        "tcsh",
        "fish",
        "cmd",
        "cmd.exe",
        "powershell",
        "powershell.exe",
        "pwsh",
        "pwsh.exe",
        "eval",
        "exec",
    ];
    if UNSAFE_ROOT_WRAPPERS.contains(&basename.as_str()) {
        return None;
    }

    Some(first.to_string())
}

pub fn is_cwd_outside_workspace(ws_root: Option<&str>, cwd: Option<&str>) -> Option<bool> {
    let ws_root = ws_root?;
    let cwd = cwd?;
    let ws = std::fs::canonicalize(Path::new(ws_root)).ok()?;
    let p = Path::new(cwd);
    let candidate = if p.is_absolute() {
        p.to_path_buf()
    } else {
        ws.join(p)
    };
    let candidate = std::fs::canonicalize(&candidate).ok()?;
    Some(!candidate.starts_with(&ws))
}

/// Single-pass UTF-8 safe truncation to at most `max_chars` scalar values.
pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    match value.char_indices().nth(max_chars) {
        Some((idx, _)) => value[..idx].to_string(),
        None => value.to_string(),
    }
}

/// Truncate to at most `max_chars` characters, returning `(result, was_truncated)`.
pub fn truncate_chars_flagged(value: String, max_chars: usize) -> (String, bool) {
    match value.char_indices().nth(max_chars) {
        Some((idx, _)) => (value[..idx].to_string(), true),
        None => (value, false),
    }
}

#[cfg(test)]
mod tests {
    use super::extract_root_command;

    #[test]
    fn extract_root_command_allows_simple_single_commands() {
        assert_eq!(extract_root_command("cargo test"), Some("cargo".to_string()));
        assert_eq!(extract_root_command("  git status "), Some("git".to_string()));
        assert_eq!(
            extract_root_command("./scripts/check.sh --fast"),
            Some("./scripts/check.sh".to_string())
        );
    }

    #[test]
    fn extract_root_command_rejects_compound_and_privileged_commands() {
        assert_eq!(extract_root_command("ls && rm -rf ~"), None);
        assert_eq!(extract_root_command("ls; rm -rf ~"), None);
        assert_eq!(extract_root_command("cat a | sh"), None);
        assert_eq!(extract_root_command("echo $(whoami)"), None);
        assert_eq!(extract_root_command("echo `whoami`"), None);
        assert_eq!(extract_root_command("cat a > /tmp/out"), None);
        assert_eq!(extract_root_command("sudo rm -rf /"), None);
        assert_eq!(extract_root_command("/usr/bin/sudo ls"), None);
        assert_eq!(extract_root_command("env PATH=/tmp ls"), None);
        assert_eq!(extract_root_command("LD_PRELOAD=/tmp/x.so ls"), None);
        assert_eq!(extract_root_command("bash -c 'rm -rf /'"), None);
        assert_eq!(extract_root_command("sh -c true"), None);
    }
}
