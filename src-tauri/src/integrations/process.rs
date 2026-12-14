//! Direct launches with an explicit environment, process-tree ownership and
//! bounded diagnostics. These are trusted programs, not sandboxed processes.
use super::{
    config::{ConfigValue, ProcessConfig},
    credentials::SecretStore,
    RuntimeError,
};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, task::JoinHandle};
use uuid::Uuid;

const INHERITED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMP",
    "TEMP",
    "TMPDIR",
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "LANG",
    "LC_ALL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
];

pub struct PreparedProcess {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub args: Vec<String>,
    env: BTreeMap<OsString, OsString>,
    pub fingerprint: String,
    /// Like `fingerprint`, without inherited desktop variables that can
    /// change between logins. Binds remembered launches.
    pub trust_fingerprint: String,
    /// The configured variables alone, secrets resolved. Forwarded to an ACP
    /// agent, which starts the server with its own environment.
    pub(super) configured_env: Vec<(String, String)>,
}

impl PreparedProcess {
    /// The environment the program starts with.
    pub(super) fn environment(&self) -> Vec<(OsString, OsString)> {
        self.env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    pub fn resolve(
        config: &ProcessConfig,
        integration: Uuid,
        workspace: &Path,
        secrets: &dyn SecretStore,
    ) -> Result<Self, RuntimeError> {
        let inherited = INHERITED_ENV
            .iter()
            .filter_map(|key| std::env::var_os(key).map(|value| (OsString::from(key), value)))
            .collect();
        Self::resolve_with_env(config, integration, workspace, secrets, inherited)
    }

    fn resolve_with_env(
        config: &ProcessConfig,
        integration: Uuid,
        workspace: &Path,
        secrets: &dyn SecretStore,
        mut env: BTreeMap<OsString, OsString>,
    ) -> Result<Self, RuntimeError> {
        let cwd = workspace
            .join(config.cwd.as_deref().unwrap_or("."))
            .canonicalize()
            .map_err(|_| RuntimeError::InvalidDirectory)?;
        if !cwd.is_dir() {
            return Err(RuntimeError::InvalidDirectory);
        }
        let mut configured = BTreeMap::new();
        let mut configured_env = Vec::new();
        for (key, value) in &config.env {
            let value = match value {
                ConfigValue::Text { value } => value.clone(),
                ConfigValue::Secret { name } => secrets
                    .get(integration, name)?
                    .ok_or(RuntimeError::SecretMissing)?,
            };
            if value.len() > 8192 || value.contains('\0') {
                return Err(RuntimeError::InvalidSecret);
            }
            configured.insert(OsString::from(key), OsString::from(&value));
            configured_env.push((key.clone(), value.clone()));
            #[cfg(windows)]
            insert_env_case_insensitive(&mut env, OsString::from(key), OsString::from(value));
            #[cfg(not(windows))]
            env.insert(key.into(), value.into());
        }
        #[cfg(windows)]
        let search_path = lookup_env_case_insensitive(&env, "PATH");
        #[cfg(not(windows))]
        let search_path = env.get(&OsString::from("PATH"));
        let executable = resolve_executable(&config.command, &cwd, search_path)?;
        // Bind approval to the resolved launch, secret values, and executable
        // metadata. No raw environment or digest is returned to the webview.
        let metadata =
            std::fs::metadata(&executable).map_err(|_| RuntimeError::ExecutableNotFound)?;
        let digest = |env: &BTreeMap<OsString, OsString>| {
            let mut bytes = Vec::new();
            for value in std::iter::once(executable.as_os_str())
                .chain(std::iter::once(cwd.as_os_str()))
                .chain(config.args.iter().map(std::ffi::OsStr::new))
                .chain(
                    env.iter()
                        .flat_map(|(key, value)| [key.as_os_str(), value.as_os_str()]),
                )
            {
                bytes.extend_from_slice(&(value.as_encoded_bytes().len() as u64).to_le_bytes());
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.extend_from_slice(&metadata.len().to_le_bytes());
            if let Ok(modified) = metadata.modified().and_then(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .map_err(std::io::Error::other)
            }) {
                bytes.extend_from_slice(&modified.as_nanos().to_le_bytes());
            }
            super::store::fingerprint(&bytes)
        };
        let fingerprint = digest(&env);
        let trust_fingerprint = digest(&configured);
        Ok(Self {
            executable,
            cwd,
            args: config.args.clone(),
            env,
            fingerprint,
            trust_fingerprint,
            configured_env,
        })
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn insert_env_case_insensitive(
    env: &mut BTreeMap<OsString, OsString>,
    key: OsString,
    value: OsString,
) {
    let key_str = key.to_string_lossy();
    let existing: Vec<OsString> = env
        .keys()
        .filter(|existing| existing.to_string_lossy().eq_ignore_ascii_case(&key_str))
        .cloned()
        .collect();
    for old_key in existing {
        env.remove(&old_key);
    }
    env.insert(key, value);
}

#[cfg_attr(not(windows), allow(dead_code))]
fn lookup_env_case_insensitive<'a>(
    env: &'a BTreeMap<OsString, OsString>,
    name: &str,
) -> Option<&'a OsString> {
    env.iter()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn append_exe_if_needed(candidate: PathBuf) -> PathBuf {
    if candidate
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        candidate
    } else {
        let mut os = candidate.into_os_string();
        os.push(".exe");
        PathBuf::from(os)
    }
}

fn resolve_executable(
    command: &str,
    cwd: &Path,
    search_path: Option<&OsString>,
) -> Result<PathBuf, RuntimeError> {
    let path = Path::new(command);
    let candidates = if path.is_absolute() || path.components().count() > 1 {
        vec![cwd.join(path)]
    } else {
        search_path
            .map(|value| {
                std::env::split_paths(value)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join(path))
                    .collect()
            })
            .unwrap_or_default()
    };
    for candidate in candidates {
        #[cfg(windows)]
        let candidate = append_exe_if_needed(candidate);
        #[cfg(windows)]
        if !candidate
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            continue;
        }
        let Ok(resolved) = candidate.canonicalize() else {
            continue;
        };
        let Ok(meta) = resolved.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return Ok(resolved);
    }
    Err(RuntimeError::ExecutableNotFound)
}

pub struct SupervisedProcess {
    child: Option<Box<dyn ChildWrapper>>,
    stderr: JoinHandle<()>,
}

impl SupervisedProcess {
    pub fn spawn(
        prepared: &PreparedProcess,
    ) -> Result<
        (
            Self,
            tokio::process::ChildStdout,
            tokio::process::ChildStdin,
        ),
        RuntimeError,
    > {
        let mut command = CommandWrap::with_new(&prepared.executable, |command| {
            command
                .args(&prepared.args)
                .current_dir(&prepared.cwd)
                .env_clear()
                .envs(&prepared.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        });
        #[cfg(unix)]
        command.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        {
            command.wrap(process_wrap::tokio::CreationFlags(0x0800_0000));
            command.wrap(process_wrap::tokio::JobObject);
        }
        command.wrap(KillOnDrop);
        let mut child = command.spawn().map_err(|_| RuntimeError::LaunchFailed)?;
        // Pipes are guaranteed by the command above. Own the child before taking
        // them so even an unexpected missing pipe follows the same cleanup path.
        let mut stderr = child.stderr().take();
        let stderr = tokio::spawn(async move {
            if let Some(ref mut stream) = stderr {
                let mut buffer = [0; 8192];
                while matches!(stream.read(&mut buffer).await, Ok(n) if n > 0) {}
            }
        });
        let mut process = Self {
            child: Some(child),
            stderr,
        };
        let child = process.child.as_mut().ok_or(RuntimeError::LaunchFailed)?;
        let stdout = child.stdout().take().ok_or(RuntimeError::LaunchFailed)?;
        let stdin = child.stdin().take().ok_or(RuntimeError::LaunchFailed)?;
        Ok((process, stdout, stdin))
    }

    /// Call after closing protocol stdin. Give the server a short opportunity to
    /// flush, then terminate/reap the owned process tree even if only descendants remain.
    pub async fn shutdown_gracefully(mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = tokio::time::timeout(Duration::from_millis(750), child.wait()).await;
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        self.stderr.abort();
    }

    pub async fn shutdown(mut self) {
        self.stderr.abort();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
    }
}

impl Drop for SupervisedProcess {
    fn drop(&mut self) {
        self.stderr.abort();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                });
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    struct NoSecrets;
    impl SecretStore for NoSecrets {
        fn get(&self, _: Uuid, _: &str) -> Result<Option<String>, RuntimeError> {
            Ok(None)
        }
    }
    /// A keyring that is locked or has no service running.
    struct LockedSecrets;
    impl SecretStore for LockedSecrets {
        fn get(&self, _: Uuid, _: &str) -> Result<Option<String>, RuntimeError> {
            Err(RuntimeError::SecretUnavailable)
        }
    }
    fn config() -> ProcessConfig {
        ProcessConfig {
            command: "/bin/sh".into(),
            args: vec![],
            cwd: None,
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn resolution_preserves_arguments_and_rejects_missing_secrets() {
        let root = tempfile::tempdir().unwrap();
        let mut config = config();
        config.args = vec!["space and ; $(literal)".into(), "".into()];
        let process = PreparedProcess::resolve_with_env(
            &config,
            Uuid::new_v4(),
            root.path(),
            &NoSecrets,
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(process.args, config.args);
        assert!(process.env.is_empty());
        config.env.insert(
            "TOKEN".into(),
            ConfigValue::Secret {
                name: "token".into(),
            },
        );
        assert!(matches!(
            PreparedProcess::resolve(&config, Uuid::new_v4(), root.path(), &NoSecrets),
            Err(RuntimeError::SecretMissing)
        ));
    }

    #[test]
    fn a_locked_keyring_stops_the_launch_instead_of_dropping_the_variable() {
        let root = tempfile::tempdir().unwrap();
        let mut config = config();
        config.env.insert(
            "MODE".into(),
            ConfigValue::Text {
                value: "fast".into(),
            },
        );
        // Nothing to read from the keyring, so a locked one does not matter.
        assert!(
            PreparedProcess::resolve(&config, Uuid::new_v4(), root.path(), &LockedSecrets).is_ok()
        );
        config.env.insert(
            "TOKEN".into(),
            ConfigValue::Secret {
                name: "token".into(),
            },
        );
        assert!(matches!(
            PreparedProcess::resolve(&config, Uuid::new_v4(), root.path(), &LockedSecrets),
            Err(RuntimeError::SecretUnavailable)
        ));
    }

    #[test]
    fn trust_fingerprints_ignore_inherited_variables_but_not_configured_ones() {
        let root = tempfile::tempdir().unwrap();
        let mut config = config();
        config.env.insert(
            "MODE".into(),
            ConfigValue::Text {
                value: "fast".into(),
            },
        );
        let resolve = |config: &ProcessConfig, bus: &str| {
            PreparedProcess::resolve_with_env(
                config,
                Uuid::new_v4(),
                root.path(),
                &NoSecrets,
                [(
                    OsString::from("DBUS_SESSION_BUS_ADDRESS"),
                    OsString::from(bus),
                )]
                .into(),
            )
            .unwrap()
        };
        let first = resolve(&config, "unix:abstract=a");
        let next_login = resolve(&config, "unix:abstract=b");
        assert_ne!(first.fingerprint, next_login.fingerprint);
        assert_eq!(first.trust_fingerprint, next_login.trust_fingerprint);
        config.env.insert(
            "MODE".into(),
            ConfigValue::Text {
                value: "slow".into(),
            },
        );
        assert_ne!(
            first.trust_fingerprint,
            resolve(&config, "unix:abstract=a").trust_fingerprint
        );
        config.args = vec!["-x".into()];
        assert_ne!(
            first.trust_fingerprint,
            resolve(&config, "unix:abstract=a").trust_fingerprint
        );
    }

    #[test]
    fn relative_path_entries_do_not_select_workspace_executables() {
        let root = tempfile::tempdir().unwrap();
        let mut config = config();
        config.command = "sh".into();
        let env = [(OsString::from("PATH"), OsString::from(".:relative"))].into();
        assert!(matches!(
            PreparedProcess::resolve_with_env(
                &config,
                Uuid::new_v4(),
                root.path(),
                &NoSecrets,
                env
            ),
            Err(RuntimeError::ExecutableNotFound)
        ));
        assert!(!INHERITED_ENV.contains(&"BLADE_API_KEY"));
        assert!(!INHERITED_ENV.contains(&"LD_LIBRARY_PATH"));
    }

    #[tokio::test]
    async fn shutdown_and_drop_close_descendant_stdout() {
        for explicit_shutdown in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut config = config();
            config.args = vec!["-c".into(), "sleep 60 & printf ready; wait".into()];
            let prepared =
                PreparedProcess::resolve(&config, Uuid::new_v4(), root.path(), &NoSecrets).unwrap();
            let (process, mut stdout, _stdin) = SupervisedProcess::spawn(&prepared).unwrap();
            let mut ready = [0; 5];
            tokio::time::timeout(Duration::from_secs(3), stdout.read_exact(&mut ready))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&ready, b"ready");
            if explicit_shutdown {
                process.shutdown().await;
            } else {
                drop(process);
            }
            let mut remainder = Vec::new();
            tokio::time::timeout(Duration::from_secs(3), stdout.read_to_end(&mut remainder))
                .await
                .expect("descendant retained pipe after cleanup")
                .unwrap();
        }
    }

    #[test]
    fn windows_exe_and_case_insensitive_env_helpers_preserve_dotted_names_and_deduplicate_keys() {
        assert_eq!(
            append_exe_if_needed(PathBuf::from("python3.12")),
            PathBuf::from("python3.12.exe")
        );
        assert_eq!(
            append_exe_if_needed(PathBuf::from("node.EXE")),
            PathBuf::from("node.EXE")
        );

        let mut env = BTreeMap::new();
        env.insert(OsString::from("PATH"), OsString::from("/default"));
        env.insert(OsString::from("SystemRoot"), OsString::from("C:\\Windows"));
        insert_env_case_insensitive(
            &mut env,
            OsString::from("Path"),
            OsString::from("C:\\custom\\bin"),
        );
        insert_env_case_insensitive(
            &mut env,
            OsString::from("SYSTEMROOT"),
            OsString::from("D:\\Win"),
        );
        assert_eq!(env.len(), 2);
        assert_eq!(
            lookup_env_case_insensitive(&env, "PATH"),
            Some(&OsString::from("C:\\custom\\bin"))
        );
        assert_eq!(
            lookup_env_case_insensitive(&env, "systemroot"),
            Some(&OsString::from("D:\\Win"))
        );
    }
}
