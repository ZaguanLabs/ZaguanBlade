use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
pub struct WorkspaceState {
    pub last_workspace: Option<String>,
    pub recent_workspaces: Vec<String>,
}

pub struct WorkspaceManager {
    pub workspace: Option<PathBuf>,
    state_path: PathBuf,
}

impl Default for WorkspaceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceManager {
    pub fn new() -> Self {
        let state_path = directories::BaseDirs::new()
            .map(|b| b.data_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
            .join("zaguan")
            .join("workspace_state.json");

        // Load last workspace if available
        let workspace = if state_path.exists() {
            if let Ok(content) = fs::read_to_string(&state_path) {
                if let Ok(state) = serde_json::from_str::<WorkspaceState>(&content) {
                    state.last_workspace.and_then(|p| {
                        // Guard against AppImage mount directories
                        if p.contains("/.mount_") || p.contains("/tmp/.mount_") {
                            eprintln!("[WORKSPACE] Ignoring saved AppImage mount directory: {}", p);
                            return None;
                        }
                        let path = PathBuf::from(p);
                        if path.exists() && path.is_dir() {
                            Some(fs::canonicalize(&path).unwrap_or(path))
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        Self {
            workspace,
            state_path,
        }
    }

    pub fn set_workspace(&mut self, path: PathBuf) {
        let path = match fs::canonicalize(&path) {
            Ok(p) => p,
            Err(_) => path,
        };

        // Guard against AppImage mount directories being set as workspace
        // These are temporary directories that shouldn't be used as project roots
        let path_str = path.to_string_lossy();
        if path_str.contains("/.mount_") || path_str.contains("/tmp/.mount_") {
            eprintln!(
                "[WORKSPACE] Rejecting AppImage mount directory as workspace: {}",
                path_str
            );
            return;
        }

        if path.is_dir() {
            eprintln!("[WORKSPACE] Setting workspace to: {}", path.display());
            self.workspace = Some(path.clone());
            self.save_state();
        } else if let Some(parent) = path.parent() {
            eprintln!(
                "[WORKSPACE] Setting workspace to parent: {}",
                parent.display()
            );
            self.workspace = Some(parent.to_path_buf());
            self.save_state();
        }
    }

    pub fn get_workspace_root(&self) -> Option<String> {
        self.workspace
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
    }

    fn save_state(&self) {
        if let Some(workspace) = &self.workspace {
            let workspace_str = workspace.to_string_lossy().to_string();

            // Load existing state or create new
            let mut state = if self.state_path.exists() {
                if let Ok(content) = fs::read_to_string(&self.state_path) {
                    serde_json::from_str::<WorkspaceState>(&content).unwrap_or_else(|_| {
                        WorkspaceState {
                            last_workspace: None,
                            recent_workspaces: Vec::new(),
                        }
                    })
                } else {
                    WorkspaceState {
                        last_workspace: None,
                        recent_workspaces: Vec::new(),
                    }
                }
            } else {
                WorkspaceState {
                    last_workspace: None,
                    recent_workspaces: Vec::new(),
                }
            };

            // Update state
            state.last_workspace = Some(workspace_str.clone());

            // Add to recent workspaces (keep last 10)
            state.recent_workspaces.retain(|p| p != &workspace_str);
            state.recent_workspaces.insert(0, workspace_str);
            state.recent_workspaces.truncate(10);

            // Save state
            if let Some(parent) = self.state_path.parent() {
                let _ = fs::create_dir_all(parent);
            }

            if let Ok(json) = serde_json::to_string_pretty(&state) {
                let temporary = self.state_path.with_file_name(format!(
                    ".workspace_state-{}.tmp",
                    uuid::Uuid::new_v4().simple()
                ));
                let write_res = (|| -> std::io::Result<()> {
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
                        if let Err(err) = fs::rename(&temporary, &self.state_path) {
                            if self.state_path.exists() {
                                let _ = fs::remove_file(&self.state_path);
                                fs::rename(&temporary, &self.state_path)?;
                            } else {
                                return Err(err);
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        fs::rename(&temporary, &self.state_path)?;
                    }
                    Ok(())
                })();
                if write_res.is_err() {
                    let _ = fs::remove_file(&temporary);
                }
            }
        }
    }
}
