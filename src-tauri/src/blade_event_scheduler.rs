use crate::blade_protocol::{
    BladeEvent, BladeEventEnvelope, BladeEventTransport, ChatEvent, TerminalEvent,
};
use crate::protocol::ToolCall;
use std::collections::{HashMap, VecDeque};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Runtime};

const FRAME_FLUSH_INTERVAL: Duration = Duration::from_millis(12);
const CHAT_FLUSH_INTERVAL: Duration = Duration::from_millis(32);
const CHAT_FLUSH_BYTES: usize = 8 * 1024;
const TERMINAL_FLUSH_BYTES: usize = 32 * 1024;
const METRIC_SAMPLE_CAP: usize = 512;

type EmitFn = Arc<dyn Fn(BladeEventTransport) + Send + Sync + 'static>;
type RefreshEmitFn = Arc<dyn Fn() + Send + Sync + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatDeltaKind {
    Content,
    Reasoning,
}

#[derive(Clone, Copy)]
enum EmitClass {
    Immediate,
    ChatMessageDelta,
    ChatReasoningDelta,
    TerminalOutput,
    ToolUpdate,
    ToolActivity,
    ExplorerRefresh,
}

#[derive(Clone, Copy)]
enum FlushReason {
    Early,
    Interval,
    Disconnect,
    Manual,
}

#[derive(Default, Clone)]
struct LatencyMetricState {
    total_count: u64,
    total_delay_ms: u64,
    samples_ms: Vec<u64>,
}

impl LatencyMetricState {
    fn record(&mut self, delay_ms: u64) {
        self.total_count += 1;
        self.total_delay_ms += delay_ms;
        self.samples_ms.push(delay_ms);
        if self.samples_ms.len() > METRIC_SAMPLE_CAP {
            let drop_count = self.samples_ms.len() - METRIC_SAMPLE_CAP;
            self.samples_ms.drain(0..drop_count);
        }
    }

    fn snapshot(&self) -> serde_json::Value {
        if self.total_count == 0 {
            return serde_json::json!({
                "count": 0,
                "avg": 0.0,
                "p50": 0,
                "p95": 0,
                "max": 0,
            });
        }

        let mut samples = self.samples_ms.clone();
        samples.sort_unstable();

        serde_json::json!({
            "count": self.total_count,
            "avg": self.total_delay_ms as f64 / self.total_count as f64,
            "p50": percentile(&samples, 0.50),
            "p95": percentile(&samples, 0.95),
            "max": samples.last().copied().unwrap_or(0),
        })
    }
}

#[derive(Default, Clone)]
struct EmitMetricState {
    queued_items: u64,
    queued_bytes: u64,
    coalesced_items: u64,
    emitted_envelopes: u64,
    emitted_payload_bytes: u64,
    latency_ms: LatencyMetricState,
}

impl EmitMetricState {
    fn snapshot(&self) -> serde_json::Value {
        let coalescing_hit_rate = if self.queued_items == 0 {
            0.0
        } else {
            self.coalesced_items as f64 / self.queued_items as f64
        };

        serde_json::json!({
            "queued_items": self.queued_items,
            "queued_bytes": self.queued_bytes,
            "coalesced_items": self.coalesced_items,
            "coalescing_hit_rate": coalescing_hit_rate,
            "emitted_envelopes": self.emitted_envelopes,
            "emitted_payload_bytes": self.emitted_payload_bytes,
            "latency_ms": self.latency_ms.snapshot(),
        })
    }
}

#[derive(Default, Clone)]
struct SchedulerMetrics {
    flush_total: u64,
    flush_early: u64,
    flush_interval: u64,
    flush_disconnect: u64,
    flush_manual: u64,
    immediate: EmitMetricState,
    chat_message_delta: EmitMetricState,
    chat_reasoning_delta: EmitMetricState,
    terminal_output: EmitMetricState,
    tool_update: EmitMetricState,
    tool_activity: EmitMetricState,
    explorer_refresh: EmitMetricState,
}

impl SchedulerMetrics {
    fn bucket_mut(&mut self, class: EmitClass) -> &mut EmitMetricState {
        match class {
            EmitClass::Immediate => &mut self.immediate,
            EmitClass::ChatMessageDelta => &mut self.chat_message_delta,
            EmitClass::ChatReasoningDelta => &mut self.chat_reasoning_delta,
            EmitClass::TerminalOutput => &mut self.terminal_output,
            EmitClass::ToolUpdate => &mut self.tool_update,
            EmitClass::ToolActivity => &mut self.tool_activity,
            EmitClass::ExplorerRefresh => &mut self.explorer_refresh,
        }
    }

    fn record_queued(&mut self, class: EmitClass, bytes: usize) {
        let bucket = self.bucket_mut(class);
        bucket.queued_items += 1;
        bucket.queued_bytes += bytes as u64;
    }

    fn record_coalesced(&mut self, class: EmitClass) {
        self.bucket_mut(class).coalesced_items += 1;
    }

    fn record_emitted(&mut self, class: EmitClass, payload_bytes: usize, delay_ms: u64) {
        let bucket = self.bucket_mut(class);
        bucket.emitted_envelopes += 1;
        bucket.emitted_payload_bytes += payload_bytes as u64;
        bucket.latency_ms.record(delay_ms);
    }

    fn record_flush(&mut self, reason: FlushReason) {
        self.flush_total += 1;
        match reason {
            FlushReason::Early => self.flush_early += 1,
            FlushReason::Interval => self.flush_interval += 1,
            FlushReason::Disconnect => self.flush_disconnect += 1,
            FlushReason::Manual => self.flush_manual += 1,
        }
    }

    fn snapshot(&self, state: &SchedulerState) -> serde_json::Value {
        serde_json::json!({
            "flush": {
                "total": self.flush_total,
                "early": self.flush_early,
                "interval": self.flush_interval,
                "disconnect": self.flush_disconnect,
                "manual": self.flush_manual,
            },
            "pending": {
                "chat_items": state
                    .pending_chat_events
                    .iter()
                    .filter(|event| matches!(event, PendingChatEvent::Delta { .. }))
                    .count(),
                "terminal_streams": state.pending_terminal.len(),
                "tool_update_items": state
                    .pending_chat_events
                    .iter()
                    .filter(|event| matches!(event, PendingChatEvent::ToolUpdate { .. }))
                    .count(),
                "tool_activity_items": state.pending_tool_activity.len(),
                "explorer_refresh_pending": state.pending_explorer_refresh.is_some(),
            },
            "immediate": self.immediate.snapshot(),
            "chat_message_delta": self.chat_message_delta.snapshot(),
            "chat_reasoning_delta": self.chat_reasoning_delta.snapshot(),
            "terminal_output": self.terminal_output.snapshot(),
            "tool_update": self.tool_update.snapshot(),
            "tool_activity": self.tool_activity.snapshot(),
            "explorer_refresh": self.explorer_refresh.snapshot(),
        })
    }
}

#[derive(Clone)]
enum PendingChatEvent {
    Delta {
        emit: EmitFn,
        causality_id: Option<String>,
        message_id: String,
        kind: ChatDeltaKind,
        chunk: String,
        queued_at: Instant,
    },
    ToolUpdate {
        emit: EmitFn,
        causality_id: Option<String>,
        message_id: String,
        tool_call_id: String,
        status: String,
        result: Option<String>,
        tool_call: Option<ToolCall>,
        queued_at: Instant,
    },
}

#[derive(Clone)]
struct PendingTerminalOutput {
    emit: EmitFn,
    terminal_id: String,
    data: String,
    queued_at: Instant,
}

#[derive(Clone)]
struct PendingToolActivity {
    key: String,
    emit: EmitFn,
    tool_name: String,
    file_path: String,
    action: String,
    tool_call_id: Option<String>,
    queued_at: Instant,
}

#[derive(Clone)]
struct PendingExplorerRefresh {
    emit: RefreshEmitFn,
    queued_at: Instant,
}

struct PendingTransportEnvelope {
    class: EmitClass,
    envelope: BladeEventEnvelope,
    queued_at: Instant,
}

enum SchedulerCommand {
    EmitEnvelope {
        emit: EmitFn,
        envelope: BladeEventEnvelope,
        queued_at: Instant,
    },
    ResetChatStream,
    ResetTerminalStream {
        terminal_id: String,
    },
    Flush {
        reply: mpsc::SyncSender<()>,
    },
    FlushAsync {
        reply: tokio::sync::oneshot::Sender<()>,
    },
    QueueChatDelta {
        emit: EmitFn,
        causality_id: Option<String>,
        message_id: String,
        kind: ChatDeltaKind,
        chunk: String,
        queued_at: Instant,
    },
    QueueTerminalOutput {
        emit: EmitFn,
        terminal_id: String,
        data: String,
        queued_at: Instant,
    },
    QueueToolUpdate {
        emit: EmitFn,
        causality_id: Option<String>,
        message_id: String,
        tool_call_id: String,
        status: String,
        result: Option<String>,
        tool_call: Option<ToolCall>,
        queued_at: Instant,
    },
    QueueToolActivity {
        emit: EmitFn,
        tool_name: String,
        file_path: String,
        action: String,
        tool_call_id: Option<String>,
        queued_at: Instant,
    },
    QueueExplorerRefresh {
        emit: RefreshEmitFn,
        queued_at: Instant,
    },
    MetricsSnapshot {
        reply: mpsc::Sender<serde_json::Value>,
    },
}

#[derive(Default)]
struct SchedulerState {
    chat_seq_by_message: HashMap<String, u64>,
    terminal_seq: HashMap<String, u64>,
    /// Single FIFO queue for chat deltas and tool updates so text, reasoning,
    /// and tool calls never overtake one another across flush boundaries.
    pending_chat_events: VecDeque<PendingChatEvent>,
    pending_terminal: VecDeque<PendingTerminalOutput>,
    pending_tool_activity: VecDeque<PendingToolActivity>,
    pending_explorer_refresh: Option<PendingExplorerRefresh>,
    metrics: SchedulerMetrics,
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len().saturating_sub(1)) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len().saturating_sub(1))]
}

fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn build_envelope(causality_id: Option<String>, event: BladeEvent) -> BladeEventEnvelope {
    BladeEventEnvelope {
        id: uuid::Uuid::new_v4(),
        timestamp: current_timestamp_ms(),
        causality_id,
        event,
    }
}

fn emitter_for<R: Runtime>(app: &tauri::AppHandle<R>) -> EmitFn {
    let app = app.clone();
    Arc::new(move |transport| {
        let _ = app.emit("blade-event", transport);
    })
}

fn refresh_emitter_for<R: Runtime>(app: &tauri::AppHandle<R>) -> RefreshEmitFn {
    let app = app.clone();
    Arc::new(move || {
        let _ = app.emit(crate::events::event_names::REFRESH_EXPLORER, ());
    })
}

fn emit_now(emit: &EmitFn, transport: BladeEventTransport) {
    emit(transport);
}

fn emit_refresh_now(emit: &RefreshEmitFn) {
    emit();
}

fn estimate_tool_call_bytes(tool_call: &ToolCall) -> usize {
    tool_call.id.len()
        + tool_call.typ.len()
        + tool_call.function.name.len()
        + tool_call.function.arguments.len()
        + tool_call.status.as_ref().map_or(0, String::len)
        + tool_call.result.as_ref().map_or(0, String::len)
        + 48
}

fn estimate_envelope_bytes(envelope: &BladeEventEnvelope) -> usize {
    const ENVELOPE_OVERHEAD: usize = 96;
    let causality_len = envelope.causality_id.as_ref().map_or(0, String::len);
    let event_len = match &envelope.event {
        BladeEvent::Chat(chat_event) => match chat_event {
            ChatEvent::MessageDelta { id, chunk, .. }
            | ChatEvent::ReasoningDelta { id, chunk, .. } => id.len() + chunk.len() + 40,
            ChatEvent::MessageCompleted { id } => id.len() + 24,
            ChatEvent::ToolUpdate {
                message_id,
                tool_call_id,
                status,
                result,
                tool_call,
            } => estimate_tool_update_bytes(message_id, tool_call_id, status, result, tool_call),
            ChatEvent::ToolActivity {
                tool_name,
                file_path,
                action,
                tool_call_id,
            } => {
                tool_name.len()
                    + file_path.len()
                    + action.len()
                    + tool_call_id.as_ref().map_or(0, String::len)
                    + 48
            }
            ChatEvent::ChatState { messages } => messages
                .iter()
                .map(|m| m.content.len() + m.reasoning.as_ref().map_or(0, String::len) + 64)
                .sum(),
            ChatEvent::GenerationSignal { .. } => 32,
            ChatEvent::CognitiveInterrupt { summary, .. } => summary.len() + 96,
        },
        BladeEvent::Terminal(TerminalEvent::Output { id, data, .. }) => id.len() + data.len() + 32,
        _ => 128,
    };
    ENVELOPE_OVERHEAD + causality_len + event_len
}

fn delay_ms(queued_at: Instant) -> u64 {
    queued_at.elapsed().as_millis() as u64
}

fn emit_tracked(
    state: &mut SchedulerState,
    emit: &EmitFn,
    class: EmitClass,
    envelope: BladeEventEnvelope,
    queued_at: Instant,
) {
    let payload_bytes = estimate_envelope_bytes(&envelope);
    state
        .metrics
        .record_emitted(class, payload_bytes, delay_ms(queued_at));
    emit_now(emit, BladeEventTransport::Single(envelope));
}

fn emit_batch_tracked(
    state: &mut SchedulerState,
    emit: &EmitFn,
    batch: Vec<PendingTransportEnvelope>,
) {
    if batch.is_empty() {
        return;
    }

    for pending in &batch {
        state.metrics.record_emitted(
            pending.class,
            estimate_envelope_bytes(&pending.envelope),
            delay_ms(pending.queued_at),
        );
    }

    let transport = if batch.len() == 1 {
        BladeEventTransport::Single(
            batch
                .into_iter()
                .next()
                .expect("single batch item")
                .envelope,
        )
    } else {
        BladeEventTransport::Batch(batch.into_iter().map(|pending| pending.envelope).collect())
    };

    emit_now(emit, transport);
}

fn emit_refresh_tracked(
    state: &mut SchedulerState,
    emit: &RefreshEmitFn,
    class: EmitClass,
    queued_at: Instant,
) {
    state.metrics.record_emitted(class, 0, delay_ms(queued_at));
    emit_refresh_now(emit);
}

fn sender() -> &'static mpsc::Sender<SchedulerCommand> {
    static SENDER: OnceLock<mpsc::Sender<SchedulerCommand>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SchedulerCommand>();
        std::thread::Builder::new()
            .name("blade-event-scheduler".to_string())
            .spawn(move || scheduler_loop(rx))
            .expect("failed to spawn blade-event-scheduler thread");
        tx
    })
}

fn scheduler_loop(rx: mpsc::Receiver<SchedulerCommand>) {
    let mut state = SchedulerState::default();

    loop {
        // When idle (no pending work), block indefinitely on recv() to avoid
        // ~83 unnecessary wakeups/sec from recv_timeout(12ms). Only use
        // recv_timeout when there's pending data that needs timely flushing.
        if !has_pending(&state) {
            match rx.recv() {
                Ok(command) => {
                    handle_command(&mut state, command);
                    if should_flush_early(&state) {
                        flush(&mut state, FlushReason::Early);
                    } else if should_flush_on_age(&state) {
                        flush(&mut state, FlushReason::Interval);
                    }
                }
                Err(_) => {
                    flush(&mut state, FlushReason::Disconnect);
                    break;
                }
            }
        } else {
            match rx.recv_timeout(FRAME_FLUSH_INTERVAL) {
                Ok(command) => {
                    handle_command(&mut state, command);
                    if should_flush_early(&state) {
                        flush(&mut state, FlushReason::Early);
                    } else if should_flush_on_age(&state) {
                        flush(&mut state, FlushReason::Interval);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if should_flush_on_age(&state) {
                        flush(&mut state, FlushReason::Interval);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    flush(&mut state, FlushReason::Disconnect);
                    break;
                }
            }
        }
    }
}

fn should_flush_early(state: &SchedulerState) -> bool {
    if state.pending_chat_events.iter().any(|pending| match pending {
        PendingChatEvent::Delta { message_id, .. } => {
            !state.chat_seq_by_message.contains_key(message_id)
        }
        PendingChatEvent::ToolUpdate { .. } => false,
    }) {
        return true;
    }

    let chat_bytes = state
        .pending_chat_events
        .iter()
        .map(|pending| match pending {
            PendingChatEvent::Delta { chunk, .. } => chunk.len(),
            PendingChatEvent::ToolUpdate { .. } => 0,
        })
        .sum::<usize>();
    if chat_bytes >= CHAT_FLUSH_BYTES {
        return true;
    }

    let terminal_bytes = state
        .pending_terminal
        .iter()
        .map(|pending| pending.data.len())
        .sum::<usize>();
    terminal_bytes >= TERMINAL_FLUSH_BYTES
}

fn should_flush_on_age(state: &SchedulerState) -> bool {
    let now = Instant::now();
    let chat_delta_due = state
        .pending_chat_events
        .iter()
        .filter_map(|pending| match pending {
            PendingChatEvent::Delta { queued_at, .. } => {
                Some(now.saturating_duration_since(*queued_at))
            }
            PendingChatEvent::ToolUpdate { .. } => None,
        })
        .max()
        .map(|age| age >= CHAT_FLUSH_INTERVAL)
        .unwrap_or(false);
    if chat_delta_due {
        return true;
    }

    oldest_non_chat_pending_age(state, now)
        .map(|age| age >= FRAME_FLUSH_INTERVAL)
        .unwrap_or(false)
}

fn oldest_non_chat_pending_age(state: &SchedulerState, now: Instant) -> Option<Duration> {
    let oldest_terminal = state
        .pending_terminal
        .iter()
        .map(|pending| now.saturating_duration_since(pending.queued_at))
        .max();
    let oldest_tool_update = state
        .pending_chat_events
        .iter()
        .filter_map(|pending| match pending {
            PendingChatEvent::ToolUpdate { queued_at, .. } => {
                Some(now.saturating_duration_since(*queued_at))
            }
            PendingChatEvent::Delta { .. } => None,
        })
        .max();
    let oldest_tool_activity = state
        .pending_tool_activity
        .iter()
        .map(|pending| now.saturating_duration_since(pending.queued_at))
        .max();
    let oldest_explorer_refresh = state
        .pending_explorer_refresh
        .as_ref()
        .map(|pending| now.saturating_duration_since(pending.queued_at));

    [
        oldest_terminal,
        oldest_tool_update,
        oldest_tool_activity,
        oldest_explorer_refresh,
    ]
    .into_iter()
    .flatten()
    .max()
}

fn has_pending(state: &SchedulerState) -> bool {
    !state.pending_chat_events.is_empty()
        || !state.pending_terminal.is_empty()
        || !state.pending_tool_activity.is_empty()
        || state.pending_explorer_refresh.is_some()
}

fn estimate_tool_update_bytes(
    message_id: &str,
    tool_call_id: &str,
    status: &str,
    result: &Option<String>,
    tool_call: &Option<ToolCall>,
) -> usize {
    message_id.len()
        + tool_call_id.len()
        + status.len()
        + result.as_ref().map_or(0, String::len)
        + tool_call.as_ref().map_or(0, estimate_tool_call_bytes)
        + 48
}

fn handle_command(state: &mut SchedulerState, command: SchedulerCommand) {
    match command {
        SchedulerCommand::EmitEnvelope {
            emit,
            envelope,
            queued_at,
        } => {
            // "Immediate" is a latency class, not permission to overtake
            // stream data already accepted by this FIFO worker. In
            // particular, MessageCompleted must never reach the frontend
            // before the final queued text/reasoning delta.
            let reset_terminal_id = match &envelope.event {
                BladeEvent::Terminal(TerminalEvent::Exit { id, .. })
                | BladeEvent::Terminal(TerminalEvent::Spawned { id, .. }) => Some(id.clone()),
                _ => None,
            };
            flush(state, FlushReason::Manual);
            if let Some(id) = reset_terminal_id {
                state.terminal_seq.remove(&id);
            }
            emit_tracked(state, &emit, EmitClass::Immediate, envelope, queued_at);
        }
        SchedulerCommand::ResetChatStream => {
            flush(state, FlushReason::Manual);
            state.chat_seq_by_message.clear();
            state.pending_chat_events.clear();
        }
        SchedulerCommand::ResetTerminalStream { terminal_id } => {
            flush(state, FlushReason::Manual);
            state.terminal_seq.remove(&terminal_id);
            state
                .pending_terminal
                .retain(|pending| pending.terminal_id != terminal_id);
        }
        SchedulerCommand::Flush { reply } => {
            flush(state, FlushReason::Manual);
            let _ = reply.send(());
        }
        SchedulerCommand::FlushAsync { reply } => {
            flush(state, FlushReason::Manual);
            let _ = reply.send(());
        }
        SchedulerCommand::QueueChatDelta {
            emit,
            causality_id,
            message_id,
            kind,
            chunk,
            queued_at,
        } => {
            if chunk.is_empty() {
                return;
            }

            let class = match kind {
                ChatDeltaKind::Content => EmitClass::ChatMessageDelta,
                ChatDeltaKind::Reasoning => EmitClass::ChatReasoningDelta,
            };
            state.metrics.record_queued(class, chunk.len());

            if let Some(PendingChatEvent::Delta {
                message_id: last_message_id,
                kind: last_kind,
                causality_id: last_causality_id,
                chunk: last_chunk,
                ..
            }) = state.pending_chat_events.back_mut()
            {
                if *last_message_id == message_id
                    && *last_kind == kind
                    && *last_causality_id == causality_id
                {
                    last_chunk.push_str(&chunk);
                    state.metrics.record_coalesced(class);
                    return;
                }
            }

            state.pending_chat_events.push_back(PendingChatEvent::Delta {
                emit,
                causality_id,
                message_id,
                kind,
                chunk,
                queued_at,
            });
        }
        SchedulerCommand::QueueTerminalOutput {
            emit,
            terminal_id,
            data,
            queued_at,
        } => {
            if data.is_empty() {
                return;
            }

            state
                .metrics
                .record_queued(EmitClass::TerminalOutput, data.len());

            if let Some(existing) = state
                .pending_terminal
                .iter_mut()
                .find(|pending| pending.terminal_id == terminal_id)
            {
                existing.data.push_str(&data);
                state.metrics.record_coalesced(EmitClass::TerminalOutput);
            } else {
                state.pending_terminal.push_back(PendingTerminalOutput {
                    emit,
                    terminal_id,
                    data,
                    queued_at,
                });
            }
        }
        SchedulerCommand::QueueToolUpdate {
            emit,
            causality_id,
            message_id,
            tool_call_id,
            status,
            result,
            tool_call,
            queued_at,
        } => {
            state.metrics.record_queued(
                EmitClass::ToolUpdate,
                estimate_tool_update_bytes(
                    &message_id,
                    &tool_call_id,
                    &status,
                    &result,
                    &tool_call,
                ),
            );

            // Coalesce with an existing pending ToolUpdate for the same
            // (message_id, tool_call_id) only if no Delta has been queued after
            // it, preserving FIFO order across text/reasoning boundaries and
            // preserving previously populated tool_call / result fields.
            let mut coalesced = false;
            for existing in state.pending_chat_events.iter_mut().rev() {
                match existing {
                    PendingChatEvent::Delta { .. } => break,
                    PendingChatEvent::ToolUpdate {
                        causality_id: existing_causality_id,
                        message_id: existing_message_id,
                        tool_call_id: existing_tool_call_id,
                        status: existing_status,
                        result: existing_result,
                        tool_call: existing_tool_call,
                        ..
                    } if *existing_message_id == message_id
                        && *existing_tool_call_id == tool_call_id =>
                    {
                        *existing_status = status.clone();
                        if result.is_some() {
                            *existing_result = result.clone();
                        }
                        if tool_call.is_some() {
                            *existing_tool_call = tool_call.clone();
                        }
                        if causality_id.is_some() {
                            *existing_causality_id = causality_id.clone();
                        }
                        state.metrics.record_coalesced(EmitClass::ToolUpdate);
                        coalesced = true;
                        break;
                    }
                    PendingChatEvent::ToolUpdate { .. } => {}
                }
            }

            if !coalesced {
                state
                    .pending_chat_events
                    .push_back(PendingChatEvent::ToolUpdate {
                        emit,
                        causality_id,
                        message_id,
                        tool_call_id,
                        status,
                        result,
                        tool_call,
                        queued_at,
                    });
            }
        }
        SchedulerCommand::QueueToolActivity {
            emit,
            tool_name,
            file_path,
            action,
            tool_call_id,
            queued_at,
        } => {
            state
                .metrics
                .record_queued(EmitClass::ToolActivity, file_path.len() + action.len());
            let key = format!(
                "{}\u{001f}{}\u{001f}{}\u{001f}{}",
                tool_name,
                file_path,
                action,
                tool_call_id.as_deref().unwrap_or("")
            );
            if let Some(existing) = state
                .pending_tool_activity
                .iter_mut()
                .find(|pending| pending.key == key)
            {
                existing.emit = emit;
                state.metrics.record_coalesced(EmitClass::ToolActivity);
            } else {
                state.pending_tool_activity.push_back(PendingToolActivity {
                    key,
                    emit,
                    tool_name,
                    file_path,
                    action,
                    tool_call_id,
                    queued_at,
                });
            }
        }
        SchedulerCommand::QueueExplorerRefresh { emit, queued_at } => {
            state.metrics.record_queued(EmitClass::ExplorerRefresh, 0);
            if state.pending_explorer_refresh.is_some() {
                state.metrics.record_coalesced(EmitClass::ExplorerRefresh);
            } else {
                state.pending_explorer_refresh = Some(PendingExplorerRefresh { emit, queued_at });
            }
        }
        SchedulerCommand::MetricsSnapshot { reply } => {
            let _ = reply.send(state.metrics.snapshot(state));
        }
    }
}

fn flush(state: &mut SchedulerState, reason: FlushReason) {
    if !has_pending(state) {
        return;
    }

    state.metrics.record_flush(reason);
    let mut flush_emit: Option<EmitFn> = None;
    let mut batch = Vec::new();

    while let Some(pending) = state.pending_chat_events.pop_front() {
        match pending {
            PendingChatEvent::Delta {
                emit,
                causality_id,
                message_id,
                kind,
                chunk,
                queued_at,
            } => {
                let seq_entry = state
                    .chat_seq_by_message
                    .entry(message_id.clone())
                    .or_insert(0);
                let seq = *seq_entry;
                *seq_entry += 1;
                let event = match kind {
                    ChatDeltaKind::Content => BladeEvent::Chat(ChatEvent::MessageDelta {
                        id: message_id,
                        seq,
                        chunk,
                        is_final: false,
                    }),
                    ChatDeltaKind::Reasoning => BladeEvent::Chat(ChatEvent::ReasoningDelta {
                        id: message_id,
                        seq,
                        chunk,
                        is_final: false,
                    }),
                };

                let class = match kind {
                    ChatDeltaKind::Content => EmitClass::ChatMessageDelta,
                    ChatDeltaKind::Reasoning => EmitClass::ChatReasoningDelta,
                };
                if flush_emit.is_none() {
                    flush_emit = Some(emit);
                }
                batch.push(PendingTransportEnvelope {
                    class,
                    envelope: build_envelope(causality_id, event),
                    queued_at,
                });
            }
            PendingChatEvent::ToolUpdate {
                emit,
                causality_id,
                message_id,
                tool_call_id,
                status,
                result,
                tool_call,
                queued_at,
            } => {
                if flush_emit.is_none() {
                    flush_emit = Some(emit);
                }
                batch.push(PendingTransportEnvelope {
                    class: EmitClass::ToolUpdate,
                    envelope: build_envelope(
                        causality_id,
                        BladeEvent::Chat(ChatEvent::ToolUpdate {
                            message_id,
                            tool_call_id,
                            status,
                            result,
                            tool_call,
                        }),
                    ),
                    queued_at,
                });
            }
        }
    }

    while let Some(pending) = state.pending_terminal.pop_front() {
        let seq = state
            .terminal_seq
            .entry(pending.terminal_id.clone())
            .or_insert(0);
        let event = BladeEvent::Terminal(TerminalEvent::Output {
            id: pending.terminal_id,
            seq: *seq,
            data: pending.data,
        });
        *seq += 1;
        if flush_emit.is_none() {
            flush_emit = Some(pending.emit);
        }
        batch.push(PendingTransportEnvelope {
            class: EmitClass::TerminalOutput,
            envelope: build_envelope(None, event),
            queued_at: pending.queued_at,
        });
    }

    while let Some(pending) = state.pending_tool_activity.pop_front() {
        if flush_emit.is_none() {
            flush_emit = Some(pending.emit);
        }
        batch.push(PendingTransportEnvelope {
            class: EmitClass::ToolActivity,
            envelope: build_envelope(
                None,
                BladeEvent::Chat(ChatEvent::ToolActivity {
                    tool_name: pending.tool_name,
                    file_path: pending.file_path,
                    action: pending.action,
                    tool_call_id: pending.tool_call_id,
                }),
            ),
            queued_at: pending.queued_at,
        });
    }

    if let Some(emit) = flush_emit {
        emit_batch_tracked(state, &emit, batch);
    }

    if let Some(pending) = state.pending_explorer_refresh.take() {
        emit_refresh_tracked(
            state,
            &pending.emit,
            EmitClass::ExplorerRefresh,
            pending.queued_at,
        );
    }
}

pub fn emit_blade_event<R: Runtime>(
    app: &tauri::AppHandle<R>,
    causality_id: Option<String>,
    event: BladeEvent,
) {
    let _ = sender().send(SchedulerCommand::EmitEnvelope {
        emit: emitter_for(app),
        envelope: build_envelope(causality_id, event),
        queued_at: Instant::now(),
    });
}

pub fn emit_envelope<R: Runtime>(app: &tauri::AppHandle<R>, envelope: BladeEventEnvelope) {
    let _ = sender().send(SchedulerCommand::EmitEnvelope {
        emit: emitter_for(app),
        envelope,
        queued_at: Instant::now(),
    });
}

pub fn reset_chat_stream() {
    let _ = sender().send(SchedulerCommand::ResetChatStream);
}

/// Synchronously flushes all queued scheduler events so direct Tauri window
/// events (`chat-done`, `command-executed`, `tool-execution-completed`, etc.)
/// cannot overtake earlier-queued deltas or tool updates.
pub fn flush_now() {
    let (tx, rx) = mpsc::sync_channel(0);
    if sender().send(SchedulerCommand::Flush { reply: tx }).is_ok() {
        let _ = rx.recv_timeout(Duration::from_millis(250));
    }
}

/// Asynchronously flushes all queued scheduler events without blocking a Tokio
/// worker thread, waiting up to 5 seconds so terminal events (`chat-done`,
/// `request-confirmation`, `chat-error`) never overtake trailing queued deltas
/// even under heavy IPC bursts.
pub async fn flush_now_async() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    if sender()
        .send(SchedulerCommand::FlushAsync { reply: tx })
        .is_ok()
    {
        let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
    }
}

pub fn queue_chat_message_delta<R: Runtime>(
    app: &tauri::AppHandle<R>,
    message_id: String,
    causality_id: Option<String>,
    chunk: String,
) {
    let _ = sender().send(SchedulerCommand::QueueChatDelta {
        emit: emitter_for(app),
        causality_id,
        message_id,
        kind: ChatDeltaKind::Content,
        chunk,
        queued_at: Instant::now(),
    });
}

pub fn queue_chat_reasoning_delta<R: Runtime>(
    app: &tauri::AppHandle<R>,
    message_id: String,
    causality_id: Option<String>,
    chunk: String,
) {
    let _ = sender().send(SchedulerCommand::QueueChatDelta {
        emit: emitter_for(app),
        causality_id,
        message_id,
        kind: ChatDeltaKind::Reasoning,
        chunk,
        queued_at: Instant::now(),
    });
}

pub fn queue_terminal_output<R: Runtime>(
    app: &tauri::AppHandle<R>,
    terminal_id: &str,
    data: String,
) {
    let _ = sender().send(SchedulerCommand::QueueTerminalOutput {
        emit: emitter_for(app),
        terminal_id: terminal_id.to_string(),
        data,
        queued_at: Instant::now(),
    });
}

pub fn reset_terminal_stream(terminal_id: &str) {
    let _ = sender().send(SchedulerCommand::ResetTerminalStream {
        terminal_id: terminal_id.to_string(),
    });
}

pub fn queue_tool_update<R: Runtime>(
    app: &tauri::AppHandle<R>,
    causality_id: Option<String>,
    message_id: String,
    tool_call_id: String,
    status: String,
    result: Option<String>,
    tool_call: Option<ToolCall>,
) {
    let _ = sender().send(SchedulerCommand::QueueToolUpdate {
        emit: emitter_for(app),
        causality_id,
        message_id,
        tool_call_id,
        status,
        result,
        tool_call,
        queued_at: Instant::now(),
    });
}

pub fn queue_tool_activity(
    app: &tauri::AppHandle<impl Runtime>,
    tool_name: String,
    file_path: String,
    action: String,
    tool_call_id: Option<String>,
) {
    let _ = sender().send(SchedulerCommand::QueueToolActivity {
        emit: emitter_for(app),
        tool_name,
        file_path,
        action,
        tool_call_id,
        queued_at: Instant::now(),
    });
}

pub fn queue_refresh_explorer<R: Runtime>(app: &tauri::AppHandle<R>) {
    let _ = sender().send(SchedulerCommand::QueueExplorerRefresh {
        emit: refresh_emitter_for(app),
        queued_at: Instant::now(),
    });
}

pub fn metrics_snapshot() -> serde_json::Value {
    let (tx, rx) = mpsc::channel();
    if sender()
        .send(SchedulerCommand::MetricsSnapshot { reply: tx })
        .is_err()
    {
        return serde_json::json!({
            "available": false,
            "error": "scheduler unavailable",
        });
    }

    rx.recv_timeout(Duration::from_millis(250))
        .unwrap_or_else(|error| {
            serde_json::json!({
                "available": false,
                "error": format!("metrics snapshot failed: {}", error),
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn no_op_emit() -> EmitFn {
        Arc::new(|_| {})
    }

    #[test]
    fn chat_deltas_wait_for_the_chat_interval() {
        let mut state = SchedulerState::default();
        state
            .chat_seq_by_message
            .insert("assistant-1".to_string(), 1);

        handle_command(
            &mut state,
            SchedulerCommand::QueueChatDelta {
                emit: no_op_emit(),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                kind: ChatDeltaKind::Content,
                chunk: "batched words".to_string(),
                queued_at: Instant::now() - FRAME_FLUSH_INTERVAL,
            },
        );

        assert!(!should_flush_on_age(&state));
        if let Some(PendingChatEvent::Delta { queued_at, .. }) =
            state.pending_chat_events.front_mut()
        {
            *queued_at = Instant::now() - CHAT_FLUSH_INTERVAL;
        }
        assert!(should_flush_on_age(&state));
    }

    #[test]
    fn chat_deltas_and_tool_updates_preserve_exact_interleaved_order() {
        let emitted_events = Arc::new(Mutex::new(Vec::<BladeEvent>::new()));
        let recorded_events = Arc::clone(&emitted_events);
        let emit: EmitFn = Arc::new(move |transport| {
            let mut events = recorded_events.lock().expect("event collector lock");
            match transport {
                BladeEventTransport::Single(envelope) => events.push(envelope.event),
                BladeEventTransport::Batch(envelopes) => {
                    events.extend(envelopes.into_iter().map(|envelope| envelope.event));
                }
            }
        });
        let mut state = SchedulerState::default();
        let now = Instant::now();

        handle_command(
            &mut state,
            SchedulerCommand::QueueChatDelta {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                kind: ChatDeltaKind::Content,
                chunk: "Before tools ".to_string(),
                queued_at: now,
            },
        );
        handle_command(
            &mut state,
            SchedulerCommand::QueueChatDelta {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                kind: ChatDeltaKind::Content,
                chunk: "coalesced".to_string(),
                queued_at: now,
            },
        );
        handle_command(
            &mut state,
            SchedulerCommand::QueueToolUpdate {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                tool_call_id: "call-1".to_string(),
                status: "executing".to_string(),
                result: None,
                tool_call: Some(ToolCall {
                    id: "call-1".to_string(),
                    typ: "function".to_string(),
                    function: crate::protocol::ToolFunction {
                        name: "read_file".to_string(),
                        arguments: "{\"path\":\"a.rs\"}".to_string(),
                    },
                    status: Some("executing".to_string()),
                    result: None,
                }),
                queued_at: now,
            },
        );
        handle_command(
            &mut state,
            SchedulerCommand::QueueToolUpdate {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                tool_call_id: "call-2".to_string(),
                status: "executing".to_string(),
                result: None,
                tool_call: None,
                queued_at: now,
            },
        );
        // Rapid update to call-1 without intervening delta should coalesce
        // in-place while preserving tool_call and its position before call-2.
        handle_command(
            &mut state,
            SchedulerCommand::QueueToolUpdate {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                tool_call_id: "call-1".to_string(),
                status: "complete".to_string(),
                result: Some("ok".to_string()),
                tool_call: None,
                queued_at: now,
            },
        );
        handle_command(
            &mut state,
            SchedulerCommand::QueueChatDelta {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                kind: ChatDeltaKind::Content,
                chunk: "After tools".to_string(),
                queued_at: now,
            },
        );

        flush(&mut state, FlushReason::Manual);

        let events = emitted_events.lock().expect("event collector lock");
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            BladeEvent::Chat(ChatEvent::MessageDelta { chunk, seq: 0, .. })
                if chunk == "Before tools coalesced"
        ));
        assert!(matches!(
            &events[1],
            BladeEvent::Chat(ChatEvent::ToolUpdate {
                tool_call_id,
                status,
                result,
                tool_call,
                ..
            }) if tool_call_id == "call-1"
                && status == "complete"
                && result.as_deref() == Some("ok")
                && tool_call.is_some()
        ));
        assert!(matches!(
            &events[2],
            BladeEvent::Chat(ChatEvent::ToolUpdate { tool_call_id, .. })
                if tool_call_id == "call-2"
        ));
        assert!(matches!(
            &events[3],
            BladeEvent::Chat(ChatEvent::MessageDelta { chunk, seq: 1, .. })
                if chunk == "After tools"
        ));
    }

    #[test]
    fn oldest_non_chat_age_uses_oldest_item_not_newest() {
        let mut state = SchedulerState::default();
        handle_command(
            &mut state,
            SchedulerCommand::QueueToolUpdate {
                emit: no_op_emit(),
                causality_id: None,
                message_id: "assistant-1".to_string(),
                tool_call_id: "call-old".to_string(),
                status: "executing".to_string(),
                result: None,
                tool_call: None,
                queued_at: Instant::now() - FRAME_FLUSH_INTERVAL - Duration::from_millis(5),
            },
        );
        handle_command(
            &mut state,
            SchedulerCommand::QueueToolUpdate {
                emit: no_op_emit(),
                causality_id: None,
                message_id: "assistant-1".to_string(),
                tool_call_id: "call-new".to_string(),
                status: "executing".to_string(),
                result: None,
                tool_call: None,
                queued_at: Instant::now(),
            },
        );

        assert!(should_flush_on_age(&state));
    }

    #[test]
    fn non_chat_events_keep_the_low_latency_interval() {
        let mut state = SchedulerState::default();
        handle_command(
            &mut state,
            SchedulerCommand::QueueTerminalOutput {
                emit: no_op_emit(),
                terminal_id: "terminal-1".to_string(),
                data: "output".to_string(),
                queued_at: Instant::now() - FRAME_FLUSH_INTERVAL,
            },
        );

        assert!(should_flush_on_age(&state));
    }

    #[test]
    fn immediate_event_does_not_overtake_queued_chat_delta() {
        let emitted_events = Arc::new(Mutex::new(Vec::<BladeEvent>::new()));
        let recorded_events = Arc::clone(&emitted_events);
        let emit: EmitFn = Arc::new(move |transport| {
            let mut events = recorded_events.lock().expect("event collector lock");
            match transport {
                BladeEventTransport::Single(envelope) => events.push(envelope.event),
                BladeEventTransport::Batch(envelopes) => {
                    events.extend(envelopes.into_iter().map(|envelope| envelope.event));
                }
            }
        });
        let mut state = SchedulerState::default();

        handle_command(
            &mut state,
            SchedulerCommand::QueueChatDelta {
                emit: Arc::clone(&emit),
                causality_id: Some("assistant-1".to_string()),
                message_id: "assistant-1".to_string(),
                kind: ChatDeltaKind::Content,
                chunk: "final words".to_string(),
                queued_at: Instant::now(),
            },
        );
        handle_command(
            &mut state,
            SchedulerCommand::EmitEnvelope {
                emit,
                envelope: build_envelope(
                    None,
                    BladeEvent::Chat(ChatEvent::MessageCompleted {
                        id: "assistant-1".to_string(),
                    }),
                ),
                queued_at: Instant::now(),
            },
        );

        let events = emitted_events.lock().expect("event collector lock");
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            BladeEvent::Chat(ChatEvent::MessageDelta { id, chunk, .. })
                if id == "assistant-1" && chunk == "final words"
        ));
        assert!(matches!(
            &events[1],
            BladeEvent::Chat(ChatEvent::MessageCompleted { id }) if id == "assistant-1"
        ));
    }
}
