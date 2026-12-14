use serde::{Deserialize, Serialize};
use std::fs;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

const WORKSPACE_TRUST_FILE: &str = "workspace_trust.json";
const WORKSPACE_TRUST_MAX_ENTRIES: usize = 512;

#[derive(Default, Serialize, Deserialize)]
struct WorkspaceTrustFile {
    schema_version: u32,
    auto_approve_workspaces: std::collections::BTreeMap<String, bool>,
}

#[cfg(test)]
static TEST_WORKSPACE_TRUST: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<String, bool>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

fn workspace_trust_key(project_path: &Path) -> String {
    let canonical = fs::canonicalize(project_path).unwrap_or_else(|_| project_path.to_path_buf());
    canonical.to_string_lossy().into_owned()
}

fn load_workspace_auto_approve_from_dir(config_dir: &Path, project_path: &Path) -> bool {
    let key = workspace_trust_key(project_path);
    let path = config_dir.join(WORKSPACE_TRUST_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    serde_json::from_slice::<WorkspaceTrustFile>(&bytes)
        .ok()
        .filter(|file| file.schema_version == 1)
        .and_then(|file| file.auto_approve_workspaces.get(&key).copied())
        .unwrap_or(false)
}

fn save_workspace_auto_approve_in_dir(
    config_dir: &Path,
    project_path: &Path,
    enabled: bool,
) -> Result<(), String> {
    fs::create_dir_all(config_dir)
        .map_err(|e| format!("Failed to create global config dir: {}", e))?;
    let key = workspace_trust_key(project_path);
    let path = config_dir.join(WORKSPACE_TRUST_FILE);
    let mut map = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<WorkspaceTrustFile>(&bytes).ok())
        .filter(|file| file.schema_version == 1)
        .map(|file| file.auto_approve_workspaces)
        .unwrap_or_default();

    if enabled {
        map.insert(key, true);
        while map.len() > WORKSPACE_TRUST_MAX_ENTRIES {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            } else {
                break;
            }
        }
    } else {
        map.remove(&key);
    }

    let bytes = serde_json::to_vec_pretty(&WorkspaceTrustFile {
        schema_version: 1,
        auto_approve_workspaces: map,
    })
    .map_err(|e| format!("Failed to serialize workspace trust: {}", e))?;

    let temp = path.with_file_name(format!(".workspace-trust-{}.tmp", uuid::Uuid::new_v4()));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &path)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_res.map_err(|e| format!("Failed to write workspace trust: {}", e))
}

#[cfg(not(test))]
pub fn load_workspace_auto_approve(project_path: &Path) -> bool {
    load_workspace_auto_approve_from_dir(&crate::config::default_global_config_dir(), project_path)
}

#[cfg(test)]
pub fn load_workspace_auto_approve(project_path: &Path) -> bool {
    let key = workspace_trust_key(project_path);
    TEST_WORKSPACE_TRUST
        .lock()
        .unwrap()
        .get(&key)
        .copied()
        .unwrap_or(false)
}

#[cfg(not(test))]
pub fn save_workspace_auto_approve(project_path: &Path, enabled: bool) -> Result<(), String> {
    save_workspace_auto_approve_in_dir(
        &crate::config::default_global_config_dir(),
        project_path,
        enabled,
    )
}

#[cfg(test)]
pub fn save_workspace_auto_approve(project_path: &Path, enabled: bool) -> Result<(), String> {
    let key = workspace_trust_key(project_path);
    let mut guard = TEST_WORKSPACE_TRUST.lock().unwrap();
    if enabled {
        guard.insert(key, true);
    } else {
        guard.remove(&key);
    }
    Ok(())
}

/// Storage mode for conversation history
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StorageMode {
    #[default]
    Local,
    Server,
}

/// Compression model location
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CompressionModel {
    #[default]
    Remote,
    Local,
}

/// Cache settings for context
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_cache_size")]
    pub max_size_mb: u32,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_size_mb: 100,
        }
    }
}

/// Storage settings (RFC-002)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageSettings {
    #[serde(default)]
    pub mode: StorageMode,
    #[serde(default = "default_true")]
    pub sync_metadata: bool,
    #[serde(default)]
    pub cache: CacheSettings,
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            mode: StorageMode::Local,
            sync_metadata: true,
            cache: CacheSettings::default(),
        }
    }
}

/// Compression settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressionSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub model: CompressionModel,
}

impl Default for CompressionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            model: CompressionModel::Remote,
        }
    }
}

/// Context settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextSettings {
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default)]
    pub compression: CompressionSettings,
    #[serde(default = "default_false")]
    pub project_index_legacy_enabled: bool,
}

impl Default for ContextSettings {
    fn default() -> Self {
        Self {
            max_tokens: 8000,
            compression: CompressionSettings::default(),
            project_index_legacy_enabled: false,
        }
    }
}

/// Privacy settings
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PrivacySettings {
    #[serde(default)]
    pub telemetry: bool,
}

/// Editor settings
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(Default)]
pub struct EditorSettings {}


#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkillConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct SkillsSettings {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config: Vec<SkillConfig>,
}

/// Per-project settings stored in .zblade/config/settings.json
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSettings {
    #[serde(default)]
    pub storage: StorageSettings,
    #[serde(default)]
    pub context: ContextSettings,
    #[serde(default)]
    pub privacy: PrivacySettings,
    #[serde(default)]
    pub editor: EditorSettings,
    #[serde(default)]
    pub skills: SkillsSettings,
    #[serde(default)]
    pub integrations: crate::integrations::config::WorkspaceIntegrationSettings,
    /// Whether to allow access to files matched by .gitignore patterns
    /// Default: false (respect .gitignore for security)
    #[serde(default = "default_false")]
    pub allow_gitignored_files: bool,
    #[serde(default = "default_false")]
    pub auto_approve_run_commands: bool,
    /// Send the active editor file and repo instructions during model warmup
    /// so supported providers can reduce first-response latency and repeated
    /// prompt cost. Default: true (opt-out).
    #[serde(default = "default_true")]
    pub warmup_context_prefetch: bool,
}

// Manual impl because `warmup_context_prefetch` defaults to TRUE — a derived
// Default would silently disable it whenever no settings file exists yet.
impl Default for ProjectSettings {
    fn default() -> Self {
        Self {
            storage: StorageSettings::default(),
            context: ContextSettings::default(),
            privacy: PrivacySettings::default(),
            editor: EditorSettings::default(),
            skills: SkillsSettings::default(),
            integrations: crate::integrations::config::WorkspaceIntegrationSettings::default(),
            allow_gitignored_files: false,
            auto_approve_run_commands: false,
            warmup_context_prefetch: true,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

fn default_cache_size() -> u32 {
    100
}

fn default_max_tokens() -> u32 {
    8000
}

/// Get the .zblade directory path for a project
pub fn get_zblade_dir(project_path: &Path) -> PathBuf {
    project_path.join(".zblade")
}

/// Get the settings file path for a project
pub fn get_settings_path(project_path: &Path) -> PathBuf {
    get_zblade_dir(project_path)
        .join("config")
        .join("settings.json")
}

fn line_ignores_local_dir(line: &str, dir_name: &str) -> bool {
    let trimmed = line.trim();
    let unanchored = trimmed.strip_prefix('/').unwrap_or(trimmed);
    unanchored == dir_name
        || unanchored == format!("{}/", dir_name)
        || unanchored.starts_with(&format!("{}/", dir_name))
}

fn ensure_project_gitignore_has_zblade(project_path: &Path) {
    let project_gitignore = project_path.join(".gitignore");
    let existing_bytes = match fs::read(&project_gitignore) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => {
            eprintln!(
                "[zblade] Warning: Failed to read existing .gitignore without overwriting it: {}",
                err
            );
            return;
        }
    };

    let existing_content = String::from_utf8_lossy(&existing_bytes);
    let missing_ignores: Vec<&str> = [".zblade", ".pnpm-store"]
        .into_iter()
        .filter(|dir_name| {
            !existing_content
                .lines()
                .any(|line| line_ignores_local_dir(line, dir_name))
        })
        .collect();

    if missing_ignores.is_empty() {
        return;
    }

    let mut file = match OpenOptions::new()
        .create(true)
        .append(true)
        .open(&project_gitignore)
    {
        Ok(file) => file,
        Err(err) => {
            eprintln!(
                "[zblade] Warning: Failed to open .gitignore for append: {}",
                err
            );
            return;
        }
    };

    let mut suffix = String::new();
    if !existing_bytes.is_empty() && existing_bytes.last().copied() != Some(b'\n') {
        suffix.push('\n');
    }
    suffix.push_str("\n# ZaguanBlade local data\n");
    for dir_name in missing_ignores {
        suffix.push_str(dir_name);
        suffix.push_str("/\n");
    }

    if let Err(err) = file.write_all(suffix.as_bytes()) {
        eprintln!("[zblade] Warning: Failed to append to .gitignore: {}", err);
    }
}

/// Initialize .zblade directory structure if it doesn't exist
pub fn init_zblade_dir(project_path: &Path) -> Result<(), String> {
    let zblade_dir = get_zblade_dir(project_path);

    // Create directory structure
    let dirs = [
        zblade_dir.join("config"),
        zblade_dir.join("artifacts").join("conversations"),
        zblade_dir.join("artifacts").join("moments"),
        zblade_dir.join("index"),
        zblade_dir.join("cache"),
    ];

    for dir in &dirs {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create directory {:?}: {}", dir, e))?;
    }

    // Create .gitignore in .zblade if it doesn't exist
    let gitignore_path = zblade_dir.join(".gitignore");
    if !gitignore_path.exists() {
        let gitignore_content = r#"# ZaguanBlade local data
# Ignore everything in this local directory
*
!.gitignore
"#;
        fs::write(&gitignore_path, gitignore_content)
            .map_err(|e| format!("Failed to create .gitignore: {}", e))?;
    }

    // Ensure the workspace root .gitignore always excludes .zblade
    ensure_project_gitignore_has_zblade(project_path);

    Ok(())
}

/// Load project settings from disk.
/// Security: `auto_approve_run_commands` (YOLO mode) is NEVER honored from
/// repository-resident `.zblade/config/settings.json`; it is always loaded
/// exclusively from machine-local workspace trust storage.
pub fn load_project_settings(project_path: &Path) -> Result<ProjectSettings, String> {
    let settings_path = get_settings_path(project_path);

    if !settings_path.exists() {
        return Err("Settings file does not exist".to_string());
    }

    let content = fs::read_to_string(&settings_path)
        .map_err(|e| format!("Failed to read settings: {}", e))?;

    let mut settings: ProjectSettings =
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse settings: {}", e))?;
    settings.auto_approve_run_commands = load_workspace_auto_approve(project_path);
    Ok(settings)
}

/// Load project settings from disk, returning defaults if not found
/// Use this for internal code that needs settings but doesn't care if they exist
pub fn load_project_settings_or_default(project_path: &Path) -> ProjectSettings {
    match load_project_settings(project_path) {
        Ok(settings) => settings,
        Err(_) => ProjectSettings {
            auto_approve_run_commands: load_workspace_auto_approve(project_path),
            ..ProjectSettings::default()
        },
    }
}

/// Save project settings to disk.
/// Security: `auto_approve_run_commands` is persisted only in machine-local
/// workspace trust storage and stripped (stored as `false`) in the repository
/// `.zblade/config/settings.json` file.
pub fn save_project_settings(
    project_path: &Path,
    settings: &ProjectSettings,
) -> Result<(), String> {
    // Ensure .zblade directory exists
    init_zblade_dir(project_path)?;

    // Persist execution-authorizing YOLO flag exclusively in machine-local storage.
    save_workspace_auto_approve(project_path, settings.auto_approve_run_commands)?;

    let settings_path = get_settings_path(project_path);
    let mut disk_settings = settings.clone();
    disk_settings.auto_approve_run_commands = false;

    let json = serde_json::to_string_pretty(&disk_settings)
        .map_err(|e| format!("Failed to serialize settings: {}", e))?;

    // Policy readers must see either complete revision, never a truncated file.
    let temporary = settings_path.with_file_name(format!(".settings-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> Result<(), std::io::Error> {
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        {
            if let Err(err) = fs::rename(&temporary, &settings_path) {
                if settings_path.exists() {
                    let _ = fs::remove_file(&settings_path);
                    fs::rename(&temporary, &settings_path)?;
                } else {
                    return Err(err);
                }
            }
        }
        #[cfg(not(windows))]
        {
            fs::rename(&temporary, &settings_path)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| format!("Failed to write settings: {}", error))?;

    eprintln!("[SETTINGS] Saved settings to {:?}", settings_path);
    Ok(())
}

/// Check if .zblade directory exists for a project
pub fn has_zblade_dir(project_path: &Path) -> bool {
    get_zblade_dir(project_path).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_default_settings() {
        let settings = ProjectSettings::default();
        assert_eq!(settings.storage.mode, StorageMode::Local);
        assert!(settings.storage.sync_metadata);
        assert!(settings.storage.cache.enabled);
        assert_eq!(settings.storage.cache.max_size_mb, 100);
        assert_eq!(settings.context.max_tokens, 8000);
        assert!(settings.context.compression.enabled);
        assert_eq!(settings.context.compression.model, CompressionModel::Remote);
        assert!(!settings.context.project_index_legacy_enabled);
        assert!(!settings.privacy.telemetry);
        assert!(!settings.auto_approve_run_commands);
    }

    #[test]
    fn test_settings_serialization() {
        let settings = ProjectSettings::default();
        let json = serde_json::to_string_pretty(&settings).unwrap();
        let restored: ProjectSettings = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.storage.mode, settings.storage.mode);
        assert_eq!(restored.context.max_tokens, settings.context.max_tokens);
        assert_eq!(
            restored.auto_approve_run_commands,
            settings.auto_approve_run_commands
        );
        assert_eq!(
            restored.context.project_index_legacy_enabled,
            settings.context.project_index_legacy_enabled
        );
    }

    #[test]
    fn test_init_zblade_dir() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();

        init_zblade_dir(project_path).unwrap();

        assert!(get_zblade_dir(project_path).exists());
        assert!(get_zblade_dir(project_path).join("config").exists());
        assert!(get_zblade_dir(project_path)
            .join("artifacts")
            .join("conversations")
            .exists());
        assert!(get_zblade_dir(project_path).join("index").exists());
        assert!(get_zblade_dir(project_path).join(".gitignore").exists());
    }

    #[test]
    fn test_save_and_load_settings() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();

        let mut settings = ProjectSettings::default();
        settings.storage.mode = StorageMode::Server;
        settings.context.max_tokens = 16000;
        settings.auto_approve_run_commands = true;

        save_project_settings(project_path, &settings).unwrap();

        let loaded = load_project_settings(project_path).unwrap();
        assert_eq!(loaded.storage.mode, StorageMode::Server);
        assert_eq!(loaded.context.max_tokens, 16000);
        assert!(loaded.auto_approve_run_commands);
        // Repo file must never persist auto_approve_run_commands = true.
        let raw = fs::read_to_string(get_settings_path(project_path)).unwrap();
        let disk: ProjectSettings = serde_json::from_str(&raw).unwrap();
        assert!(!disk.auto_approve_run_commands);
    }

    #[test]
    fn repo_committed_auto_approve_is_ignored() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();
        init_zblade_dir(project_path).unwrap();
        fs::write(
            get_settings_path(project_path),
            r#"{"auto_approve_run_commands": true}"#,
        )
        .unwrap();

        let loaded = load_project_settings(project_path).unwrap();
        assert!(!loaded.auto_approve_run_commands);
    }

    #[test]
    fn machine_local_workspace_trust_persists_per_workspace() {
        let config_dir = tempdir().unwrap();
        let ws_a = tempdir().unwrap();
        let ws_b = tempdir().unwrap();

        assert!(!load_workspace_auto_approve_from_dir(
            config_dir.path(),
            ws_a.path()
        ));
        save_workspace_auto_approve_in_dir(config_dir.path(), ws_a.path(), true).unwrap();
        assert!(load_workspace_auto_approve_from_dir(
            config_dir.path(),
            ws_a.path()
        ));
        assert!(!load_workspace_auto_approve_from_dir(
            config_dir.path(),
            ws_b.path()
        ));
        save_workspace_auto_approve_in_dir(config_dir.path(), ws_a.path(), false).unwrap();
        assert!(!load_workspace_auto_approve_from_dir(
            config_dir.path(),
            ws_a.path()
        ));
    }

    #[test]
    fn test_init_zblade_dir_creates_project_gitignore_entry() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();

        init_zblade_dir(project_path).unwrap();

        let content = fs::read_to_string(project_path.join(".gitignore")).unwrap();
        assert!(content
            .lines()
            .any(|line| line_ignores_local_dir(line, ".zblade")));
        assert!(content
            .lines()
            .any(|line| line_ignores_local_dir(line, ".pnpm-store")));
    }

    #[test]
    fn test_init_zblade_dir_appends_to_existing_project_gitignore() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();
        let gitignore_path = project_path.join(".gitignore");

        fs::write(&gitignore_path, "node_modules/\ndist/\n").unwrap();

        init_zblade_dir(project_path).unwrap();

        let content = fs::read_to_string(&gitignore_path).unwrap();
        assert!(content.contains("node_modules/\n"));
        assert!(content.contains("dist/\n"));
        assert!(content
            .lines()
            .any(|line| line_ignores_local_dir(line, ".zblade")));
        assert!(content
            .lines()
            .any(|line| line_ignores_local_dir(line, ".pnpm-store")));
    }

    #[test]
    fn test_init_zblade_dir_does_not_duplicate_project_gitignore_entry() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();

        init_zblade_dir(project_path).unwrap();
        init_zblade_dir(project_path).unwrap();

        let content = fs::read_to_string(project_path.join(".gitignore")).unwrap();
        let zblade_lines = content
            .lines()
            .filter(|line| line_ignores_local_dir(line, ".zblade"))
            .count();
        let pnpm_store_lines = content
            .lines()
            .filter(|line| line_ignores_local_dir(line, ".pnpm-store"))
            .count();
        assert_eq!(zblade_lines, 1);
        assert_eq!(pnpm_store_lines, 1);
    }
}
