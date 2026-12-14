use serde::Serialize;
use std::env;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const PROBE_MAX_STDOUT_BYTES: usize = 16 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Environment information sent to zcoderd during authentication
#[derive(Debug, Clone, Serialize, Default)]
pub struct EnvironmentInfo {
    /// Operating system: linux, darwin, windows
    pub os: String,
    /// OS version string (e.g., "Ubuntu 22.04", "macOS 14.2")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    /// CPU architecture: amd64, arm64
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// Default shell path
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// System package manager: apt, brew, dnf, pacman, winget, choco
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_manager: Option<String>,
    /// User's home directory
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_dir: Option<String>,
    /// Current working directory
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Docker is available
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_docker: Option<bool>,
    /// Git is available
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_git: Option<bool>,
    /// Node.js version if installed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_version: Option<String>,
    /// Python version if installed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub python_version: Option<String>,
    /// Go version if installed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub go_version: Option<String>,
    /// Rust version if installed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rust_version: Option<String>,
    /// Editor/IDE name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    /// Current local date
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_date: Option<String>,
    /// Current local time
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_time: Option<String>,
}

#[derive(Debug, Clone)]
struct StaticEnvironmentInfo {
    os: String,
    os_version: Option<String>,
    arch: Option<String>,
    shell: Option<String>,
    package_manager: Option<String>,
    home_dir: Option<String>,
    has_docker: bool,
    has_git: bool,
    node_version: Option<String>,
    python_version: Option<String>,
    go_version: Option<String>,
    rust_version: Option<String>,
}

static STATIC_ENV_CACHE: OnceLock<StaticEnvironmentInfo> = OnceLock::new();

impl StaticEnvironmentInfo {
    fn collect() -> Self {
        let os = detect_os();
        let arch = detect_arch();
        let shell = detect_shell();
        let package_manager = detect_package_manager();
        let home_dir =
            directories::BaseDirs::new().map(|b| b.home_dir().to_string_lossy().to_string());

        // Check for available tools via pure-Rust PATH scan (no subprocesses)
        let has_git = check_command_exists("git");
        let has_docker = check_command_exists("docker");

        // Run version and OS version probes concurrently with bounded timeouts
        let (os_version, node_version, python_version, go_version, rust_version) =
            std::thread::scope(|scope| {
                let os_handle = scope.spawn(detect_os_version);
                let node_handle = scope.spawn(|| get_version("node", &["-v"]));
                let python_handle = scope.spawn(|| {
                    get_version("python3", &["--version"])
                        .or_else(|| get_version("python", &["--version"]))
                });
                let go_handle = scope.spawn(|| get_version("go", &["version"]));
                let rust_handle = scope.spawn(|| get_version("rustc", &["--version"]));

                (
                    os_handle.join().ok().flatten(),
                    node_handle.join().ok().flatten(),
                    python_handle.join().ok().flatten(),
                    go_handle.join().ok().flatten(),
                    rust_handle.join().ok().flatten(),
                )
            });

        Self {
            os,
            os_version,
            arch,
            shell,
            package_manager,
            home_dir,
            has_docker,
            has_git,
            node_version,
            python_version,
            go_version,
            rust_version,
        }
    }
}

fn resolve_working_dir(owd: Option<String>, current_dir: Option<PathBuf>) -> Option<String> {
    owd.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| current_dir.map(|p| p.to_string_lossy().to_string()))
}

impl EnvironmentInfo {
    /// Collect environment information from the system.
    /// Static host metadata and toolchain versions are probed once (concurrently
    /// with per-command timeouts) and cached across reconnects; working directory
    /// and local date/time are refreshed on every call.
    pub fn collect() -> Self {
        let cached = STATIC_ENV_CACHE.get_or_init(StaticEnvironmentInfo::collect);

        // For AppImage: Use OWD (Original Working Directory) if available and non-empty.
        // AppImages change CWD to their mount point (/tmp/.mount_XXX/usr),
        // but preserve the original directory in OWD.
        let working_dir = resolve_working_dir(env::var("OWD").ok(), env::current_dir().ok());

        let now = chrono::Local::now();
        let local_date = Some(now.format("%Y-%m-%d").to_string());
        let local_time = Some(now.format("%H:%M:%S %z").to_string());

        EnvironmentInfo {
            os: cached.os.clone(),
            os_version: cached.os_version.clone(),
            arch: cached.arch.clone(),
            shell: cached.shell.clone(),
            package_manager: cached.package_manager.clone(),
            home_dir: cached.home_dir.clone(),
            working_dir,
            has_docker: Some(cached.has_docker),
            has_git: Some(cached.has_git),
            node_version: cached.node_version.clone(),
            python_version: cached.python_version.clone(),
            go_version: cached.go_version.clone(),
            rust_version: cached.rust_version.clone(),
            editor: Some("zblade".to_string()),
            local_date,
            local_time,
        }
    }
}

/// Detect the operating system
fn detect_os() -> String {
    #[cfg(target_os = "linux")]
    {
        "linux".to_string()
    }
    #[cfg(target_os = "macos")]
    {
        "darwin".to_string()
    }
    #[cfg(target_os = "windows")]
    {
        "windows".to_string()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        env::consts::OS.to_string()
    }
}

/// Detect CPU architecture
fn detect_arch() -> Option<String> {
    let arch = env::consts::ARCH;
    let normalized = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => arch,
    };
    Some(normalized.to_string())
}

/// Detect OS version
fn detect_os_version() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        // Try to read /etc/os-release
        if let Ok(content) = std::fs::read_to_string("/etc/os-release") {
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                    let value = rest.trim().trim_matches('"');
                    if !value.is_empty() {
                        return Some(value.to_string());
                    }
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let program = find_executable_in_path("sw_vers")
            .unwrap_or_else(|| PathBuf::from("/usr/bin/sw_vers"));
        let stdout = run_command_with_timeout(
            program.as_os_str(),
            &["-productVersion"],
            PROBE_TIMEOUT,
        )?;
        let version = stdout.trim();
        if version.is_empty() {
            return None;
        }
        Some(format!("macOS {}", version))
    }
    #[cfg(target_os = "windows")]
    {
        let comspec = env::var_os("COMSPEC").unwrap_or_else(|| std::ffi::OsString::from("cmd"));
        let stdout = run_command_with_timeout(&comspec, &["/C", "ver"], PROBE_TIMEOUT)?;
        let version = stdout.trim();
        if version.is_empty() {
            return None;
        }
        Some(version.to_string())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Detect the default shell
fn detect_shell() -> Option<String> {
    #[cfg(unix)]
    {
        env::var("SHELL").ok().filter(|s| !s.trim().is_empty())
    }
    #[cfg(windows)]
    {
        env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some("powershell".to_string()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Detect the system package manager
fn detect_package_manager() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if check_command_exists("brew") {
            return Some("brew".to_string());
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        if check_command_exists("winget") {
            return Some("winget".to_string());
        }
        if check_command_exists("choco") {
            return Some("choco".to_string());
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        // Check common package managers in order of popularity
        if check_command_exists("apt-get") {
            return Some("apt".to_string());
        }
        if check_command_exists("dnf") {
            return Some("dnf".to_string());
        }
        if check_command_exists("yum") {
            return Some("yum".to_string());
        }
        if check_command_exists("pacman") {
            return Some("pacman".to_string());
        }
        if check_command_exists("zypper") {
            return Some("zypper".to_string());
        }
        if check_command_exists("apk") {
            return Some("apk".to_string());
        }
        None
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

fn is_windows_apps_dir(dir: &Path) -> bool {
    let normalized = dir
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    normalized.ends_with("/microsoft/windowsapps")
        || normalized.contains("/microsoft/windowsapps/")
}

fn is_executable_file(path: &Path, check_unix_exec_bit: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    if check_unix_exec_bit {
        use std::os::unix::fs::PermissionsExt;
        return meta.permissions().mode() & 0o111 != 0;
    }
    let _ = check_unix_exec_bit;
    true
}

fn find_executable_in_paths(
    cmd: &str,
    dirs: &[PathBuf],
    pathext: Option<&str>,
    is_windows: bool,
) -> Option<PathBuf> {
    if cmd.trim().is_empty() {
        return None;
    }

    if is_windows {
        let exts: Vec<String> = pathext
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD")
            .split(';')
            .map(|ext| ext.trim())
            .filter(|ext| !ext.is_empty())
            .map(|ext| {
                if ext.starts_with('.') {
                    ext.to_string()
                } else {
                    format!(".{}", ext)
                }
            })
            .collect();

        let cmd_lower = cmd.to_ascii_lowercase();
        let has_known_ext = exts
            .iter()
            .any(|ext| cmd_lower.ends_with(&ext.to_ascii_lowercase()));

        for dir in dirs {
            if dir.as_os_str().is_empty() || is_windows_apps_dir(dir) {
                continue;
            }
            if has_known_ext {
                let candidate = dir.join(cmd);
                if is_executable_file(&candidate, false) {
                    return Some(candidate);
                }
            }
            for ext in &exts {
                let candidate = dir.join(format!("{}{}", cmd, ext));
                if is_executable_file(&candidate, false) {
                    return Some(candidate);
                }
                let lower_ext = ext.to_ascii_lowercase();
                if lower_ext != *ext {
                    let lower_candidate = dir.join(format!("{}{}", cmd, lower_ext));
                    if is_executable_file(&lower_candidate, false) {
                        return Some(lower_candidate);
                    }
                }
            }
        }
        None
    } else {
        for dir in dirs {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(cmd);
            if is_executable_file(&candidate, true) {
                return Some(candidate);
            }
        }
        None
    }
}

fn find_executable_in_path(cmd: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = env::split_paths(&path_var).collect();
    let pathext = env::var("PATHEXT").ok();
    find_executable_in_paths(cmd, &dirs, pathext.as_deref(), cfg!(windows))
}

/// Check if a command exists in PATH without spawning external `which`/`where` subprocesses.
fn check_command_exists(cmd: &str) -> bool {
    find_executable_in_path(cmd).is_some()
}

/// Run a probe command with a hard wall-clock timeout and bounded stdout capture.
/// On Windows, sets `CREATE_NO_WINDOW` so background probes never flash console windows.
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn run_command_with_timeout(program: &OsStr, args: &[&str], timeout: Duration) -> Option<String> {
    use std::process::{Command, Stdio};

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .by_ref()
            .take(PROBE_MAX_STDOUT_BYTES as u64)
            .read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10).min(deadline - now));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    let status = status?;
    if !status.success() {
        return None;
    }

    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Get version string from a command
fn get_version(cmd: &str, args: &[&str]) -> Option<String> {
    let program = find_executable_in_path(cmd)?;
    let stdout = run_command_with_timeout(program.as_os_str(), args, PROBE_TIMEOUT)?;
    let version_str = stdout.trim();

    // Extract version number from common formats
    // "v20.10.0" -> "20.10.0"
    // "Python 3.11.4" -> "3.11.4"
    // "go version go1.22.0 linux/amd64" -> "1.22.0"
    // "rustc 1.75.0 (82e1608df 2023-12-21)" -> "1.75.0"

    extract_version(version_str)
}

/// Extract version number from various output formats
fn extract_version(s: &str) -> Option<String> {
    static VERSION_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"v?(\d+\.\d+(?:\.\d+)?)").unwrap());

    VERSION_RE
        .captures(s)?
        .get(1)
        .map(|m| m.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_os() {
        let os = detect_os();
        assert!(!os.is_empty());
        #[cfg(target_os = "linux")]
        assert_eq!(os, "linux");
        #[cfg(target_os = "macos")]
        assert_eq!(os, "darwin");
        #[cfg(target_os = "windows")]
        assert_eq!(os, "windows");
    }

    #[test]
    fn test_detect_arch() {
        let arch = detect_arch();
        assert!(arch.is_some());
        let arch = arch.unwrap();
        assert!(arch == "amd64" || arch == "arm64" || !arch.is_empty());
    }

    #[test]
    fn test_extract_version() {
        assert_eq!(extract_version("v20.10.0"), Some("20.10.0".to_string()));
        assert_eq!(extract_version("Python 3.11.4"), Some("3.11.4".to_string()));
        assert_eq!(
            extract_version("go version go1.22.0 linux/amd64"),
            Some("1.22.0".to_string())
        );
        assert_eq!(
            extract_version("rustc 1.75.0 (82e1608df 2023-12-21)"),
            Some("1.75.0".to_string())
        );
        assert_eq!(
            extract_version("node v20.10.0"),
            Some("20.10.0".to_string())
        );
    }

    #[test]
    fn test_resolve_working_dir_filters_empty_owd() {
        let fallback = Some(PathBuf::from("/workspace/fallback"));
        assert_eq!(
            resolve_working_dir(Some(String::new()), fallback.clone()),
            Some("/workspace/fallback".to_string())
        );
        assert_eq!(
            resolve_working_dir(Some("   ".to_string()), fallback.clone()),
            Some("/workspace/fallback".to_string())
        );
        assert_eq!(
            resolve_working_dir(Some("/original/dir".to_string()), fallback),
            Some("/original/dir".to_string())
        );
    }

    #[test]
    fn test_find_executable_respects_windows_apps_and_pathext() {
        let temp = tempfile::tempdir().expect("tempdir");
        let windows_apps = temp
            .path()
            .join("AppData")
            .join("Local")
            .join("Microsoft")
            .join("WindowsApps");
        let real_bin = temp.path().join("bin");
        std::fs::create_dir_all(&windows_apps).unwrap();
        std::fs::create_dir_all(&real_bin).unwrap();

        std::fs::write(windows_apps.join("python3.exe"), b"stub").unwrap();
        let real_python = real_bin.join("python3.exe");
        std::fs::write(&real_python, b"real").unwrap();

        let found = find_executable_in_paths(
            "python3",
            &[windows_apps.clone(), real_bin.clone()],
            Some(".COM;.EXE;.BAT"),
            true,
        );
        assert_eq!(found, Some(real_python));

        let stub_only =
            find_executable_in_paths("python3", &[windows_apps], Some(".EXE"), true);
        assert_eq!(stub_only, None);
    }

    #[cfg(unix)]
    #[test]
    fn test_find_executable_requires_exec_bit_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().expect("tempdir");
        let non_exec = temp.path().join("mytool");
        std::fs::write(&non_exec, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(
            find_executable_in_paths("mytool", &[temp.path().to_path_buf()], None, false),
            None
        );

        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            find_executable_in_paths("mytool", &[temp.path().to_path_buf()], None, false),
            Some(non_exec)
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_run_command_with_timeout_kills_hung_process() {
        let start = Instant::now();
        let output =
            run_command_with_timeout(OsStr::new("sleep"), &["5"], Duration::from_millis(80));
        assert!(output.is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn test_collect_environment() {
        let env = EnvironmentInfo::collect();
        assert!(!env.os.is_empty());
        assert!(env.arch.is_some());
        assert!(env.home_dir.is_some());
    }
}
