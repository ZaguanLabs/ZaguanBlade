//! Terminals an ACP agent runs through Blade (`terminal/*`). Each command runs
//! in its own process group (a job object on Windows) with the agent's own
//! environment, in a workspace folder. Output is kept within a byte limit,
//! dropping the oldest bytes on a character boundary. Released terminals stop
//! and vanish for the agent; the user keeps seeing their last output.
use agent_client_protocol::{
    v1::schema::{CreateTerminalRequest, TerminalExitStatus, TerminalOutputResponse},
    Error,
};
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::{watch, Notify},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_LIVE: usize = 16;
/// Kept per terminal for the agent, whatever limit it asks for.
const MAX_OUTPUT: usize = 1024 * 1024;
/// What the agent view shows.
const DISPLAY_OUTPUT: usize = 64 * 1024;
const MAX_COMMAND: usize = 64 * 1024;
const MAX_ENV: usize = 64;
/// Output still in the pipes when the command exits.
const DRAIN: Duration = Duration::from_millis(250);
/// Updates to the agent view, at most this often per terminal.
const UPDATE_EVERY: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExitView {
    pub exit_code: Option<u32>,
    pub signal: Option<String>,
}

/// What the agent view shows of one terminal.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalView {
    pub id: String,
    pub command: String,
    pub cwd: String,
    pub output: String,
    /// Older output is no longer shown.
    pub truncated: bool,
    pub exit: Option<ExitView>,
    pub released: bool,
}

pub type OnChange = Arc<dyn Fn(TerminalView) + Send + Sync>;

#[derive(Default)]
struct Output {
    tail: VecDeque<u8>,
    total: u64,
}

impl Output {
    fn push(&mut self, bytes: &[u8], keep: usize) {
        self.total += bytes.len() as u64;
        self.tail.extend(bytes);
        let excess = self.tail.len().saturating_sub(keep);
        self.tail.drain(..excess);
    }

    /// The last `limit` bytes as text, starting on a character boundary and
    /// without a character still being written.
    /// Also whether older output was left out.
    fn last(&self, limit: usize) -> (String, bool) {
        let bytes: Vec<u8> = self.tail.iter().copied().collect();
        let mut start = bytes.len().saturating_sub(limit);
        while start < bytes.len() && bytes[start] & 0xC0 == 0x80 {
            start += 1;
        }
        let shown = &bytes[start..];
        (
            String::from_utf8_lossy(&shown[..complete_end(shown)]).into_owned(),
            self.total > shown.len() as u64,
        )
    }
}

/// Where the text ends once a trailing incomplete character is left out.
fn complete_end(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=len.min(3) {
        let byte = bytes[len - back];
        if byte & 0xC0 == 0x80 {
            continue;
        }
        let width = match byte {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if width > back { len - back } else { len };
    }
    len
}

struct Terminal {
    id: String,
    command: String,
    cwd: PathBuf,
    limit: usize,
    output: Mutex<Output>,
    exit_state: Mutex<Option<ExitView>>,
    exit: watch::Sender<Option<ExitView>>,
    changed: Notify,
    released_notify: Notify,
    kill: CancellationToken,
    released: AtomicBool,
    on_change: OnChange,
    emit_lock: Mutex<()>,
}

impl Terminal {
    fn view(&self) -> TerminalView {
        let (output, truncated) = self
            .output
            .lock()
            .map(|output| output.last(DISPLAY_OUTPUT))
            .unwrap_or_default();
        let exit = self
            .exit_state
            .lock()
            .ok()
            .and_then(|exit| exit.clone())
            .or_else(|| self.exit.borrow().clone());
        TerminalView {
            id: self.id.clone(),
            command: self.command.clone(),
            cwd: self.cwd.to_string_lossy().into_owned(),
            output,
            truncated,
            exit,
            released: self.released.load(Ordering::Acquire),
        }
    }

    fn emit_view(&self) {
        let _guard = self.emit_lock.lock().unwrap_or_else(|e| e.into_inner());
        (self.on_change)(self.view());
    }

    /// Publishes exit status and notifies observers synchronously BEFORE
    /// waking `wait_for_exit`, so TurnRecorder always sees final output and
    /// exit status before `TurnEnded`.
    fn publish_exit(&self, exit: ExitView) {
        if let Ok(mut state) = self.exit_state.lock() {
            *state = Some(exit.clone());
        }
        self.emit_view();
        self.exit.send_replace(Some(exit));
        self.changed.notify_one();
    }
}

fn exit_status(exit: &ExitView) -> TerminalExitStatus {
    TerminalExitStatus::new()
        .exit_code(exit.exit_code)
        .signal(exit.signal.clone())
}

#[cfg(unix)]
fn signal_name(number: i32) -> String {
    match number {
        1 => "SIGHUP".to_owned(),
        2 => "SIGINT".to_owned(),
        3 => "SIGQUIT".to_owned(),
        6 => "SIGABRT".to_owned(),
        9 => "SIGKILL".to_owned(),
        13 => "SIGPIPE".to_owned(),
        15 => "SIGTERM".to_owned(),
        _ => format!("SIG{number}"),
    }
}

#[cfg(unix)]
fn wait_leader_nowait(pid: u32) -> Option<ExitView> {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        // WNOWAIT reads the leader's exit status while keeping its zombie PID
        // pinned in the kernel process table so the OS cannot reuse the PGID
        // before we kill remaining background group members and reap.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            let raw_status = unsafe { info.si_status() };
            return Some(match info.si_code {
                libc::CLD_EXITED => ExitView {
                    exit_code: u32::try_from(raw_status).ok(),
                    signal: None,
                },
                libc::CLD_KILLED | libc::CLD_DUMPED => ExitView {
                    exit_code: None,
                    signal: Some(signal_name(raw_status)),
                },
                _ => ExitView {
                    exit_code: None,
                    signal: None,
                },
            });
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return None;
    }
}

fn exit_view(status: Option<std::process::ExitStatus>) -> ExitView {
    let Some(status) = status else {
        return ExitView {
            exit_code: None,
            signal: None,
        };
    };
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(signal_name)
    };
    #[cfg(not(unix))]
    let signal = None;
    ExitView {
        exit_code: status.code().and_then(|code| u32::try_from(code).ok()),
        signal,
    }
}

/// The command itself, below the process group or job wrappers, so its exit
/// is reported even while something it started in the background still runs.
fn leader(child: &mut dyn ChildWrapper) -> &mut dyn ChildWrapper {
    let mut child = child;
    for _ in 0..4 {
        child = child.inner_mut();
    }
    child
}

fn not_found() -> Error {
    agent_client_protocol::v1::schema::Error::resource_not_found(None).into()
}

fn invalid(message: &str) -> Error {
    Error::new(-32602, message.to_owned())
}

#[derive(Default)]
struct LiveTerminals {
    closed: bool,
    reserved: usize,
    entries: HashMap<String, Arc<Terminal>>,
}

struct SlotReservation<'a> {
    live: &'a Mutex<LiveTerminals>,
    active: bool,
}

impl<'a> SlotReservation<'a> {
    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for SlotReservation<'_> {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut live) = self.live.lock() {
                live.reserved = live.reserved.saturating_sub(1);
            }
        }
    }
}

/// The terminals of one agent session.
pub struct Terminals {
    root: PathBuf,
    environment: Vec<(OsString, OsString)>,
    live: Mutex<LiveTerminals>,
}

impl Terminals {
    /// `root` is the workspace; `environment` is the agent's own.
    pub fn new(root: PathBuf, environment: Vec<(OsString, OsString)>) -> Self {
        Self {
            root,
            environment,
            live: Mutex::new(LiveTerminals::default()),
        }
    }

    fn get(&self, id: &str) -> Result<Arc<Terminal>, Error> {
        self.live
            .lock()
            .ok()
            .and_then(|live| live.entries.get(id).cloned())
            .ok_or_else(not_found)
    }

    fn resolve_cwd(root: &Path, cwd: Option<&Path>) -> Result<PathBuf, Error> {
        let Some(cwd) = cwd else {
            return Ok(root.to_path_buf());
        };
        if !cwd.is_absolute() {
            return Err(invalid("cwd must be an absolute path."));
        }
        let real = std::fs::canonicalize(cwd).map_err(|_| invalid("cwd does not exist."))?;
        if !real.starts_with(root) || !real.is_dir() {
            return Err(invalid("cwd must be a folder inside the workspace."));
        }
        Ok(real)
    }

    /// Starts the command. With no arguments, `command` is a shell command line.
    pub async fn create(
        &self,
        request: CreateTerminalRequest,
        on_change: OnChange,
    ) -> Result<String, Error> {
        let size = request.command.len() + request.args.iter().map(String::len).sum::<usize>();
        if request.command.trim().is_empty()
            || size > MAX_COMMAND
            || request.command.contains('\0')
            || request.args.iter().any(|arg| arg.contains('\0'))
        {
            return Err(invalid("The command is empty or too long."));
        }
        if request.env.len() > MAX_ENV
            || request.env.iter().any(|variable| {
                variable.name.is_empty()
                    || variable.name.contains(['=', '\0'])
                    || variable.value.contains('\0')
            })
        {
            return Err(invalid("Invalid environment variables."));
        }
        // Atomically check closed state and reserve a slot under MAX_LIVE before spawning.
        let mut reservation = {
            let mut live = self
                .live
                .lock()
                .map_err(|_| Error::internal_error())?;
            if live.closed {
                return Err(Error::new(-32603, "The session is closed."));
            }
            if live.entries.len() + live.reserved >= MAX_LIVE {
                return Err(Error::new(
                    -32603,
                    "Too many terminals are open; release some first.",
                ));
            }
            live.reserved += 1;
            SlotReservation {
                live: &self.live,
                active: true,
            }
        };

        let limit = request
            .output_byte_limit
            .map_or(MAX_OUTPUT, |limit| (limit as usize).min(MAX_OUTPUT));
        let shell = request.args.is_empty();
        let shown = if shell {
            request.command.clone()
        } else {
            std::iter::once(request.command.as_str())
                .chain(request.args.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        };

        let root = self.root.clone();
        let base_env = self.environment.clone();
        let req_cwd = request.cwd.clone();
        let req_command = request.command.clone();
        let req_args = request.args.clone();
        let req_env: Vec<(String, String)> = request
            .env
            .into_iter()
            .map(|variable| (variable.name, variable.value))
            .collect();

        let (cwd, mut child) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, Box<dyn ChildWrapper>), Error> {
            let cwd = Self::resolve_cwd(&root, req_cwd.as_deref())?;
            let program = if shell {
                shell_program(&base_env)
            } else {
                PathBuf::from(&req_command)
            };
            let mut merged_env = base_env;
            for (name, value) in req_env {
                #[cfg(windows)]
                merged_env.retain(|(existing, _)| {
                    !existing
                        .to_str()
                        .is_some_and(|existing| existing.eq_ignore_ascii_case(&name))
                });
                #[cfg(not(windows))]
                merged_env.retain(|(existing, _)| existing.as_os_str() != std::ffi::OsStr::new(&name));
                merged_env.push((OsString::from(name), OsString::from(value)));
            }
            let mut command = CommandWrap::with_new(&program, |command| {
                if shell {
                    #[cfg(windows)]
                    command.raw_arg(format!("/D /S /C \"{}\"", req_command));
                    #[cfg(not(windows))]
                    command.arg("-c").arg(&req_command);
                } else {
                    command.args(&req_args);
                }
                command
                    .current_dir(&cwd)
                    .env_clear()
                    .envs(merged_env.iter().map(|(key, value)| (key, value)))
                    .stdin(Stdio::null())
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
            let child = command
                .spawn()
                .map_err(|_| invalid("The command could not be started."))?;
            Ok((cwd, child))
        })
        .await
        .map_err(|_| Error::internal_error())??;

        let terminal = Arc::new(Terminal {
            id: format!("term-{}", Uuid::new_v4().simple()),
            command: super::acp_session::clip(&shown, 2048),
            cwd,
            limit,
            output: Mutex::default(),
            exit_state: Mutex::default(),
            exit: watch::Sender::new(None),
            changed: Notify::new(),
            released_notify: Notify::new(),
            kill: CancellationToken::new(),
            released: AtomicBool::new(false),
            on_change,
            emit_lock: Mutex::new(()),
        });
        let id = terminal.id.clone();

        // Commit the reserved slot unless `close_all()` raced while we were spawning.
        {
            let mut live = self.live.lock().map_err(|_| Error::internal_error())?;
            live.reserved = live.reserved.saturating_sub(1);
            reservation.disarm();
            if live.closed {
                drop(live);
                let _ = child.start_kill();
                drop(child);
                return Err(Error::new(-32603, "The session is closed."));
            }
            live.entries.insert(id.clone(), terminal.clone());
        }

        // Emit the initial view synchronously before returning so TurnRecorder
        // immediately knows about the terminal.
        terminal.emit_view();

        let readers = [
            child
                .stdout()
                .take()
                .map(|pipe| read_into(pipe, terminal.clone())),
            child
                .stderr()
                .take()
                .map(|pipe| read_into(pipe, terminal.clone())),
        ];
        let owner = terminal.clone();
        tokio::spawn(async move {
            let mut killed = false;
            #[cfg(unix)]
            let exit = {
                let leader_pid = leader(child.as_mut()).id();
                let mut waited =
                    tokio::task::spawn_blocking(move || leader_pid.and_then(wait_leader_nowait));
                loop {
                    tokio::select! {
                        res = &mut waited => break res.ok().flatten().unwrap_or_else(|| exit_view(None)),
                        _ = owner.kill.cancelled(), if !killed => {
                            killed = true;
                            let _ = child.start_kill();
                        }
                    }
                }
            };
            #[cfg(not(unix))]
            let exit = {
                let status = loop {
                    tokio::select! {
                        status = leader(child.as_mut()).wait() => break status.ok(),
                        _ = owner.kill.cancelled(), if !killed => {
                            killed = true;
                            let _ = child.start_kill();
                        }
                    }
                };
                exit_view(status)
            };

            let _ = tokio::time::timeout(DRAIN, async {
                for reader in readers.into_iter().flatten() {
                    let _ = reader.await;
                }
            })
            .await;
            owner.publish_exit(exit);

            // Background work the command left in its group runs until the
            // terminal is killed or released, or the session ends. On Unix,
            // the leader zombie remains un-reaped until after killpg so the
            // kernel cannot reuse the PGID before we signal it.
            if !killed {
                owner.kill.cancelled().await;
                let _ = child.start_kill();
            }
            #[cfg(unix)]
            {
                let _ = leader(child.as_mut()).wait().await;
            }
        });
        let watched = terminal.clone();
        tokio::spawn(async move {
            let mut exit = watched.exit.subscribe();
            loop {
                let done = exit.borrow_and_update().is_some();
                let released = watched.released.load(Ordering::Acquire);
                if done && released {
                    watched.emit_view();
                    break;
                }
                tokio::select! {
                    _ = watched.changed.notified() => {}
                    changed = exit.changed(), if !done => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    _ = watched.released_notify.notified(), if !released => {}
                }
                let done_now = exit.borrow_and_update().is_some();
                let released_now = watched.released.load(Ordering::Acquire);
                if !done_now && !released_now {
                    // Throttle incremental running output only; wake immediately
                    // if exit or release arrives during the throttle window.
                    tokio::select! {
                        _ = tokio::time::sleep(UPDATE_EVERY) => {}
                        _ = exit.changed() => {}
                        _ = watched.released_notify.notified() => {}
                    }
                }
                watched.emit_view();
                if exit.borrow_and_update().is_some() && watched.released.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        Ok(id)
    }

    pub fn output(&self, id: &str) -> Result<TerminalOutputResponse, Error> {
        let terminal = self.get(id)?;
        let (output, truncated) = terminal
            .output
            .lock()
            .map(|output| output.last(terminal.limit))
            .unwrap_or_default();
        let exit = terminal
            .exit_state
            .lock()
            .ok()
            .and_then(|exit| exit.clone())
            .or_else(|| terminal.exit.borrow().clone());
        Ok(TerminalOutputResponse::new(output, truncated)
            .exit_status(exit.as_ref().map(exit_status)))
    }

    pub async fn wait_for_exit(&self, id: &str) -> Result<TerminalExitStatus, Error> {
        let mut exit = self.get(id)?.exit.subscribe();
        let exit = exit
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::internal_error())?
            .clone();
        Ok(exit.as_ref().map(exit_status).unwrap_or_default())
    }

    /// Stops the command and everything it started; output stays available.
    pub fn kill(&self, id: &str) -> Result<(), Error> {
        self.get(id)?.kill.cancel();
        Ok(())
    }

    /// Stops the command and forgets the terminal; the user still sees it.
    pub fn release(&self, id: &str) -> Result<(), Error> {
        let terminal = self
            .live
            .lock()
            .ok()
            .and_then(|mut live| live.entries.remove(id))
            .ok_or_else(not_found)?;
        terminal.released.store(true, Ordering::Release);
        terminal.kill.cancel();
        terminal.released_notify.notify_waiters();
        terminal.changed.notify_one();
        // Synchronously emit the final released snapshot before the RPC returns.
        terminal.emit_view();
        Ok(())
    }

    /// Stops every terminal; the session ended.
    pub fn close_all(&self) {
        let closed: Vec<_> = self
            .live
            .lock()
            .map(|mut live| {
                live.closed = true;
                live.entries
                    .drain()
                    .map(|(_, terminal)| terminal)
                    .collect()
            })
            .unwrap_or_default();
        for terminal in closed {
            terminal.released.store(true, Ordering::Release);
            terminal.kill.cancel();
            terminal.released_notify.notify_waiters();
            terminal.changed.notify_one();
            terminal.emit_view();
        }
    }
}

impl Drop for Terminals {
    fn drop(&mut self) {
        self.close_all();
    }
}

fn read_into(
    mut pipe: impl AsyncRead + Unpin + Send + 'static,
    terminal: Arc<Terminal>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let keep = terminal.limit.max(DISPLAY_OUTPUT);
        let mut buffer = [0; 8192];
        while let Ok(read) = pipe.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            if let Ok(mut output) = terminal.output.lock() {
                output.push(&buffer[..read], keep);
            }
            terminal.changed.notify_one();
        }
    })
}

#[cfg(not(windows))]
fn is_posix_shell(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|name| name.to_str()),
        Some("sh" | "bash" | "zsh" | "dash" | "ash" | "ksh" | "mksh")
    )
}

#[cfg(windows)]
fn lookup_env_ci<'a>(
    environment: &'a [(OsString, OsString)],
    target: &str,
) -> Option<&'a OsString> {
    environment.iter().find_map(|(key, value)| {
        key.to_str()
            .is_some_and(|k| k.eq_ignore_ascii_case(target))
            .then_some(value)
    })
}

/// The user's POSIX-compatible shell when the agent's environment names one,
/// else `/bin/sh` on Unix or `%COMSPEC%` / `%SystemRoot%\System32\cmd.exe` on Windows.
fn shell_program(environment: &[(OsString, OsString)]) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(comspec) = lookup_env_ci(environment, "COMSPEC") {
            let path = PathBuf::from(comspec);
            if path.is_absolute() && path.is_file() {
                return path;
            }
        }
        if let Some(root) = lookup_env_ci(environment, "SystemRoot")
            .cloned()
            .or_else(|| std::env::var_os("SystemRoot"))
        {
            let candidate = PathBuf::from(root).join("System32").join("cmd.exe");
            if candidate.is_absolute() && candidate.is_file() {
                return candidate;
            }
        }
        PathBuf::from(r"C:\Windows\System32\cmd.exe")
    }
    #[cfg(not(windows))]
    {
        environment
            .iter()
            .find(|(key, _)| key == "SHELL")
            .map(|(_, value)| PathBuf::from(value))
            .filter(|shell| shell.is_absolute() && shell.is_file() && is_posix_shell(shell))
            .unwrap_or_else(|| PathBuf::from("/bin/sh"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_keeps_the_newest_bytes_on_character_boundaries() {
        let mut output = Output::default();
        output.push("añb".as_bytes(), 16);
        assert_eq!(output.last(16), ("añb".into(), false));
        // "ñ" is two bytes; a cut through it starts after it.
        assert_eq!(output.last(2), ("b".into(), true));
        assert_eq!(output.last(3), ("ñb".into(), true));
        let mut output = Output::default();
        output.push(&"€".as_bytes()[..2], 16);
        assert_eq!(
            output.last(16),
            (String::new(), false),
            "still being written"
        );
        output.push(&"€".as_bytes()[2..], 16);
        assert_eq!(output.last(16), ("€".into(), false));
        let mut output = Output::default();
        output.push(b"0123456789", 4);
        assert_eq!(output.tail.len(), 4);
        assert_eq!(output.last(8), ("6789".into(), true));
    }
}

#[cfg(all(test, unix))]
mod process_tests {
    use super::*;
    use agent_client_protocol::v1::schema::EnvVariable;

    fn terminals() -> (
        tempfile::TempDir,
        Terminals,
        Arc<Mutex<Vec<TerminalView>>>,
        OnChange,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let environment = vec![(
            OsString::from("PATH"),
            std::env::var_os("PATH").unwrap_or_default(),
        )];
        let views = Arc::new(Mutex::new(Vec::new()));
        let seen = views.clone();
        let on_change: OnChange = Arc::new(move |view| seen.lock().unwrap().push(view));
        (dir, Terminals::new(root, environment), views, on_change)
    }

    #[tokio::test]
    async fn a_command_runs_in_the_workspace_with_the_agents_environment() {
        let (_dir, terminals, views, on_change) = terminals();
        let id = terminals
            .create(
                CreateTerminalRequest::new("s1", "printf \"$GREETING\"; pwd; exit 3")
                    .env(vec![EnvVariable::new("GREETING", "hi\n")]),
                on_change,
            )
            .await
            .unwrap();
        let exit = terminals.wait_for_exit(&id).await.unwrap();
        assert_eq!(exit.exit_code, Some(3));
        // Exit snapshot must already be delivered synchronously before wait_for_exit returns!
        {
            let last = views.lock().unwrap().last().cloned().unwrap();
            assert!(last.output.starts_with("hi\n"));
            assert_eq!(last.exit.as_ref().and_then(|e| e.exit_code), Some(3));
            assert!(!last.released);
        }
        let output = terminals.output(&id).unwrap();
        assert_eq!(output.output, format!("hi\n{}\n", terminals.root.display()));
        assert!(!output.truncated);
        assert_eq!(output.exit_status.unwrap().exit_code, Some(3));

        terminals.release(&id).unwrap();
        assert_eq!(terminals.output(&id).unwrap_err().code, not_found().code);
        // Released snapshot must be delivered synchronously before release() returns (no sleep!).
        let last = views.lock().unwrap().last().cloned().unwrap();
        assert!(last.released && last.output.starts_with("hi\n"));
        assert_eq!(last.exit.unwrap().exit_code, Some(3));
    }

    #[tokio::test]
    async fn arguments_run_without_a_shell_and_output_is_limited() {
        let (_dir, terminals, _views, on_change) = terminals();
        let id = terminals
            .create(
                CreateTerminalRequest::new("s1", "printf")
                    .args(vec!["%s".into(), "0123456789 $HOME".into()])
                    .output_byte_limit(5),
                on_change,
            )
            .await
            .unwrap();
        terminals.wait_for_exit(&id).await.unwrap();
        let output = terminals.output(&id).unwrap();
        assert_eq!(output.output, "$HOME");
        assert!(output.truncated);
    }

    #[tokio::test]
    async fn kill_stops_the_whole_group_and_exit_does_not_wait_for_background_work() {
        let (dir, terminals, _views, on_change) = terminals();
        let marker = dir.path().join("late");
        let id = terminals
            .create(
                CreateTerminalRequest::new(
                    "s1",
                    format!("(sleep 1; touch {}) & echo started", marker.display()),
                ),
                on_change.clone(),
            )
            .await
            .unwrap();
        // The shell exits at once though its background job still runs.
        let exit = tokio::time::timeout(Duration::from_secs(5), terminals.wait_for_exit(&id))
            .await
            .expect("exit is reported without waiting for background work")
            .unwrap();
        assert_eq!(exit.exit_code, Some(0));
        terminals.kill(&id).unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            !marker.exists(),
            "the background job was stopped with its group"
        );
        assert!(terminals.output(&id).unwrap().output.starts_with("started"));

        let long = terminals
            .create(CreateTerminalRequest::new("s1", "sleep 30"), on_change)
            .await
            .unwrap();
        terminals.kill(&long).unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(5), terminals.wait_for_exit(&long))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exit.signal.as_deref(), Some("SIGKILL"));
    }

    #[tokio::test]
    async fn requests_outside_the_workspace_or_over_limits_are_refused() {
        let (_dir, terminals, _views, on_change) = terminals();
        let outside = tempfile::tempdir().unwrap();
        for request in [
            CreateTerminalRequest::new("s1", "true").cwd(outside.path().to_path_buf()),
            CreateTerminalRequest::new("s1", "true").cwd(PathBuf::from("relative")),
            CreateTerminalRequest::new("s1", "  "),
            CreateTerminalRequest::new("s1", "true").env(vec![EnvVariable::new("A=B", "x")]),
        ] {
            assert_eq!(
                terminals
                    .create(request, on_change.clone())
                    .await
                    .unwrap_err()
                    .code,
                invalid("").code
            );
        }
        let mut ids = Vec::with_capacity(MAX_LIVE);
        for _ in 0..MAX_LIVE {
            ids.push(
                terminals
                    .create(
                        CreateTerminalRequest::new("s1", "sleep 30"),
                        on_change.clone(),
                    )
                    .await
                    .unwrap(),
            );
        }
        assert!(terminals
            .create(CreateTerminalRequest::new("s1", "true"), on_change.clone())
            .await
            .is_err());
        terminals.release(&ids[0]).unwrap();
        assert!(terminals
            .create(CreateTerminalRequest::new("s1", "true"), on_change)
            .await
            .is_ok());
        terminals.close_all();
        assert!(terminals.output(&ids[1]).is_err());
    }

    #[tokio::test]
    async fn concurrent_create_enforces_max_live_and_close_all_rejects_new_spawns() {
        let (_dir, terminals, _views, on_change) = terminals();
        let terminals = Arc::new(terminals);
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..(MAX_LIVE + 8) {
            let terminals = terminals.clone();
            let on_change = on_change.clone();
            set.spawn(async move {
                terminals
                    .create(CreateTerminalRequest::new("s1", "sleep 30"), on_change)
                    .await
            });
        }
        let mut succeeded = Vec::new();
        let mut failed = 0usize;
        while let Some(res) = set.join_next().await {
            match res.unwrap() {
                Ok(id) => succeeded.push(id),
                Err(_) => failed += 1,
            }
        }
        assert_eq!(succeeded.len(), MAX_LIVE, "must never exceed MAX_LIVE");
        assert_eq!(failed, 8);

        terminals.close_all();
        // After close_all, no further terminal can be created.
        assert!(terminals
            .create(CreateTerminalRequest::new("s1", "true"), on_change)
            .await
            .is_err());
        let live = terminals.live.lock().unwrap();
        assert!(live.closed);
        assert!(live.entries.is_empty());
        assert_eq!(live.reserved, 0);
    }

    #[test]
    fn shell_program_rejects_non_posix_shells_on_unix() {
        let dir = tempfile::tempdir().unwrap();
        let fake_fish = dir.path().join("fish");
        let fake_nu = dir.path().join("nu");
        let fake_bash = dir.path().join("bash");
        std::fs::write(&fake_fish, "#!/bin/sh\n").unwrap();
        std::fs::write(&fake_nu, "#!/bin/sh\n").unwrap();
        std::fs::write(&fake_bash, "#!/bin/sh\n").unwrap();

        assert_eq!(
            shell_program(&[(OsString::from("SHELL"), fake_fish.into_os_string())]),
            PathBuf::from("/bin/sh")
        );
        assert_eq!(
            shell_program(&[(OsString::from("SHELL"), fake_nu.into_os_string())]),
            PathBuf::from("/bin/sh")
        );
        assert_eq!(
            shell_program(&[(OsString::from("SHELL"), fake_bash.clone().into_os_string())]),
            fake_bash
        );
    }
}
