use crate::blade_event_scheduler;
use crate::events::{event_names, TerminalCwdChangedPayload};
use portable_pty::{ChildKiller, CommandBuilder, NativePtySystem, PtySize, PtySystem};
use serde::Serialize;
use std::{
    collections::HashMap,
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{Emitter, Runtime};

/// Strip AppImage-specific environment variables from a CommandBuilder.
///
/// When running as an AppImage, the runtime injects several env vars that leak
/// into child processes and cause subtle bugs:
///
/// - **ARGV0**: zsh uses `$ARGV0` as `argv[0]` for every external command it
///   spawns. This causes commands like `rm -i` to display the AppImage path
///   instead of their own name in prompts/output.
/// - **APPIMAGE**: Absolute path to the AppImage file.
/// - **APPDIR**: Path to the SquashFS mount point.
/// - **OWD**: Original working directory before AppImage changed CWD.
///
/// These are only meaningful inside the AppImage's own AppRun script and should
/// not propagate into user-facing terminals or command execution.
fn strip_appimage_env(cmd: &mut CommandBuilder) {
    cmd.env_remove("ARGV0");
    cmd.env_remove("APPIMAGE");
    cmd.env_remove("APPDIR");
    cmd.env_remove("OWD");
}

fn strip_python_runtime_env(cmd: &mut CommandBuilder) {
    cmd.env_remove("PYTHONHOME");
    cmd.env_remove("PYTHONPATH");
    cmd.env_remove("PYTHONEXECUTABLE");
    cmd.env_remove("PYTHONUSERBASE");
    cmd.env_remove("__PYVENV_LAUNCHER__");
}

/// Handle stored in `AppState::executing_commands` so cancelling or stopping
/// generation both sets the cancel flag AND actively kills the child process
/// (unblocking silent commands like `sleep 60` immediately).
pub struct ExecutingCommandHandle {
    cancel: Arc<AtomicBool>,
    killer: Mutex<Option<(Box<dyn ChildKiller + Send + Sync>, Option<u32>)>>,
}

impl ExecutingCommandHandle {
    pub fn new(
        cancel: Arc<AtomicBool>,
        killer: Box<dyn ChildKiller + Send + Sync>,
        pid: Option<u32>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cancel,
            killer: Mutex::new(Some((killer, pid))),
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let taken = self.killer.lock().ok().and_then(|mut slot| slot.take());
        if let Some((mut killer, pid)) = taken {
            #[cfg(unix)]
            if let Some(pid) = pid {
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            #[cfg(not(unix))]
            let _ = pid;
            let _ = killer.kill();
        }
    }

    /// Disarms the process killer before reaping so a late cancel can never
    /// signal a reused PID.
    pub fn disarm(&self) {
        if let Ok(mut slot) = self.killer.lock() {
            slot.take();
        }
    }
}

/// Decodes arbitrary byte chunks from a PTY reader into UTF-8 text while
/// carrying over any 1..3-byte incomplete trailing UTF-8 sequence across reads.
#[derive(Default)]
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    fn push(&mut self, bytes: &[u8]) -> Option<String> {
        self.pending.extend_from_slice(bytes);
        let complete = utf8_complete_prefix_len(&self.pending);
        if complete == 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&self.pending[..complete]).into_owned();
        self.pending.drain(..complete);
        Some(text)
    }

    fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let bytes = std::mem::take(&mut self.pending);
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
}

// Helper struct to hold the PTY state
pub struct PtyState {
    pub writer: Box<dyn Write + Send>,
    pub master: Box<dyn portable_pty::MasterPty + Send>,
    // We keep the child around to check exit status if needed,
    // though portable-pty child doesn't always strictly need to be held if we just kill it.
    // However, for proper cleanup it's good.
    pub child: Box<dyn portable_pty::Child + Send + Sync>,
    pub seq: Arc<Mutex<u64>>, // v1.1: sequence number for TerminalOutput events
    pub owner: crate::blade_protocol::TerminalOwner, // v1.1: ownership tracking
    pub hidden_input_echoes: Arc<Mutex<Vec<String>>>,
    pub expecting_sentinel_wrapper: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
pub struct PendingTerminalWrite {
    data: String,
    hidden: bool,
}

/// Upper bound on retained background-command output (Codex parity: 1 MiB).
/// Keeps a live long-runner from growing an unbounded buffer and OOMing the app.
const BG_OUTPUT_MAX_BYTES: usize = 1024 * 1024;
/// Upper bound on retained blocking-command output so runaway commands cannot OOM Blade.
const BLOCKING_OUTPUT_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Maximum time to wait for trailing PTY output after the direct child exits
/// (prevents a detached grandchild holding the slave fd from hanging completion).
const POST_EXIT_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
/// Clamp for how long a `command_session` poll may block (must stay under the
/// 45s inline-tool execution ceiling — see tool_execution/executor.rs).
pub const BG_POLL_MAX_WAIT_MS: u64 = 30_000;
/// Max concurrent background sessions retained before the oldest is evicted.
/// Desktop-appropriate (Codex uses 64 server-side); bounds registry growth.
const MAX_BG_JOBS: usize = 32;

/// Byte-capped output buffer for a background command.
///
/// Appended by the reader thread and drained by `command_session` polls. When
/// the retained text exceeds the cap, the OLDEST bytes are dropped (tail-biased)
/// and counted in `dropped` so absolute read offsets stay correct — a reader's
/// cursor is an absolute byte position into the full (pre-truncation) stream.
/// (A head+tail variant that preserves early banners is a Phase 2 refinement.)
#[derive(Debug)]
pub struct BgOutputBuffer {
    text: String,
    /// Byte offset in `text` where retained output starts. Bytes before it have
    /// been logically dropped and are reclaimed in batches (see `append`), so
    /// `text` may hold up to `max_bytes / 2` of dead prefix.
    head: usize,
    /// Total bytes ever appended (monotonic; == absolute end offset).
    total: usize,
    /// Bytes dropped from the front == absolute offset of the retained text.
    dropped: usize,
    /// Cap on retained bytes. `usize::MAX` == unbounded (blocking commands, which
    /// must return their full output exactly as before this feature existed).
    max_bytes: usize,
}

impl Default for BgOutputBuffer {
    fn default() -> Self {
        Self::new(BG_OUTPUT_MAX_BYTES)
    }
}

impl BgOutputBuffer {
    fn new(max_bytes: usize) -> Self {
        Self {
            text: String::new(),
            head: 0,
            total: 0,
            dropped: 0,
            max_bytes,
        }
    }

    /// The live window: the most recent `<= max_bytes` bytes of output.
    fn retained(&self) -> &str {
        &self.text[self.head..]
    }

    fn append(&mut self, chunk: &str) {
        self.text.push_str(chunk);
        self.total += chunk.len();

        let retained_len = self.text.len() - self.head;
        if retained_len <= self.max_bytes {
            return;
        }

        // Removing bytes from the front of a String memmoves everything after
        // them. The reader thread appends in 4 KiB chunks, so trimming on every
        // append would rewrite the entire ~1 MiB buffer thousands of times over
        // a long-running command. Advance a window head instead, and reclaim the
        // dead prefix only once it is worth a single memmove — the retained text
        // is byte-for-byte what an eager trim would leave.
        let mut cut = self.head + (retained_len - self.max_bytes);
        // Drop whole chars from the front so we never split a UTF-8 boundary.
        while cut < self.text.len() && !self.text.is_char_boundary(cut) {
            cut += 1;
        }
        self.dropped += cut - self.head;
        self.head = cut;

        if self.head >= self.max_bytes / 2 {
            self.text.drain(..self.head);
            self.head = 0;
        }
    }

    /// Full retained text (for the terminal exit events). At most the cap; if
    /// any bytes were dropped, a notice is prepended so truncation is never silent.
    fn snapshot(&self) -> String {
        if self.dropped > 0 {
            let mut out = format!("[… {} bytes of earlier output truncated …]\n", self.dropped);
            out.push_str(self.retained());
            out
        } else {
            self.retained().to_string()
        }
    }

    /// Absolute count of all bytes ever appended (== end offset of the stream).
    fn total_appended(&self) -> usize {
        self.total
    }

    /// Return output produced since absolute offset `cursor`, and the new cursor.
    /// If `cursor` points into already-dropped bytes, returns everything retained
    /// with a truncation notice and advances the cursor past the gap.
    fn read_from(&self, cursor: usize) -> (String, usize) {
        if cursor >= self.total {
            return (String::new(), self.total);
        }
        if cursor < self.dropped {
            let omitted = self.dropped - cursor;
            let mut out = format!("[… {omitted} bytes of earlier output truncated …]\n");
            out.push_str(self.retained());
            return (out, self.total);
        }
        let start = cursor - self.dropped;
        (self.retained()[start..].to_string(), self.total)
    }
}

#[derive(Debug, Clone)]
pub enum BgStatus {
    Running,
    Exited(i32),
}

/// A backgrounded command the model can re-attach to by `session_id`.
/// The `buffer` Arc is shared with the still-running reader thread, so polls see
/// live output; the entry is retained after exit so a final poll gets the tail
/// and the real exit code.
pub struct BgJob {
    pub terminal_id: String,
    pub pid: Option<u32>,
    pub buffer: Arc<Mutex<BgOutputBuffer>>,
    /// Absolute byte offset already delivered to the model.
    pub consumed: usize,
    pub status: BgStatus,
    pub started_at: Instant,
}

/// Choose which session to evict when the registry is at capacity. Prefers the
/// oldest already-exited job (cheap — already dead); if all are running, the
/// oldest by start time (which the caller then kills). Returns `None` if there
/// is still room (`len < cap`).
fn select_eviction_victim(jobs: &HashMap<String, BgJob>, cap: usize) -> Option<String> {
    if jobs.len() < cap {
        return None;
    }
    jobs.values()
        .filter(|j| matches!(j.status, BgStatus::Exited(_)))
        .min_by_key(|j| j.started_at)
        .or_else(|| jobs.values().min_by_key(|j| j.started_at))
        .map(|j| j.terminal_id.clone())
}

pub struct TerminalManager {
    // Map of Terminal ID -> PtyState
    pub ptys: Arc<Mutex<HashMap<String, PtyState>>>,
    pub pending_writes: Arc<Mutex<HashMap<String, Vec<PendingTerminalWrite>>>>,
    pub external_killers: Arc<Mutex<HashMap<String, Box<dyn ChildKiller + Send + Sync>>>>,
    pub external_writers: Arc<Mutex<HashMap<String, Box<dyn Write + Send>>>>,
    /// Background AI-command sessions, keyed by `session_id` (== terminal_id).
    pub bg_jobs: Arc<Mutex<HashMap<String, BgJob>>>,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            ptys: Arc::new(Mutex::new(HashMap::new())),
            pending_writes: Arc::new(Mutex::new(HashMap::new())),
            external_killers: Arc::new(Mutex::new(HashMap::new())),
            external_writers: Arc::new(Mutex::new(HashMap::new())),
            bg_jobs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Drain new output for a background session and its current status.
    /// Advances the stored cursor. Returns `None` if the session is unknown.
    pub fn bg_poll(&self, session_id: &str) -> Option<(String, BgStatus)> {
        let (buffer, consumed, status) = {
            let jobs = self.bg_jobs.lock().ok()?;
            let job = jobs.get(session_id)?;
            (job.buffer.clone(), job.consumed, job.status.clone())
        };
        // Read without holding the registry lock.
        let (delta, new_consumed) = match buffer.lock() {
            Ok(buf) => buf.read_from(consumed),
            Err(_) => (String::new(), consumed),
        };
        if new_consumed != consumed {
            if let Ok(mut jobs) = self.bg_jobs.lock() {
                if let Some(job) = jobs.get_mut(session_id) {
                    job.consumed = new_consumed;
                }
            }
        }
        Some((delta, status))
    }

    /// Write bytes to a background session's stdin (PTY). `"\u{0003}"` = Ctrl-C.
    pub fn bg_write(&self, session_id: &str, input: &str) -> Result<(), String> {
        let mut writers = self.external_writers.lock().map_err(|e| e.to_string())?;
        let writer = writers.get_mut(session_id).ok_or_else(|| {
            format!("session '{session_id}' is no longer writable (process ended?)")
        })?;
        writer
            .write_all(input.as_bytes())
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    }

    /// Force-kill a background session's process.
    pub fn bg_kill(&self, session_id: &str) -> Result<(), String> {
        let mut killers = self.external_killers.lock().map_err(|e| e.to_string())?;
        match killers.get_mut(session_id) {
            Some(killer) => killer.kill().map_err(|e| e.to_string()),
            None => Ok(()), // already exited; nothing to kill
        }
    }

    /// Peek a background session's status and elapsed wall-time (seconds) WITHOUT
    /// draining its output. Returns `None` if the session is unknown.
    pub fn bg_peek(&self, session_id: &str) -> Option<(BgStatus, u64)> {
        let jobs = self.bg_jobs.lock().ok()?;
        let job = jobs.get(session_id)?;
        Some((job.status.clone(), job.started_at.elapsed().as_secs()))
    }

    /// Kill every still-running background session and clear the registry.
    /// Called on graceful shutdown so detached processes don't linger.
    pub fn terminate_all_bg_jobs(&self) {
        let running_ids: Vec<String> = match self.bg_jobs.lock() {
            Ok(mut jobs) => {
                let ids = jobs
                    .values()
                    .filter(|j| matches!(j.status, BgStatus::Running))
                    .map(|j| j.terminal_id.clone())
                    .collect();
                jobs.clear();
                ids
            }
            Err(_) => return,
        };
        if let Ok(mut killers) = self.external_killers.lock() {
            for id in running_ids {
                if let Some(killer) = killers.get_mut(&id) {
                    let _ = killer.kill();
                }
            }
        }
    }

    /// Kill every active interactive terminal, login PTY, blocking command, and
    /// background job so no child processes outlive application exit.
    pub fn terminate_all(&self) {
        self.terminate_all_bg_jobs();
        if let Ok(mut pending) = self.pending_writes.lock() {
            pending.clear();
        }
        if let Ok(mut writers) = self.external_writers.lock() {
            writers.clear();
        }
        let external_killers: Vec<Box<dyn ChildKiller + Send + Sync>> = self
            .external_killers
            .lock()
            .map(|mut map| map.drain().map(|(_, killer)| killer).collect())
            .unwrap_or_default();
        for mut killer in external_killers {
            let _ = killer.kill();
        }
        let active_ptys: Vec<PtyState> = self
            .ptys
            .lock()
            .map(|mut map| map.drain().map(|(_, pty)| pty).collect())
            .unwrap_or_default();
        for pty in active_ptys {
            terminate_pty_state(pty);
        }
    }

    pub(crate) fn write_input(&self, id: String, data: String, hidden: bool) -> Result<(), String> {
        write_to_terminal_maps(
            &self.ptys,
            &self.external_writers,
            &self.pending_writes,
            id,
            data,
            hidden,
        )
    }

    pub(crate) fn resize_pty(&self, id: String, rows: u16, cols: u16) -> Result<(), String> {
        resize_terminal_map(&self.ptys, &id, rows, cols)
    }

    pub(crate) fn kill_pty(&self, id: String) -> Result<(), String> {
        kill_terminal_maps(
            &self.ptys,
            &self.external_killers,
            &self.external_writers,
            &self.pending_writes,
            &id,
        )
    }
}

#[derive(Debug, Clone, Serialize)]
struct BladeCmdStarted {
    terminal_id: String,
    call_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct BladeCmdExited {
    terminal_id: String,
    call_id: String,
    exit_code: i32,
    output: String,
}

#[derive(Debug, Default)]
struct SentinelStripResult {
    cleaned: String,
    started: Vec<String>,
    exited: Vec<(String, i32)>,
}

fn configure_terminal_environment(cmd: &mut CommandBuilder) {
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");

    let lang = std::env::var("LANG").unwrap_or_else(|_| "en_US.UTF-8".to_string());
    cmd.env("LANG", &lang);
    if let Ok(lc_all) = std::env::var("LC_ALL") {
        cmd.env("LC_ALL", lc_all);
    } else {
        cmd.env("LC_ALL", &lang);
    }

    strip_appimage_env(cmd);
    strip_python_runtime_env(cmd);
}

fn emit_terminal_output<R: Runtime>(app: &tauri::AppHandle<R>, id: &str, data: String) {
    if data.is_empty() {
        return;
    }

    blade_event_scheduler::queue_terminal_output(app, id, data);
}

fn emit_terminal_exit<R: Runtime>(app: &tauri::AppHandle<R>, id: String, exit_code: i32) {
    blade_event_scheduler::emit_blade_event(
        app,
        None,
        crate::blade_protocol::BladeEvent::Terminal(crate::blade_protocol::TerminalEvent::Exit {
            id,
            code: exit_code,
        }),
    );
}

fn take_terminal_state(
    terminal_id: &str,
    ptys: &Arc<Mutex<HashMap<String, PtyState>>>,
) -> Option<PtyState> {
    ptys.lock().unwrap().remove(terminal_id)
}

fn take_pending_writes(
    terminal_id: &str,
    pending_writes: &Arc<Mutex<HashMap<String, Vec<PendingTerminalWrite>>>>,
) -> Vec<PendingTerminalWrite> {
    pending_writes
        .lock()
        .unwrap()
        .remove(terminal_id)
        .unwrap_or_default()
}

fn queue_pending_write(
    terminal_id: String,
    data: String,
    hidden: bool,
    pending_writes: &Arc<Mutex<HashMap<String, Vec<PendingTerminalWrite>>>>,
) {
    let mut pending = pending_writes.lock().unwrap();
    pending
        .entry(terminal_id)
        .or_default()
        .push(PendingTerminalWrite { data, hidden });
}

fn normalize_hidden_input_echo(data: &str) -> Option<String> {
    let normalized = data.trim_end_matches(['\r', '\n']).to_string();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn remember_hidden_input_echo(hidden_input_echoes: &Arc<Mutex<Vec<String>>>, data: &str) {
    if let Some(echo) = normalize_hidden_input_echo(data) {
        hidden_input_echoes.lock().unwrap().push(echo);
    }
}

fn strip_hidden_input_echoes(input: &str, hidden_input_echoes: &Arc<Mutex<Vec<String>>>) -> String {
    let mut cleaned = String::new();

    for segment in input.split_inclusive('\n') {
        let plain = strip_ansi_escapes(segment);
        let mut echoes = hidden_input_echoes.lock().unwrap();
        if let Some(index) = echoes.iter().position(|echo| plain.contains(echo)) {
            echoes.remove(index);
        } else {
            cleaned.push_str(segment);
        }
    }

    if !input.ends_with('\n') {
        let consumed = input.split_inclusive('\n').map(str::len).sum::<usize>();
        if consumed < input.len() {
            let segment = &input[consumed..];
            let plain = strip_ansi_escapes(segment);
            let mut echoes = hidden_input_echoes.lock().unwrap();
            if let Some(index) = echoes.iter().position(|echo| plain.contains(echo)) {
                echoes.remove(index);
            } else {
                cleaned.push_str(segment);
            }
        }
    }

    cleaned
}

fn terminate_pty_state(mut pty: PtyState) {
    #[cfg(unix)]
    if let Some(pid) = pty.child.process_id() {
        // PTY children start their own session/process group via setsid().
        // Signaling the process group before reaping ensures background
        // helpers that inherited the slave fd are also terminated so the
        // master reader thread unblocks and cannot leak.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    let _ = pty.child.kill();
    let _ = pty.child.wait();
}

/// Removes and terminates a login PTY, dropping its master/writer handles and
/// killing the child process group so the reader thread unblocks cleanly.
pub(crate) fn close_login_terminal(manager: &TerminalManager, id: &str) {
    if let Some(pty) = take_terminal_state(id, &manager.ptys) {
        terminate_pty_state(pty);
    }
}

/// Returns the byte length of the prefix of `bytes` excluding any incomplete
/// trailing multi-byte UTF-8 sequence.
fn utf8_complete_prefix_len(bytes: &[u8]) -> usize {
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

fn workspace_default_cwd(state: &tauri::State<'_, crate::AppState>) -> Option<String> {
    let ws = state.workspace.lock().unwrap();
    ws.workspace
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
}

fn shell_command_builder(command: &str) -> CommandBuilder {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "bash".to_string());
    let shell_name = std::path::Path::new(&shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh");

    let mut cmd = CommandBuilder::new(&shell);
    if shell_name == "bash" || shell_name == "zsh" {
        cmd.arg("-l");
    }
    cmd.arg("-c");
    cmd.arg(command);
    cmd
}

fn run_command_builder(
    command: &str,
    program: Option<String>,
    args: Vec<String>,
    shell: Option<bool>,
) -> Result<CommandBuilder, String> {
    let use_shell = shell.unwrap_or(program.is_none());
    if use_shell {
        return Ok(shell_command_builder(command));
    }

    let Some(program) = program else {
        return Err("non-shell command requires a program".to_string());
    };

    let mut cmd = CommandBuilder::new(&program);
    for arg in &args {
        cmd.arg(arg);
    }
    Ok(cmd)
}

fn strip_ansi_escapes(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            result.push(ch);
            continue;
        }

        match chars.next() {
            Some('[') => {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                let mut prev_was_esc = false;
                for next in chars.by_ref() {
                    if next == '\u{7}' || (prev_was_esc && next == '\\') {
                        break;
                    }
                    prev_was_esc = next == '\u{1b}';
                }
            }
            Some(_) | None => {}
        }
    }

    result
}

fn collect_sentinel_tokens(input: &str, marker: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cursor = input;

    while let Some(start) = cursor.find(marker) {
        let rest = &cursor[start + marker.len()..];
        let Some(end) = rest.find(SENTINEL_END) else {
            break;
        };
        tokens.push(rest[..end].to_string());
        cursor = &rest[end + SENTINEL_END.len()..];
    }

    tokens
}

fn process_terminal_segment(
    segment: &str,
    strip_wrapper_fragments: bool,
    result: &mut SentinelStripResult,
) {
    let plain = strip_ansi_escapes(segment);

    result
        .started
        .extend(collect_sentinel_tokens(&plain, SENTINEL_START));
    for raw_exit in collect_sentinel_tokens(&plain, SENTINEL_EXIT) {
        if let Some((call_id, exit_code)) = raw_exit.rsplit_once(':') {
            if let Ok(code) = exit_code.parse::<i32>() {
                result.exited.push((call_id.to_string(), code));
            }
        }
    }

    let should_strip = plain.contains("##BLADE_CMD_")
        || (strip_wrapper_fragments
            && (has_recent_sentinel_echo_prefix(plain.trim_start())
                || has_recent_sentinel_echo_prefix_fragment(&plain)));
    if !should_strip {
        result.cleaned.push_str(segment);
    }
}

fn strip_blade_sentinels_with_mode(
    input: &str,
    strip_wrapper_fragments: bool,
) -> SentinelStripResult {
    let mut result = SentinelStripResult::default();

    for segment in input.split_inclusive('\n') {
        process_terminal_segment(segment, strip_wrapper_fragments, &mut result);
    }

    if !input.ends_with('\n') {
        let consumed = input.split_inclusive('\n').map(str::len).sum::<usize>();
        if consumed < input.len() {
            process_terminal_segment(&input[consumed..], strip_wrapper_fragments, &mut result);
        }
    }
    result
}

#[cfg(test)]
fn strip_blade_sentinels(input: &str) -> SentinelStripResult {
    strip_blade_sentinels_with_mode(input, false)
}

fn take_active_command_exit(
    active_cmd: &mut Option<String>,
    cmd_output_buffer: &mut String,
    exit_code: i32,
) -> Option<(String, i32, String)> {
    active_cmd.take().map(|call_id| {
        let output = std::mem::take(cmd_output_buffer);
        (call_id, exit_code, output)
    })
}

// Commands to be exposed to Tauri

pub fn create_terminal<R: Runtime>(
    id: String,
    cwd: Option<String>,
    command: Option<String>,
    owner: Option<crate::blade_protocol::TerminalOwner>,
    app_handle: tauri::AppHandle<R>,
    state: tauri::State<'_, TerminalManager>,
) -> Result<(), String> {
    if let Some(existing) = take_terminal_state(&id, &state.ptys) {
        terminate_pty_state(existing);
    }

    let pty_system = NativePtySystem::default();

    // Configure the PTY
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;

    // Determine shell and command mode
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "bash".to_string());
    let shell_name = std::path::Path::new(&shell)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("sh");

    let (mut cmd, is_interactive) = if let Some(cmd_str) = command {
        let mut builder = CommandBuilder::new(shell.clone());
        builder.arg("-c");
        builder.arg(cmd_str);
        (builder, false)
    } else {
        (CommandBuilder::new(shell.clone()), true)
    };

    // Set working directory if provided
    if let Some(path) = cwd {
        cmd.cwd(path);
    }

    configure_terminal_environment(&mut cmd);

    // Ensure shells emit OSC 7 working-directory updates so the UI can track cwd changes.
    if is_interactive {
        if shell_name == "bash" {
            let osc7_cmd = "printf '\\e]7;file://localhost%s\\e\\\\' \"$PWD\"";
            let prompt_command = std::env::var("PROMPT_COMMAND").ok();
            let combined = if let Some(existing) = prompt_command {
                if existing.trim().is_empty() {
                    osc7_cmd.to_string()
                } else {
                    format!("{existing};{osc7_cmd}")
                }
            } else {
                osc7_cmd.to_string()
            };
            cmd.env("PROMPT_COMMAND", combined);
        } else if shell_name == "zsh" {
            if let Some((zdotdir, orig_zdotdir)) = ensure_zsh_zdotdir() {
                if let Some(orig) = orig_zdotdir {
                    cmd.env("ZBLADE_ORIG_ZDOTDIR", orig);
                } else {
                    cmd.env_remove("ZBLADE_ORIG_ZDOTDIR");
                }
                cmd.env("ZDOTDIR", zdotdir);
            }
        }
    }

    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let hidden_input_echoes = Arc::new(Mutex::new(Vec::new()));
    let expecting_sentinel_wrapper = Arc::new(AtomicBool::new(false));

    for pending_data in take_pending_writes(&id, &state.pending_writes) {
        if pending_data.data.contains("##BLADE_CMD_") {
            expecting_sentinel_wrapper.store(true, Ordering::Release);
        }
        if pending_data.hidden {
            remember_hidden_input_echo(&hidden_input_echoes, &pending_data.data);
        }
        writer
            .write_all(pending_data.data.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())?;

    // Store state
    let seq_counter = Arc::new(Mutex::new(0u64));
    let owner = owner.unwrap_or(crate::blade_protocol::TerminalOwner::User);
    {
        let mut ptys = state.ptys.lock().unwrap();
        ptys.insert(
            id.clone(),
            PtyState {
                writer,
                master: pair.master,
                child,
                seq: seq_counter.clone(),
                owner: owner.clone(),
                hidden_input_echoes: hidden_input_echoes.clone(),
                expecting_sentinel_wrapper: expecting_sentinel_wrapper.clone(),
            },
        );
    }

    // v1.1: Emit TerminalSpawned event
    blade_event_scheduler::emit_blade_event(
        &app_handle,
        None,
        crate::blade_protocol::BladeEvent::Terminal(
            crate::blade_protocol::TerminalEvent::Spawned {
                id: id.clone(),
                owner: owner.clone(),
            },
        ),
    );

    // Spawn a thread to read output and emit to frontend
    let id_clone = id.clone();
    let app_handle_clone = app_handle.clone();
    let ptys_arc = state.ptys.clone();

    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        let mut utf8 = Utf8StreamDecoder::default();
        let mut pending_osc = String::new();
        let mut line_buffer = String::new();
        // Track active command: accumulate output between start/exit sentinels
        let mut active_cmd: Option<String> = None; // call_id of active command
        let mut cmd_output_buffer = String::new();

        let process_chunk = |processable: &str,
                             app: &tauri::AppHandle<R>,
                             id: &str,
                             seq: &Arc<Mutex<u64>>,
                             active_cmd: &mut Option<String>,
                             cmd_output_buffer: &mut String| {
            let processable = strip_hidden_input_echoes(processable, &hidden_input_echoes);
            if processable.is_empty() {
                return;
            }

            let strip_wrapper_fragments = expecting_sentinel_wrapper.load(Ordering::Acquire);
            let sentinel_result =
                strip_blade_sentinels_with_mode(&processable, strip_wrapper_fragments);

            // Order matters! Within a single chunk the start sentinel appears
            // before the command output which appears before the exit sentinel.
            //
            // 1. Process STARTED sentinels first → sets active_cmd so output
            //    accumulation works for output in this same chunk.
            for call_id in &sentinel_result.started {
                expecting_sentinel_wrapper.store(false, Ordering::Release);
                *active_cmd = Some(call_id.clone());
                cmd_output_buffer.clear();
                let _ = app.emit(
                    "blade-cmd-started",
                    BladeCmdStarted {
                        terminal_id: id.to_string(),
                        call_id: call_id.clone(),
                    },
                );
            }

            // 2. Emit cleaned output for terminal display AND accumulate for
            //    the active command (active_cmd is now set if start was in this chunk).
            if !sentinel_result.cleaned.is_empty() {
                if active_cmd.is_some() {
                    cmd_output_buffer.push_str(&sentinel_result.cleaned);
                }
                let _ = seq;
                emit_terminal_output(app, id, sentinel_result.cleaned);
            }

            // 3. Process EXITED sentinels last → takes the accumulated output.
            for (call_id, exit_code) in &sentinel_result.exited {
                expecting_sentinel_wrapper.store(false, Ordering::Release);
                // Flush queued PTY output so the frontend sees trailing output
                // before receiving the direct blade-cmd-exited event.
                crate::blade_event_scheduler::flush_now();
                let output = std::mem::take(cmd_output_buffer);
                if active_cmd.as_deref() == Some(call_id.as_str()) {
                    *active_cmd = None;
                }
                let _ = app.emit(
                    "blade-cmd-exited",
                    BladeCmdExited {
                        terminal_id: id.to_string(),
                        call_id: call_id.clone(),
                        exit_code: *exit_code,
                        output,
                    },
                );
            }
        };

        loop {
            match reader.read(&mut buffer) {
                Ok(n) if n > 0 => {
                    let Some(raw_output) = utf8.push(&buffer[..n]) else {
                        continue;
                    };

                    // Extract OSC 7 cwd updates
                    let combined = if pending_osc.is_empty() {
                        raw_output.clone()
                    } else {
                        let mut merged = std::mem::take(&mut pending_osc);
                        merged.push_str(&raw_output);
                        merged
                    };
                    let (cwd_updates, new_pending) = extract_osc7_paths(&combined);
                    pending_osc = new_pending;
                    for cwd in cwd_updates {
                        let _ = app_handle_clone.emit(
                            event_names::TERMINAL_CWD_CHANGED,
                            TerminalCwdChangedPayload {
                                id: id_clone.clone(),
                                cwd,
                            },
                        );
                    }

                    // Buffer lines for sentinel detection
                    line_buffer.push_str(&raw_output);

                    if let Some(last_newline) = line_buffer.rfind('\n') {
                        let processable = line_buffer[..=last_newline].to_string();
                        line_buffer = line_buffer[last_newline + 1..].to_string();
                        process_chunk(
                            &processable,
                            &app_handle_clone,
                            &id_clone,
                            &seq_counter,
                            &mut active_cmd,
                            &mut cmd_output_buffer,
                        );
                    }

                    // Flush partial line buffer if it cannot contain a sentinel.
                    // Wrapper-prefix buffering (e.g. `( echo '`) is ONLY enabled
                    // when a `##BLADE_CMD_` wrapper was explicitly sent to this
                    // terminal, so ordinary `echo`/`printf` typing, pastes, and
                    // command output never stall or get dropped.
                    if !line_buffer.is_empty() {
                        let plain = strip_ansi_escapes(&line_buffer);
                        let trimmed = plain.trim_start();
                        let trimmed_non_ws = plain.trim();
                        let looks_like_sentinel_echo_prefix =
                            expecting_sentinel_wrapper.load(Ordering::Acquire)
                                && (has_recent_sentinel_echo_prefix(trimmed)
                                    || has_recent_sentinel_echo_prefix(&plain)
                                    || has_recent_sentinel_echo_prefix_fragment(trimmed)
                                    || has_recent_sentinel_echo_prefix_fragment(&plain));

                        let could_be_sentinel_prefix = !trimmed_non_ws.is_empty()
                            && "##BLADE_CMD_".starts_with(trimmed_non_ws);

                        let tail: String = plain
                            .chars()
                            .rev()
                            .take(12)
                            .collect::<Vec<char>>()
                            .into_iter()
                            .rev()
                            .collect();
                        let tail_trimmed = tail.trim_start();
                        let could_be_sentinel_tail =
                            !tail_trimmed.is_empty() && "##BLADE_CMD_".starts_with(tail_trimmed);

                        let could_be_sentinel = plain.contains("##BLADE_CMD_")
                            || plain.contains("BLADE_CMD_")
                            || could_be_sentinel_prefix
                            || could_be_sentinel_tail
                            || looks_like_sentinel_echo_prefix;

                        let force_flush_limit = if could_be_sentinel { 256 * 1024 } else { 8192 };

                        if !could_be_sentinel || line_buffer.len() > force_flush_limit {
                            let flushed = std::mem::take(&mut line_buffer);
                            process_chunk(
                                &flushed,
                                &app_handle_clone,
                                &id_clone,
                                &seq_counter,
                                &mut active_cmd,
                                &mut cmd_output_buffer,
                            );
                        }
                    }
                }
                Ok(_) | Err(_) => {
                    if let Some(tail) = utf8.finish() {
                        line_buffer.push_str(&tail);
                    }
                    if !line_buffer.is_empty() {
                        let flushed = std::mem::take(&mut line_buffer);
                        process_chunk(
                            &flushed,
                            &app_handle_clone,
                            &id_clone,
                            &seq_counter,
                            &mut active_cmd,
                            &mut cmd_output_buffer,
                        );
                    }
                    break;
                }
            }
        }

        // Remove PTY entry and drop the ptys lock BEFORE blocking on child.wait()
        // so other terminals' writes/resizes/kills can never stall.
        let pty = take_terminal_state(&id_clone, &ptys_arc);
        let exit_code = if let Some(mut pty) = pty {
            match pty.child.wait() {
                Ok(status) => status.exit_code() as i32,
                Err(_) => 1,
            }
        } else {
            0
        };

        if let Some((call_id, exit_code, output)) =
            take_active_command_exit(&mut active_cmd, &mut cmd_output_buffer, exit_code)
        {
            crate::blade_event_scheduler::flush_now();
            let _ = app_handle_clone.emit(
                "blade-cmd-exited",
                BladeCmdExited {
                    terminal_id: id_clone.clone(),
                    call_id,
                    exit_code,
                    output,
                },
            );
        }

        emit_terminal_exit(&app_handle_clone, id_clone, exit_code);

        // Refresh explorer to show changes from command
        blade_event_scheduler::queue_refresh_explorer(&app_handle_clone);
    });

    Ok(())
}

const SENTINEL_START: &str = "##BLADE_CMD_START:";
const SENTINEL_EXIT: &str = "##BLADE_CMD_EXIT:";
const SENTINEL_END: &str = "##";
const MIN_SENTINEL_ECHO_FRAGMENT_LEN: usize = 4;
const SENTINEL_ECHO_PREFIX_PATTERNS: [&str; 8] = [
    "( echo '",
    "(echo '",
    "echo '",
    "( printf '",
    "(printf '",
    "printf '",
    " echo '",
    " printf '",
];
const RUN_COMMAND_WRAPPER_PREFIXES: [&str; 4] = [
    "printf '\\n",
    "( printf '\\n",
    "printf '\\\\n",
    "( printf '\\\\n",
];

fn has_recent_sentinel_echo_prefix(input: &str) -> bool {
    SENTINEL_ECHO_PREFIX_PATTERNS
        .iter()
        .chain(RUN_COMMAND_WRAPPER_PREFIXES.iter())
        .any(|pattern| {
            input
                .rfind(pattern)
                .map(|idx| input[idx..].chars().count() <= 128)
                .unwrap_or(false)
        })
}

fn has_recent_sentinel_echo_prefix_fragment(input: &str) -> bool {
    let recent: String = input
        .chars()
        .rev()
        .take(128)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();

    let recent_trimmed = recent.trim_start();
    if recent_trimmed.is_empty() {
        return false;
    }

    SENTINEL_ECHO_PREFIX_PATTERNS
        .iter()
        .chain(RUN_COMMAND_WRAPPER_PREFIXES.iter())
        .any(|pattern| {
            let pattern = pattern.trim_start();
            let recent_len = recent_trimmed.chars().count();
            let pattern_len = pattern.chars().count();

            if recent_len < MIN_SENTINEL_ECHO_FRAGMENT_LEN
                || pattern_len < MIN_SENTINEL_ECHO_FRAGMENT_LEN
            {
                return false;
            }

            (MIN_SENTINEL_ECHO_FRAGMENT_LEN..=pattern_len.min(recent_len)).any(|suffix_len| {
                let suffix: String = recent_trimmed
                    .chars()
                    .rev()
                    .take(suffix_len)
                    .collect::<Vec<char>>()
                    .into_iter()
                    .rev()
                    .collect();
                !suffix.trim().is_empty() && pattern.starts_with(&suffix)
            })
        })
}

fn private_zsh_shim_dir() -> Option<std::path::PathBuf> {
    let base = directories::ProjectDirs::from("com", "zaguan", "zblade")
        .map(|dirs| dirs.cache_dir().join("zsh-zdotdir"))
        .unwrap_or_else(|| {
            crate::config::default_global_config_dir()
                .join("cache")
                .join("zsh-zdotdir")
        });

    if let Ok(meta) = std::fs::symlink_metadata(&base) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            eprintln!(
                "[TERMINAL] Refusing to use unsafe zsh shim path: {}",
                base.display()
            );
            return None;
        }
    } else if std::fs::create_dir_all(&base).is_err() {
        return None;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700));
    }

    std::fs::canonicalize(&base).ok().or(Some(base))
}

fn write_private_shim_file(path: &std::path::Path, content: &str) -> bool {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return false;
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let Ok(mut file) = opts.open(path) else {
        return false;
    };
    use std::io::Write;
    if file.write_all(content.as_bytes()).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    true
}

/// Prepare a private per-user ZDOTDIR shim that forwards the user's real zsh
/// startup files via `ZBLADE_ORIG_ZDOTDIR` (never interpolating env vars into
/// shell code) and restores `ZDOTDIR` before user scripts execute.
fn ensure_zsh_zdotdir() -> Option<(String, Option<String>)> {
    let base_dir = private_zsh_shim_dir()?;
    let base_dir_str = base_dir.to_string_lossy().to_string();

    // Ignore an inherited ZDOTDIR if it already points at our own shim directory
    // so nested shells can never infinitely recurse.
    let orig_zdotdir = std::env::var("ZDOTDIR").ok().filter(|dir| {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return false;
        }
        let candidate =
            std::fs::canonicalize(trimmed).unwrap_or_else(|_| std::path::PathBuf::from(trimmed));
        candidate != base_dir
    });

    const ZSHENV_SHIM: &str = r#"__zblade_shim="${ZDOTDIR}"
__zblade_orig="${ZBLADE_ORIG_ZDOTDIR:-$HOME}"
if [ -n "${ZBLADE_ORIG_ZDOTDIR:-}" ]; then
  export ZDOTDIR="${ZBLADE_ORIG_ZDOTDIR}"
else
  unset ZDOTDIR
fi
if [ -n "${__zblade_orig}" ] && [ "${__zblade_orig}" != "${__zblade_shim}" ] && [ -f "${__zblade_orig}/.zshenv" ]; then
  source "${__zblade_orig}/.zshenv"
fi
export ZDOTDIR="${__zblade_shim}"
"#;

    const ZPROFILE_SHIM: &str = r#"__zblade_shim="${ZDOTDIR}"
__zblade_orig="${ZBLADE_ORIG_ZDOTDIR:-$HOME}"
if [ -n "${ZBLADE_ORIG_ZDOTDIR:-}" ]; then
  export ZDOTDIR="${ZBLADE_ORIG_ZDOTDIR}"
else
  unset ZDOTDIR
fi
if [ -n "${__zblade_orig}" ] && [ "${__zblade_orig}" != "${__zblade_shim}" ] && [ -f "${__zblade_orig}/.zprofile" ]; then
  source "${__zblade_orig}/.zprofile"
fi
export ZDOTDIR="${__zblade_shim}"
"#;

    const ZSHRC_SHIM: &str = r#"__zblade_shim="${ZDOTDIR}"
__zblade_orig="${ZBLADE_ORIG_ZDOTDIR:-$HOME}"
if [ -n "${ZBLADE_ORIG_ZDOTDIR:-}" ]; then
  export ZDOTDIR="${ZBLADE_ORIG_ZDOTDIR}"
else
  unset ZDOTDIR
fi
if [ -n "${__zblade_orig}" ] && [ "${__zblade_orig}" != "${__zblade_shim}" ] && [ -f "${__zblade_orig}/.zshrc" ]; then
  source "${__zblade_orig}/.zshrc"
fi
unset __zblade_shim __zblade_orig ZBLADE_ORIG_ZDOTDIR
function __zblade_osc7() { printf '\e]7;file://localhost%s\e\\' "$PWD"; }
autoload -U add-zsh-hook
add-zsh-hook precmd __zblade_osc7
"#;

    const ZLOGIN_SHIM: &str = r#"__zblade_orig="${ZBLADE_ORIG_ZDOTDIR:-$HOME}"
if [ -n "${ZBLADE_ORIG_ZDOTDIR:-}" ]; then
  export ZDOTDIR="${ZBLADE_ORIG_ZDOTDIR}"
else
  unset ZDOTDIR
fi
if [ -n "${__zblade_orig}" ] && [ -f "${__zblade_orig}/.zlogin" ]; then
  source "${__zblade_orig}/.zlogin"
fi
unset __zblade_orig ZBLADE_ORIG_ZDOTDIR
"#;

    if !write_private_shim_file(&base_dir.join(".zshenv"), ZSHENV_SHIM)
        || !write_private_shim_file(&base_dir.join(".zprofile"), ZPROFILE_SHIM)
        || !write_private_shim_file(&base_dir.join(".zshrc"), ZSHRC_SHIM)
        || !write_private_shim_file(&base_dir.join(".zlogin"), ZLOGIN_SHIM)
    {
        return None;
    }

    Some((base_dir_str, orig_zdotdir))
}

fn extract_osc7_paths(input: &str) -> (Vec<String>, String) {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut paths = Vec::new();
    let mut pending = String::new();

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 >= bytes.len() {
                pending = input[i..].to_string();
                break;
            }
            if bytes[i + 1] == b']' {
                if i + 3 >= bytes.len() {
                    pending = input[i..].to_string();
                    break;
                }
                if bytes[i + 2] == b'7' && bytes[i + 3] == b';' {
                    let start = i + 4;
                    let mut j = start;
                    let mut terminator_len = None;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            terminator_len = Some((j, 1));
                            break;
                        }
                        if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            terminator_len = Some((j, 2));
                            break;
                        }
                        j += 1;
                    }

                    if let Some((end, term_len)) = terminator_len {
                        let raw = &input[start..end];
                        if let Some(path) = parse_osc7_path(raw) {
                            paths.push(path);
                        }
                        i = end + term_len;
                        continue;
                    } else {
                        pending = input[i..].to_string();
                        break;
                    }
                }
            }
        }
        i += 1;
    }

    (paths, pending)
}

fn parse_osc7_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix("file://")?;
    let path_start = rest.find('/').unwrap_or(0);
    let path = &rest[path_start..];
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        has_recent_sentinel_echo_prefix, has_recent_sentinel_echo_prefix_fragment,
        strip_blade_sentinels, take_active_command_exit,
    };

    #[test]
    fn detects_recent_wrapper_echo_even_with_long_prompt_prefix() {
        let prompt = "stig@spurven:~/dev/ai/zaguan/zblade.dev^main ±                                   26-03-19 - 20:40:23 % ";
        let input = format!("{prompt}( echo '");
        assert!(has_recent_sentinel_echo_prefix(&input));
    }

    #[test]
    fn strips_full_echoed_wrapper_line_with_sentinel() {
        let line = "stig@spurven % ( echo '##BLADE_CMD_START:call-1##'; __blade_ec=0 )\n";
        let result = strip_blade_sentinels(line);
        assert_eq!(result.cleaned, "");
        assert_eq!(result.started, vec!["call-1".to_string()]);
        assert!(result.exited.is_empty());
    }

    #[test]
    fn strips_ansi_sequences_before_parsing_sentinels() {
        let line = "\u{1b}[32m##BLADE_CMD_EXIT:call-1:42##\u{1b}[0m\n";
        let result = strip_blade_sentinels(line);
        assert_eq!(result.cleaned, "");
        assert_eq!(result.exited, vec![("call-1".to_string(), 42)]);
    }

    #[test]
    fn preserves_normal_output() {
        let line = "hello from the terminal\n";
        let result = strip_blade_sentinels(line);
        assert_eq!(result.cleaned, line);
        assert!(result.started.is_empty());
        assert!(result.exited.is_empty());
    }

    #[test]
    fn take_active_command_exit_returns_buffered_output() {
        let mut active_cmd = Some("call-1".to_string());
        let mut output = "done\n1.1.10\n".to_string();

        let exited = take_active_command_exit(&mut active_cmd, &mut output, 0)
            .expect("expected active command exit");
        assert_eq!(exited.0, "call-1");
        assert_eq!(exited.1, 0);
        assert_eq!(exited.2, "done\n1.1.10\n");
        assert!(active_cmd.is_none());
        assert!(output.is_empty());
    }

    #[test]
    fn take_active_command_exit_is_none_without_active_command() {
        let mut active_cmd = None;
        let mut output = "ignored".to_string();

        assert!(take_active_command_exit(&mut active_cmd, &mut output, 1).is_none());
        assert_eq!(output, "ignored");
    }

    #[test]
    fn detects_partial_wrapper_echo_prefix() {
        assert!(has_recent_sentinel_echo_prefix_fragment("( echo '"));
        assert!(has_recent_sentinel_echo_prefix_fragment("prompt % ( ec"));
        assert!(has_recent_sentinel_echo_prefix_fragment("printf '\\n"));
        assert!(has_recent_sentinel_echo_prefix_fragment(
            "prompt % printf '\\n"
        ));
    }

    #[test]
    fn does_not_treat_normal_interactive_prompts_as_wrapper_fragments() {
        assert!(!has_recent_sentinel_echo_prefix_fragment(
            "cp: overwrite '/tmp/example.txt'? "
        ));
        assert!(!has_recent_sentinel_echo_prefix_fragment(
            "docs/TOOL_CALLS.md "
        ));
    }

    #[test]
    fn strips_wrapper_echo_fragment_only_when_wrapper_is_pending() {
        let normal = strip_blade_sentinels("echo 'hello world'\nprintf 'ok'\n");
        assert_eq!(normal.cleaned, "echo 'hello world'\nprintf 'ok'\n");

        let fragment = super::strip_blade_sentinels_with_mode("( echo '", true);
        assert_eq!(fragment.cleaned, "");
        assert!(fragment.started.is_empty());
        assert!(fragment.exited.is_empty());
    }

    #[test]
    fn strips_printf_newline_wrapper_echo_fragment_when_wrapper_is_pending() {
        let normal = strip_blade_sentinels("printf '\\nhello\\n'\n");
        assert_eq!(normal.cleaned, "printf '\\nhello\\n'\n");

        let result = super::strip_blade_sentinels_with_mode("printf '\\n", true);
        assert_eq!(result.cleaned, "");
        assert!(result.started.is_empty());
        assert!(result.exited.is_empty());
    }
}

// Execute a command in a terminal (non-interactive, for AI command execution)
pub fn execute_command_in_terminal<R: Runtime>(
    id: String,
    command: String,
    cwd: Option<String>,
    app_handle: tauri::AppHandle<R>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    let pty_system = NativePtySystem::default();

    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;

    // Determine shell from environment or default to bash
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "bash".to_string());
    let shell_name = std::path::Path::new(&shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sh");

    // Execute using the user's actual shell to ensure paths/environments are loaded.
    let mut cmd = CommandBuilder::new(&shell);

    // For bash/zsh, we want to source the profile before running the command to ensure
    // things like nvm, pyenv, cargo paths are available, just like a real interactive shell.
    if shell_name == "bash" || shell_name == "zsh" {
        cmd.arg("-l"); // Make it a login shell to source profiles
    }

    cmd.arg("-c");
    cmd.arg(&command);

    // Use provided cwd, or fall back to workspace path
    let working_dir = cwd.or_else(|| workspace_default_cwd(&state));

    if let Some(path) = working_dir {
        cmd.cwd(path);
    }

    configure_terminal_environment(&mut cmd);

    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let child_killer = child.clone_killer();
    let child_pid = child.process_id();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let _master = pair.master;

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_flag_clone = cancel_flag.clone();
    let cmd_handle = ExecutingCommandHandle::new(cancel_flag, child_killer, child_pid);

    // Store active command handle so stop_generation / cancel actively kills the child
    {
        let mut executing = state.executing_commands.lock().unwrap();
        executing.insert(id.clone(), cmd_handle.clone());
    }

    let id_clone = id.clone();
    let executing_commands = state.executing_commands.clone();
    thread::spawn(move || {
        let _master = _master;
        let mut buffer = [0u8; 4096];
        let mut utf8 = Utf8StreamDecoder::default();
        loop {
            if cancel_flag_clone.load(Ordering::Acquire) {
                break;
            }

            match reader.read(&mut buffer) {
                Ok(n) if n > 0 => {
                    if let Some(output) = utf8.push(&buffer[..n]) {
                        emit_terminal_output(&app_handle, &id_clone, output);
                    }
                }
                Ok(_) | Err(_) => break,
            }
        }
        if let Some(tail) = utf8.finish() {
            emit_terminal_output(&app_handle, &id_clone, tail);
        }

        let cancelled = cancel_flag_clone.load(Ordering::Acquire);
        if cancelled {
            eprintln!("[EXEC] Command {} cancelled, killing process", id_clone);
            cmd_handle.cancel();
        }
        cmd_handle.disarm();

        let exit_code = if cancelled {
            let _ = child.wait();
            130
        } else {
            match child.wait() {
                Ok(status) => status.exit_code() as i32,
                Err(_) => 1,
            }
        };

        emit_terminal_exit(&app_handle, id_clone.clone(), exit_code);
        if !cancelled {
            blade_event_scheduler::queue_refresh_explorer(&app_handle);
        }

        let mut executing = executing_commands.lock().unwrap();
        executing.remove(&id_clone);
    });

    Ok(())
}

fn write_to_terminal_maps(
    ptys: &Arc<Mutex<HashMap<String, PtyState>>>,
    external_writers: &Arc<Mutex<HashMap<String, Box<dyn Write + Send>>>>,
    pending_writes: &Arc<Mutex<HashMap<String, Vec<PendingTerminalWrite>>>>,
    id: String,
    data: String,
    hidden: bool,
) -> Result<(), String> {
    let mut ptys = ptys.lock().map_err(|e| e.to_string())?;
    let Some(pty) = ptys.get_mut(&id) else {
        drop(ptys);
        let mut external_writers = external_writers.lock().map_err(|e| e.to_string())?;
        if let Some(writer) = external_writers.get_mut(&id) {
            writer
                .write_all(data.as_bytes())
                .map_err(|e| e.to_string())?;
            return writer.flush().map_err(|e| e.to_string());
        }
        drop(external_writers);
        queue_pending_write(id, data, hidden, pending_writes);
        return Ok(());
    };
    if data.contains("##BLADE_CMD_") {
        pty.expecting_sentinel_wrapper.store(true, Ordering::Release);
    }
    if hidden {
        remember_hidden_input_echo(&pty.hidden_input_echoes, &data);
    }
    pty.writer
        .write_all(data.as_bytes())
        .map_err(|e| e.to_string())?;
    pty.writer.flush().map_err(|e| e.to_string())
}

fn resize_terminal_map(
    ptys: &Arc<Mutex<HashMap<String, PtyState>>>,
    id: &str,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    let mut ptys = ptys.lock().map_err(|e| e.to_string())?;
    let pty = ptys
        .get_mut(id)
        .ok_or_else(|| format!("terminal not found: {id}"))?;
    pty.master
        .resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())
}

fn kill_terminal_maps(
    ptys: &Arc<Mutex<HashMap<String, PtyState>>>,
    external_killers: &Arc<Mutex<HashMap<String, Box<dyn ChildKiller + Send + Sync>>>>,
    external_writers: &Arc<Mutex<HashMap<String, Box<dyn Write + Send>>>>,
    pending_writes: &Arc<Mutex<HashMap<String, Vec<PendingTerminalWrite>>>>,
    id: &str,
) -> Result<(), String> {
    blade_event_scheduler::reset_terminal_stream(id);
    pending_writes
        .lock()
        .map_err(|e| e.to_string())?
        .remove(id);
    if let Some(mut killer) = external_killers
        .lock()
        .map_err(|e| e.to_string())?
        .remove(id)
    {
        external_writers
            .lock()
            .map_err(|e| e.to_string())?
            .remove(id);
        return killer.kill().map_err(|e| e.to_string());
    }
    let pty = ptys
        .lock()
        .map_err(|e| e.to_string())?
        .remove(id)
        .ok_or_else(|| format!("terminal not found: {id}"))?;
    terminate_pty_state(pty);
    Ok(())
}

pub fn write_to_terminal(
    id: String,
    data: String,
    hidden: bool,
    state: tauri::State<'_, TerminalManager>,
) -> Result<(), String> {
    state.write_input(id, data, hidden)
}

pub fn resize_terminal(
    id: String,
    rows: u16,
    cols: u16,
    state: tauri::State<'_, TerminalManager>,
) -> Result<(), String> {
    state.resize_pty(id, rows, cols)
}

pub fn kill_terminal(id: String, state: tauri::State<'_, TerminalManager>) -> Result<(), String> {
    state.kill_pty(id)
}

/// Runs an ACP agent's terminal sign-in in a PTY the terminal view shows as
/// `id`: the agent's own program with exactly the environment given, after a
/// line naming the command. Resolves with whether it exited successfully once
/// it ends, killed or not.
#[allow(clippy::too_many_arguments)]
pub fn spawn_login_terminal<R: Runtime>(
    app: &tauri::AppHandle<R>,
    manager: &TerminalManager,
    id: String,
    executable: &std::path::Path,
    args: &[String],
    cwd: &std::path::Path,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    display: String,
) -> Result<tokio::sync::oneshot::Receiver<bool>, String> {
    let pair = NativePtySystem::default()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;
    let mut cmd = CommandBuilder::new(executable);
    cmd.args(args);
    cmd.cwd(cwd);
    cmd.env_clear();
    for (key, value) in env {
        cmd.env(key, value);
    }
    let has_term = env.iter().any(|(key, _)| {
        #[cfg(windows)]
        {
            key.to_str().is_some_and(|k| k.eq_ignore_ascii_case("TERM"))
        }
        #[cfg(not(windows))]
        {
            key == "TERM"
        }
    });
    if !has_term {
        cmd.env("TERM", "xterm-256color");
    }
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let previous = manager.ptys.lock().map_err(|e| e.to_string())?.insert(
        id.clone(),
        PtyState {
            writer,
            master: pair.master,
            child,
            seq: Arc::new(Mutex::new(0)),
            owner: crate::blade_protocol::TerminalOwner::User,
            hidden_input_echoes: Arc::default(),
            expecting_sentinel_wrapper: Arc::new(AtomicBool::new(false)),
        },
    );
    if let Some(previous) = previous {
        terminate_pty_state(previous);
    }
    emit_terminal_output(app, &id, display);
    let (done, exited) = tokio::sync::oneshot::channel();
    let app = app.clone();
    let ptys = manager.ptys.clone();
    thread::spawn(move || {
        let mut utf8 = Utf8StreamDecoder::default();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            if let Some(chunk) = utf8.push(&buffer[..read]) {
                emit_terminal_output(&app, &id, chunk);
            }
        }
        if let Some(tail) = utf8.finish() {
            emit_terminal_output(&app, &id, tail);
        }
        let code = take_terminal_state(&id, &ptys)
            .and_then(|mut pty| pty.child.wait().ok())
            .map(|status| {
                if status.success() {
                    0
                } else {
                    status.exit_code().max(1) as i32
                }
            })
            .unwrap_or(1);
        emit_terminal_exit(&app, id, code);
        let _ = done.send(code == 0);
    });
    Ok(exited)
}

#[tauri::command]
pub async fn execute_native_command(
    call_id: String,
    program: String,
    args: Vec<String>,
    cwd: Option<String>,
    app_handle: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    let working_dir = cwd.or_else(|| workspace_default_cwd(&state));
    let executing_commands = state.executing_commands.clone();
    tokio::task::spawn_blocking(move || {
        let pty_system = NativePtySystem::default();
        let pair = pty_system
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;

        let mut cmd = CommandBuilder::new(&program);
        for arg in &args {
            cmd.arg(arg);
        }

        if let Some(path) = working_dir {
            cmd.cwd(path);
        }
        configure_terminal_environment(&mut cmd);

        let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        let child_killer = child.clone_killer();
        let child_pid = child.process_id();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let _master = pair.master;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_flag_clone = cancel_flag.clone();
        let cmd_handle = ExecutingCommandHandle::new(cancel_flag, child_killer, child_pid);
        {
            let mut executing = executing_commands.lock().map_err(|e| e.to_string())?;
            executing.insert(call_id.clone(), cmd_handle.clone());
        }

        let id_clone = call_id.clone();
        thread::spawn(move || {
            let _master = _master;
            let mut buffer = [0u8; 4096];
            let mut utf8 = Utf8StreamDecoder::default();

            loop {
                if cancel_flag_clone.load(Ordering::Acquire) {
                    break;
                }

                match reader.read(&mut buffer) {
                    Ok(n) if n > 0 => {
                        if let Some(output) = utf8.push(&buffer[..n]) {
                            emit_terminal_output(&app_handle, &id_clone, output);
                        }
                    }
                    Ok(_) | Err(_) => break,
                }
            }
            if let Some(tail) = utf8.finish() {
                emit_terminal_output(&app_handle, &id_clone, tail);
            }

            let cancelled = cancel_flag_clone.load(Ordering::Acquire);
            if cancelled {
                cmd_handle.cancel();
            }
            cmd_handle.disarm();

            let exit_code = if cancelled {
                let _ = child.wait();
                130
            } else {
                match child.wait() {
                    Ok(status) => status.exit_code() as i32,
                    Err(_) => 1,
                }
            };
            emit_terminal_exit(&app_handle, id_clone.clone(), exit_code);

            let mut executing = executing_commands.lock().unwrap();
            executing.remove(&id_clone);
        });

        Ok(())
    })
    .await
    .map_err(|e| format!("execute native command task failed: {}", e))?
}

#[tauri::command]
pub async fn execute_terminal_command(
    call_id: String,
    terminal_id: String,
    command: String,
    program: Option<String>,
    args: Vec<String>,
    shell: Option<bool>,
    cwd: Option<String>,
    blocking: bool,
    wait_ms_before_async: Option<u64>,
    app_handle: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    terminal_manager: tauri::State<'_, TerminalManager>,
) -> Result<(), String> {
    let working_dir = cwd.or_else(|| workspace_default_cwd(&state));
    let executing_commands = state.executing_commands.clone();
    let external_killers = terminal_manager.external_killers.clone();
    let external_writers = terminal_manager.external_writers.clone();
    let pending_writes = terminal_manager.pending_writes.clone();
    let bg_jobs = terminal_manager.bg_jobs.clone();

    tokio::task::spawn_blocking(move || {
        let pty_system = NativePtySystem::default();
        let pair = pty_system
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| e.to_string())?;

        let mut cmd = run_command_builder(&command, program, args, shell)?;
        if let Some(path) = working_dir {
            cmd.cwd(path);
        }
        configure_terminal_environment(&mut cmd);

        let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        let child_killer = child.clone_killer();
        let cancel_killer = child.clone_killer();
        let child_pid = child.process_id();
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let master = pair.master;
        drop(pair.slave);

        for pending_data in take_pending_writes(&terminal_id, &pending_writes) {
            writer
                .write_all(pending_data.data.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        writer.flush().map_err(|e| e.to_string())?;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cmd_handle = ExecutingCommandHandle::new(cancel_flag.clone(), cancel_killer, child_pid);
        {
            let mut executing = executing_commands.lock().map_err(|e| e.to_string())?;
            executing.insert(call_id.clone(), cmd_handle.clone());
        }
        {
            let mut killers = external_killers.lock().map_err(|e| e.to_string())?;
            killers.insert(terminal_id.clone(), child_killer);
        }
        {
            let mut writers = external_writers.lock().map_err(|e| e.to_string())?;
            writers.insert(terminal_id.clone(), writer);
        }

        thread::spawn(move || {
            let buffer_cap = if blocking {
                BLOCKING_OUTPUT_MAX_BYTES
            } else {
                BG_OUTPUT_MAX_BYTES
            };
            let output_buffer = Arc::new(Mutex::new(BgOutputBuffer::new(buffer_cap)));
            let reader_output = output_buffer.clone();
            let reader_app = app_handle.clone();
            let reader_terminal_id = terminal_id.clone();
            let reader_done = Arc::new((Mutex::new(false), Condvar::new()));
            let reader_done_signal = reader_done.clone();
            thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                let mut utf8 = Utf8StreamDecoder::default();
                loop {
                    match reader.read(&mut buffer) {
                        Ok(n) if n > 0 => {
                            if let Some(output) = utf8.push(&buffer[..n]) {
                                if let Ok(mut collected) = reader_output.lock() {
                                    collected.append(&output);
                                }
                                emit_terminal_output(&reader_app, &reader_terminal_id, output);
                            }
                        }
                        Ok(_) | Err(_) => break,
                    }
                }
                if let Some(tail) = utf8.finish() {
                    if let Ok(mut collected) = reader_output.lock() {
                        collected.append(&tail);
                    }
                    emit_terminal_output(&reader_app, &reader_terminal_id, tail);
                }
                let (lock, cvar) = &*reader_done_signal;
                if let Ok(mut done) = lock.lock() {
                    *done = true;
                    cvar.notify_all();
                }
            });

            let wait_reader_drain = || {
                let (lock, cvar) = &*reader_done;
                if let Ok(mut done) = lock.lock() {
                    let deadline = Instant::now() + POST_EXIT_DRAIN_TIMEOUT;
                    while !*done {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        match cvar.wait_timeout(done, remaining) {
                            Ok((next, _)) => done = next,
                            Err(_) => break,
                        }
                    }
                }
            };

            let deadline = if blocking {
                None
            } else {
                let wait_ms = wait_ms_before_async.unwrap_or(1000);
                Some(Instant::now() + Duration::from_millis(wait_ms))
            };
            let mut detached = false;

            let exit_code = loop {
                if cancel_flag.load(Ordering::Acquire) {
                    cmd_handle.cancel();
                    cmd_handle.disarm();
                    let _ = child.wait();
                    break 130;
                }

                match child.try_wait() {
                    Ok(Some(status)) => {
                        cmd_handle.disarm();
                        break status.exit_code() as i32;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        cmd_handle.disarm();
                        break 1;
                    }
                }

                if let Some(deadline) = deadline {
                    if Instant::now() >= deadline {
                        detached = true;
                        break 0;
                    }
                }

                thread::sleep(Duration::from_millis(50));
            };

            if detached {
                let pid_num = child.process_id();
                let pid = pid_num
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                let (mut output, consumed_at_detach) = match output_buffer.lock() {
                    Ok(buffer) => (buffer.snapshot(), buffer.total_appended()),
                    Err(_) => (String::new(), 0),
                };
                if !output.ends_with('\n') && !output.is_empty() {
                    output.push('\n');
                }
                // Keep this EXACT line — the frontend detects detach by substring
                // `[run_command] detached pid=` (Terminal.tsx, useCommandExecution.ts).
                output.push_str(&format!("[run_command] detached pid={pid}\n"));
                output.push_str(&format!(
                    "[background] Command is still running. session_id=\"{terminal_id}\". \
                     Poll for new output, write to stdin, or stop it with \
                     command_session(session_id=\"{terminal_id}\").\n"
                ));

                let new_job = BgJob {
                    terminal_id: terminal_id.clone(),
                    pid: pid_num,
                    buffer: output_buffer.clone(),
                    consumed: consumed_at_detach,
                    status: BgStatus::Running,
                    started_at: Instant::now(),
                };
                let evicted_running = if let Ok(mut jobs) = bg_jobs.lock() {
                    let evicted_running = select_eviction_victim(&jobs, MAX_BG_JOBS)
                        .and_then(|vid| jobs.remove(&vid))
                        .filter(|j| matches!(j.status, BgStatus::Running))
                        .map(|j| j.terminal_id);
                    jobs.insert(terminal_id.clone(), new_job);
                    evicted_running
                } else {
                    None
                };
                if let Some(vid) = evicted_running {
                    if let Ok(mut killers) = external_killers.lock() {
                        if let Some(killer) = killers.get_mut(&vid) {
                            let _ = killer.kill();
                        }
                    }
                }

                crate::blade_event_scheduler::flush_now();
                let _ = app_handle.emit(
                    "blade-cmd-exited",
                    BladeCmdExited {
                        terminal_id: terminal_id.clone(),
                        call_id: call_id.clone(),
                        exit_code: 0,
                        output,
                    },
                );

                if let Ok(mut executing) = executing_commands.lock() {
                    executing.remove(&call_id);
                }

                let real_exit_code = match child.wait() {
                    Ok(status) => status.exit_code() as i32,
                    Err(_) => 1,
                };
                cmd_handle.disarm();
                if let Ok(mut writers) = external_writers.lock() {
                    writers.remove(&terminal_id);
                }
                if let Ok(mut killers) = external_killers.lock() {
                    killers.remove(&terminal_id);
                }
                drop(master);
                wait_reader_drain();
                if let Ok(mut jobs) = bg_jobs.lock() {
                    if let Some(job) = jobs.get_mut(&terminal_id) {
                        job.status = BgStatus::Exited(real_exit_code);
                    }
                }
                emit_terminal_exit(&app_handle, terminal_id.clone(), real_exit_code);
                blade_event_scheduler::queue_refresh_explorer(&app_handle);
                return;
            }

            // Release writer/killer/master handles BEFORE draining the reader so
            // a detached grandchild cannot block completion past POST_EXIT_DRAIN_TIMEOUT.
            if let Ok(mut killers) = external_killers.lock() {
                killers.remove(&terminal_id);
            }
            if let Ok(mut writers) = external_writers.lock() {
                writers.remove(&terminal_id);
            }
            if let Ok(mut executing) = executing_commands.lock() {
                executing.remove(&call_id);
            }
            drop(master);
            wait_reader_drain();

            let output = output_buffer
                .lock()
                .map(|buffer| buffer.snapshot())
                .unwrap_or_default();

            crate::blade_event_scheduler::flush_now();
            let _ = app_handle.emit(
                "blade-cmd-exited",
                BladeCmdExited {
                    terminal_id: terminal_id.clone(),
                    call_id: call_id.clone(),
                    exit_code,
                    output,
                },
            );
            emit_terminal_exit(&app_handle, terminal_id.clone(), exit_code);
            blade_event_scheduler::queue_refresh_explorer(&app_handle);
        });

        Ok(())
    })
    .await
    .map_err(|e| format!("execute terminal command task failed: {}", e))?
}

#[tauri::command]
pub fn cancel_command_execution(call_id: String, state: tauri::State<'_, crate::AppState>) -> bool {
    let handle = match state.executing_commands.lock() {
        Ok(executing) => executing.get(&call_id).cloned(),
        Err(_) => return false,
    };
    if let Some(handle) = handle {
        handle.cancel();
        true
    } else {
        false
    }
}

#[cfg(test)]
mod bg_buffer_tests {
    use super::{BgOutputBuffer, BG_OUTPUT_MAX_BYTES};

    #[test]
    fn read_from_returns_only_new_bytes() {
        let mut buf = BgOutputBuffer::default();
        buf.append("hello");
        let (delta, cursor) = buf.read_from(0);
        assert_eq!(delta, "hello");
        assert_eq!(cursor, 5);

        // Re-reading at the cursor yields nothing.
        assert_eq!(buf.read_from(cursor), (String::new(), 5));

        buf.append(" world");
        let (delta2, cursor2) = buf.read_from(cursor);
        assert_eq!(delta2, " world");
        assert_eq!(cursor2, 11);
    }

    #[test]
    fn read_past_end_is_empty() {
        let mut buf = BgOutputBuffer::default();
        buf.append("abc");
        assert_eq!(buf.read_from(99), (String::new(), 3));
    }

    #[test]
    fn overflow_drops_oldest_and_keeps_offsets_correct() {
        let mut buf = BgOutputBuffer::default();
        let big = "x".repeat(BG_OUTPUT_MAX_BYTES + 4096);
        buf.append(&big);
        // Never retains more than the cap.
        assert!(buf.retained().len() <= BG_OUTPUT_MAX_BYTES);
        // Total is the full stream length; some bytes were dropped from the front.
        assert_eq!(buf.total_appended(), big.len());
        assert!(buf.dropped > 0);

        // A cursor inside the dropped region gets a truncation notice + the tail,
        // and is advanced to the true end.
        let (delta, cursor) = buf.read_from(0);
        assert!(delta.starts_with("[… "));
        assert!(delta.contains("truncated"));
        assert_eq!(cursor, big.len());

        // A fresh append is then readable as a clean delta from the new cursor.
        buf.append("tail");
        let (delta2, cursor2) = buf.read_from(cursor);
        assert_eq!(delta2, "tail");
        assert_eq!(cursor2, big.len() + 4);
    }

    #[test]
    fn unbounded_buffer_never_drops() {
        // Blocking commands use an unbounded buffer and must keep their full output.
        let mut buf = BgOutputBuffer::new(usize::MAX);
        let big = "y".repeat(BG_OUTPUT_MAX_BYTES + 8192);
        buf.append(&big);
        assert_eq!(buf.dropped, 0);
        assert_eq!(buf.retained().len(), big.len());
        // snapshot() returns everything with no truncation notice.
        assert_eq!(buf.snapshot(), big);
    }

    #[test]
    fn batched_reclamation_matches_eager_trimming() {
        // The window head is advanced per append but the dead prefix is only
        // reclaimed in slabs. Feed many small chunks past the cap (the shape the
        // 4 KiB reader thread produces) and check the retained bytes are exactly
        // the tail an eager trim would leave, with matching drop accounting.
        const CAP: usize = 1024;
        let mut buf = BgOutputBuffer::new(CAP);
        let mut reference = String::new();

        for index in 0..2000 {
            let chunk = format!("{index}-áé\n");
            buf.append(&chunk);
            reference.push_str(&chunk);
        }

        // Eager-trim reference: keep the last <= CAP bytes, on a char boundary.
        let mut cut = reference.len().saturating_sub(CAP);
        while cut < reference.len() && !reference.is_char_boundary(cut) {
            cut += 1;
        }

        assert_eq!(buf.retained(), &reference[cut..]);
        assert!(buf.retained().len() <= CAP);
        assert_eq!(buf.total_appended(), reference.len());
        assert_eq!(buf.dropped, cut);
        // Dead prefix stays bounded rather than growing with the stream.
        assert!(buf.head < CAP);

        // Absolute cursors still resolve against the retained window.
        let (delta, cursor) = buf.read_from(reference.len() - 10);
        assert_eq!(delta, &reference[reference.len() - 10..]);
        assert_eq!(cursor, reference.len());
    }

    #[test]
    fn snapshot_notes_truncation_when_capped() {
        let mut buf = BgOutputBuffer::default();
        buf.append(&"z".repeat(BG_OUTPUT_MAX_BYTES + 4096));
        let snap = buf.snapshot();
        assert!(snap.starts_with("[… "));
        assert!(snap.contains("truncated"));
    }
}

#[cfg(test)]
mod bg_eviction_tests {
    use super::{select_eviction_victim, BgJob, BgOutputBuffer, BgStatus};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn job(id: &str, status: BgStatus, started_at: Instant) -> BgJob {
        BgJob {
            terminal_id: id.to_string(),
            pid: None,
            buffer: Arc::new(Mutex::new(BgOutputBuffer::default())),
            consumed: 0,
            status,
            started_at,
        }
    }

    #[test]
    fn no_eviction_when_under_cap() {
        let mut jobs = HashMap::new();
        jobs.insert("a".to_string(), job("a", BgStatus::Running, Instant::now()));
        assert_eq!(select_eviction_victim(&jobs, 4), None);
    }

    #[test]
    fn prefers_oldest_exited_even_if_a_running_job_is_older() {
        let t0 = Instant::now();
        let mut jobs = HashMap::new();
        // Oldest overall is running, but an exited job is the preferred victim.
        jobs.insert(
            "old_running".to_string(),
            job("old_running", BgStatus::Running, t0),
        );
        jobs.insert(
            "exited".to_string(),
            job("exited", BgStatus::Exited(0), t0 + Duration::from_secs(1)),
        );
        jobs.insert(
            "new_running".to_string(),
            job(
                "new_running",
                BgStatus::Running,
                t0 + Duration::from_secs(2),
            ),
        );
        assert_eq!(select_eviction_victim(&jobs, 3).as_deref(), Some("exited"));
    }

    #[test]
    fn evicts_oldest_running_when_none_exited() {
        let t0 = Instant::now();
        let mut jobs = HashMap::new();
        jobs.insert(
            "newer".to_string(),
            job("newer", BgStatus::Running, t0 + Duration::from_secs(1)),
        );
        jobs.insert("oldest".to_string(), job("oldest", BgStatus::Running, t0));
        assert_eq!(select_eviction_victim(&jobs, 2).as_deref(), Some("oldest"));
    }

    #[test]
    fn utf8_complete_prefix_carries_split_multibyte_sequences() {
        use super::utf8_complete_prefix_len;

        // 3-byte euro sign split across two reads: [0xE2, 0x82] + [0xAC]
        let full = "hi €!".as_bytes();
        let split_at = 5; // "hi " (3) + first 2 bytes of '€'
        let mut pending = Vec::new();
        pending.extend_from_slice(&full[..split_at]);
        let complete = utf8_complete_prefix_len(&pending);
        assert_eq!(&pending[..complete], b"hi ");
        pending.drain(..complete);
        pending.extend_from_slice(&full[split_at..]);
        let complete = utf8_complete_prefix_len(&pending);
        assert_eq!(std::str::from_utf8(&pending[..complete]).unwrap(), "€!");

        // 4-byte emoji split 1+3
        let emoji = "ok 🚀".as_bytes();
        let mut pending = emoji[..4].to_vec(); // "ok " + 1st byte of rocket
        assert_eq!(utf8_complete_prefix_len(&pending), 3);
        pending.drain(..3);
        pending.extend_from_slice(&emoji[4..]);
        assert_eq!(utf8_complete_prefix_len(&pending), 4);
        assert_eq!(std::str::from_utf8(&pending).unwrap(), "🚀");
    }
}
