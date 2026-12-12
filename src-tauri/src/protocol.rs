use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatImage {
    pub data: String,
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMention {
    pub kind: String,
    pub path: String,
    pub is_dir: bool,
}

/// Provenance of an MCP resource attached to a user message. The attached
/// text lives in `backend_content` only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatResource {
    pub server: String,
    pub name: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub bytes: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessageBlock {
    Text { id: String, content: String },
    Reasoning { id: String, content: String },
    ToolCall { id: String },
    CommandExecution { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: Option<String>,
    pub role: ChatRole,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ChatImage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<Vec<ChatResource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions: Option<Vec<ChatMention>>,
    pub reasoning: Option<String>,
    pub tool_call_id: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<ProgressInfo>,
    // Separate content before and after tool execution
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_before_tools: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_after_tools: Option<String>,
    /// Chronological ordered display blocks persisted so reloaded history
    /// reproduces multi-step reasoning/text/tool interleaving faithfully.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<MessageBlock>>,
    /// What an ACP agent reported during this turn. Display only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_activity: Option<crate::integrations::acp_session::AgentActivity>,
}

impl ChatMessage {
    pub fn new(role: ChatRole, content: String) -> Self {
        Self {
            id: Some(Uuid::new_v4().to_string()),
            role,
            content,
            backend_content: None,
            images: None,
            resources: None,
            mentions: None,
            reasoning: None,
            tool_call_id: None,
            tool_calls: None,
            progress: None,
            content_before_tools: None,
            content_after_tools: None,
            blocks: None,
            agent_activity: None,
        }
    }

    /// Append a streamed text chunk in strict chronological order.
    pub fn append_text_block(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let blocks = self.blocks.get_or_insert_with(Vec::new);
        if let Some(MessageBlock::Text { content, .. }) = blocks.last_mut() {
            content.push_str(chunk);
            return;
        }
        if chunk.trim().is_empty() {
            return;
        }
        blocks.push(MessageBlock::Text {
            id: Uuid::new_v4().to_string(),
            content: chunk.to_string(),
        });
    }

    /// Append a streamed reasoning chunk in strict chronological order.
    pub fn append_reasoning_block(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let blocks = self.blocks.get_or_insert_with(Vec::new);
        if let Some(MessageBlock::Reasoning { content, .. }) = blocks.last_mut() {
            content.push_str(chunk);
            return;
        }
        blocks.push(MessageBlock::Reasoning {
            id: Uuid::new_v4().to_string(),
            content: chunk.to_string(),
        });
    }

    /// Append a tool call marker in strict chronological order.
    pub fn append_tool_call_block(&mut self, tool_call_id: &str, tool_name: &str) {
        if tool_name == "todo_write" {
            return;
        }
        let blocks = self.blocks.get_or_insert_with(Vec::new);
        if blocks.iter().any(|block| {
            matches!(block, MessageBlock::ToolCall { id } if id == tool_call_id)
        }) {
            return;
        }
        blocks.push(MessageBlock::ToolCall {
            id: tool_call_id.to_string(),
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressInfo {
    pub message: String,
    pub stage: String,
    pub percent: i32,
}

/// Todo item for task progress (from zcoderd)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub active_form: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub session_id: String,
    pub approval_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub source: Option<String>,
    pub rule_name: Option<String>,
    pub message: Option<String>,
    pub decision: Option<String>,
}

pub enum ChatEvent {
    Session {
        session_id: String,
        model: String,
        planning_mode: Option<bool>,
        runtime_mode: Option<String>,
        mode_source: Option<String>,
    },
    Chunk(String),
    ReasoningChunk(String),
    Research {
        content: String,
        suggested_name: String,
    },
    ToolCalls(Vec<ToolCall>),
    TodoUpdated(Vec<TodoItem>),
    Progress {
        message: String,
        stage: String,
        percent: i32,
    },
    ToolActivity(ToolActivityPayload),
    CognitiveInterrupt(CognitiveInterruptPayload),
    ApprovalRequest(ApprovalRequest),
    Done {
        finish_reason: String,
    },
    Error(String),
    /// Context length exceeded error with recovery information (RFC: Context Length Recovery)
    ContextLengthExceeded {
        message: String,
        token_count: Option<u64>,
        max_tokens: Option<u64>,
        excess: Option<u64>,
        recoverable: bool,
        recovery_hint: Option<String>,
    },
    /// Message too large error - response exceeded WebSocket message size limit
    MessageTooLarge {
        message: String,
        recovery_hint: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolActivityPayload {
    pub tool_name: String,
    pub file_path: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CognitiveInterruptPayload {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_action_type: Option<String>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleared_by_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_count: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub typ: String,
    pub function: ToolFunction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ToolCallDelta {
    #[serde(default)]
    pub index: usize,
    pub id: Option<String>,
    #[serde(rename = "type")]
    pub typ: Option<String>,
    pub function: Option<ToolFunctionDelta>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ToolFunctionDelta {
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<OpenAiMessage>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct OpenAiMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StreamChunk {
    pub choices: Vec<StreamChoice>,
}

#[derive(Debug, Deserialize)]
pub struct StreamChoice {
    pub delta: StreamDelta,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StreamDelta {
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallDelta>,
}
