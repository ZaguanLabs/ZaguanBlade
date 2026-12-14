use crate::protocol::{ChatMessage, ChatRole, OpenAiMessage, ToolCall};

use crate::conversation_store::{generate_title, ConversationMetadata, StoredConversation};
use chrono::Utc;
use uuid::Uuid;

#[derive(Clone)]
pub struct ConversationHistory {
    messages: Vec<ChatMessage>,
    /// Absolute sequence of `messages[0]` in the persisted conversation.
    ///
    /// Loaded conversations retain only a bounded tail in memory. New
    /// conversations use zero.
    storage_offset: usize,
    /// Earliest absolute message sequence modified since the last successful
    /// persistence. Prevents incremental tail saves from skipping edited or
    /// truncated sequences when the total message count returns to `old_count`.
    dirty_from_sequence: Option<usize>,
    pub metadata: ConversationMetadata,
}

impl Default for ConversationHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl ConversationHistory {
    pub fn new() -> Self {
        Self {
            messages: Vec::new(),
            storage_offset: 0,
            dirty_from_sequence: None,
            metadata: ConversationMetadata {
                id: Uuid::new_v4().to_string(),
                title: "New Conversation".to_string(),
                created_at: Utc::now(),
                updated_at: Utc::now(),
                model_id: "claude-sonnet".to_string(), // Default
                message_count: 0,
                session_id: None,
                planning_mode: None,
                runtime_mode: None,
                mode_source: None,
                format_version: None,
                execution: None,
            },
        }
    }

    pub fn get_messages(&self) -> Vec<ChatMessage> {
        self.messages.clone()
    }

    /// Return a slice of messages without cloning the entire vector.
    /// The caller receives references; use this for read-only access.
    pub fn messages_ref(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// Return a page of messages (zero-indexed `offset`, up to `limit` items).
    /// Clones only the returned page, not the full history.
    pub fn get_messages_page(&self, offset: usize, limit: usize) -> Vec<ChatMessage> {
        let start = offset.min(self.messages.len());
        let end = (start + limit).min(self.messages.len());
        self.messages[start..end].to_vec()
    }

    /// Return metadata without cloning the full conversation.
    pub fn metadata(&self) -> &ConversationMetadata {
        &self.metadata
    }

    pub fn storage_offset(&self) -> usize {
        self.storage_offset
    }

    pub fn absolute_len(&self) -> usize {
        self.storage_offset.saturating_add(self.messages.len())
    }

    pub fn dirty_from_sequence(&self) -> Option<usize> {
        self.dirty_from_sequence
    }

    fn mark_dirty_from(&mut self, abs_sequence: usize) {
        self.dirty_from_sequence = Some(
            self.dirty_from_sequence
                .map_or(abs_sequence, |prev| prev.min(abs_sequence)),
        );
    }

    pub fn mark_dirty_metadata(&mut self) {
        if self.dirty_from_sequence.is_none() {
            self.dirty_from_sequence = Some(self.absolute_len());
        }
    }

    pub fn mark_saved(&mut self) {
        self.dirty_from_sequence = None;
    }

    pub fn push_rollback_point(&self) -> (usize, String, chrono::DateTime<Utc>, Option<usize>) {
        (
            self.messages.len(),
            self.metadata.title.clone(),
            self.metadata.updated_at,
            self.dirty_from_sequence,
        )
    }

    pub fn restore_push_rollback_point(
        &mut self,
        rollback: (usize, String, chrono::DateTime<Utc>, Option<usize>),
    ) {
        let (prev_len, prev_title, prev_updated_at, prev_dirty) = rollback;
        self.messages.truncate(prev_len);
        self.metadata.title = prev_title;
        self.metadata.message_count = self.absolute_len();
        self.metadata.updated_at = prev_updated_at;
        self.dirty_from_sequence = prev_dirty;
    }

    pub fn push(&mut self, message: ChatMessage) {
        // Update title from first user message
        if self.messages.is_empty() && message.role == ChatRole::User {
            self.metadata.title = generate_title(&message.content);
        }

        let seq = self.absolute_len();
        self.messages.push(message);
        self.metadata.message_count = self.absolute_len();
        self.metadata.updated_at = Utc::now();
        self.mark_dirty_from(seq);
    }

    pub fn last(&self) -> Option<&ChatMessage> {
        self.messages.last()
    }

    pub fn last_mut(&mut self) -> Option<&mut ChatMessage> {
        if !self.messages.is_empty() {
            let seq = self.absolute_len().saturating_sub(1);
            self.mark_dirty_from(seq);
        }
        self.messages.last_mut()
    }

    pub fn last_assistant(&self) -> Option<&ChatMessage> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == ChatRole::Assistant)
    }

    pub fn last_assistant_mut(&mut self) -> Option<&mut ChatMessage> {
        let idx = self
            .messages
            .iter()
            .rposition(|m| m.role == ChatRole::Assistant)?;
        let abs_seq = self.storage_offset.saturating_add(idx);
        self.mark_dirty_from(abs_seq);
        self.messages.get_mut(idx)
    }

    pub fn update_tool_call_status(
        &mut self,
        results: &[(ToolCall, crate::tools::ToolResult)],
    ) -> Option<ChatMessage> {
        self.update_tool_call_status_with_truncation(results, false)
    }

    /// RFC: Large Tool Result Handling - Update tool call status with optional truncation
    pub fn update_tool_call_status_with_truncation(
        &mut self,
        results: &[(ToolCall, crate::tools::ToolResult)],
        truncate: bool,
    ) -> Option<ChatMessage> {
        let deltas = self.update_tool_call_status_deltas(results, truncate);
        let last_updated_id = deltas.last().map(|(id, _)| id.as_str())?;
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == ChatRole::Assistant && m.id.as_deref() == Some(last_updated_id))
            .cloned()
    }

    /// Update tool call status/result in assistant messages and return only the
    /// changed `(assistant_message_id, updated_tool_calls)` deltas in arrival order.
    pub fn update_tool_call_status_deltas(
        &mut self,
        results: &[(ToolCall, crate::tools::ToolResult)],
        truncate: bool,
    ) -> Vec<(String, Vec<ToolCall>)> {
        let mut updates: Vec<(String, Vec<ToolCall>)> = Vec::new();
        let mut earliest_modified_idx: Option<usize> = None;
        for (call, result) in results {
            for (idx, msg) in self.messages.iter_mut().enumerate().rev() {
                if msg.role != ChatRole::Assistant {
                    continue;
                }
                let mut updated_call: Option<ToolCall> = None;
                let mut matched = false;
                if let Some(ref mut tool_calls) = msg.tool_calls {
                    for tc in tool_calls.iter_mut() {
                        if tc.id == call.id {
                            let new_status = Some(if result.success {
                                "complete".to_string()
                            } else if result.skipped {
                                "skipped".to_string()
                            } else {
                                "error".to_string()
                            });
                            // RFC: Large Tool Result Handling - truncate in local mode
                            let new_result = Some(if call.function.name.starts_with("mcp_") {
                                result.content.clone()
                            } else if truncate {
                                result.to_tool_content_truncated_for_tool(&call.function.name)
                            } else {
                                result.to_tool_content_for_tool(&call.function.name)
                            });
                            let changed = tc.status != new_status || tc.result != new_result;
                            tc.status = new_status;
                            tc.result = new_result;
                            if changed {
                                updated_call = Some(tc.clone());
                                earliest_modified_idx = Some(
                                    earliest_modified_idx
                                        .map_or(idx, |prev| prev.min(idx)),
                                );
                            }
                            matched = true;
                            break;
                        }
                    }
                }
                if matched {
                    if let Some(tc) = updated_call {
                        let msg_id = msg.id.clone().unwrap_or_else(|| "unknown".to_string());
                        if let Some((_, existing_calls)) =
                            updates.iter_mut().find(|(id, _)| id == &msg_id)
                        {
                            existing_calls.push(tc);
                        } else {
                            updates.push((msg_id, vec![tc]));
                        }
                    }
                    break;
                }
            }
        }
        if let Some(idx) = earliest_modified_idx {
            let abs_seq = self.storage_offset.saturating_add(idx);
            self.mark_dirty_from(abs_seq);
        }
        updates
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn clear(&mut self) {
        self.messages.clear();
        self.storage_offset = 0;
        self.metadata.message_count = 0;
        self.metadata.updated_at = Utc::now();
        self.mark_dirty_from(0);
    }

    pub fn truncate(&mut self, len: usize) {
        self.messages.truncate(len);
        self.metadata.message_count = self.absolute_len();
        self.metadata.updated_at = Utc::now();
        let new_abs = self.absolute_len();
        self.mark_dirty_from(new_abs);
    }

    /// Truncate using an absolute sequence length (accounting for `storage_offset`).
    pub fn truncate_to_absolute(&mut self, abs_len: usize) -> Result<(), String> {
        if abs_len < self.storage_offset {
            return Err(format!(
                "Cannot truncate conversation to {} messages; in-memory window starts at {}",
                abs_len, self.storage_offset
            ));
        }
        if abs_len > self.absolute_len() {
            return Err(format!(
                "Cannot truncate conversation to {} messages; current length is {}",
                abs_len,
                self.absolute_len()
            ));
        }
        self.truncate(abs_len - self.storage_offset);
        Ok(())
    }

    pub fn get(&self, index: usize) -> Option<&ChatMessage> {
        self.messages.get(index)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, ChatMessage> {
        self.messages.iter()
    }

    /// Build API messages from history with model-specific filtering
    pub fn build_api_messages(
        &self,
        system_prompt: String,
        model: &str,
        exclude_last_assistant: bool,
    ) -> Vec<OpenAiMessage> {
        let mut messages = vec![OpenAiMessage {
            role: "system".to_string(),
            content: Some(system_prompt),
            tool_calls: None,
            tool_call_id: None,
        }];

        let is_qwen = model.to_lowercase().contains("qwen");

        let take_len = if exclude_last_assistant && !self.messages.is_empty() {
            if self.messages[self.messages.len() - 1].role == ChatRole::Assistant {
                self.messages.len() - 1
            } else {
                self.messages.len()
            }
        } else {
            self.messages.len()
        };

        messages.extend(
            self.messages
                .iter()
                .take(take_len)
                .filter(|m| m.role != ChatRole::System)
                .filter(|m| {
                    match m.role {
                        ChatRole::User | ChatRole::Tool => true,
                        ChatRole::Assistant => {
                            // For Qwen: filter out empty assistant messages
                            // For others: keep all assistant messages with content or reasoning
                            if is_qwen {
                                let has_content = !m.content.trim().is_empty();
                                let has_reasoning = m
                                    .reasoning
                                    .as_ref()
                                    .map(|r| !r.trim().is_empty())
                                    .unwrap_or(false);
                                has_content || has_reasoning
                            } else {
                                !m.content.trim().is_empty()
                                    || m.reasoning
                                        .as_ref()
                                        .map(|r| !r.trim().is_empty())
                                        .unwrap_or(false)
                            }
                        }
                        ChatRole::System => false,
                    }
                })
                .map(|m| OpenAiMessage {
                    role: match m.role {
                        ChatRole::User => "user".to_string(),
                        ChatRole::Assistant => "assistant".to_string(),
                        ChatRole::System => "system".to_string(),
                        ChatRole::Tool => "tool".to_string(),
                    },
                    content: {
                        let mut c = String::new();
                        if let Some(r) = &m.reasoning {
                            if !r.is_empty() {
                                c.push_str("<think>");
                                c.push_str(r);
                                c.push_str("</think>\n");
                            }
                        }
                        let effective_content = if m.role == ChatRole::User {
                            m.backend_content.as_deref().unwrap_or(&m.content)
                        } else {
                            &m.content
                        };
                        c.push_str(effective_content);
                        Some(c)
                    },
                    tool_calls: None,
                    tool_call_id: m.tool_call_id.clone(),
                }),
        );

        messages
    }

    /// Create from StoredConversation
    pub fn from_stored(stored: StoredConversation) -> Self {
        Self {
            metadata: stored.metadata,
            messages: stored.messages.into_iter().map(|m| m.into()).collect(),
            storage_offset: 0,
            dirty_from_sequence: None,
        }
    }

    /// Create a history backed by a bounded persisted tail.
    pub fn from_persisted_page(
        metadata: ConversationMetadata,
        messages: Vec<ChatMessage>,
        storage_offset: usize,
    ) -> Self {
        Self {
            metadata,
            messages,
            storage_offset,
            dirty_from_sequence: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ToolFunction;
    use crate::tools::ToolResult;

    fn make_tool_call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            typ: "function".to_string(),
            function: ToolFunction {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
            status: Some("executing".to_string()),
            result: None,
        }
    }

    #[test]
    fn update_tool_call_status_deltas_targets_earlier_assistant_and_emits_only_changes() {
        let mut history = ConversationHistory::new();

        let mut assistant_1 = ChatMessage::new(ChatRole::Assistant, "First step".to_string());
        assistant_1.id = Some("assistant-1".to_string());
        assistant_1.tool_calls = Some(vec![
            make_tool_call("tc-1", "read_file"),
            make_tool_call("tc-2", "grep_search"),
        ]);
        history.push(assistant_1);

        let mut assistant_2 = ChatMessage::new(ChatRole::Assistant, "Second step".to_string());
        assistant_2.id = Some("assistant-2".to_string());
        assistant_2.tool_calls = Some(vec![make_tool_call("tc-3", "write_file")]);
        history.push(assistant_2);

        let result_1 = ToolResult {
            success: true,
            content: "file contents".to_string(),
            error: None,
            skipped: false,
        };

        // Update a tool call in the earlier assistant message; must not stop on assistant-2
        // and must emit only tc-1 (not untouched tc-2 or tc-3).
        let deltas = history
            .update_tool_call_status_deltas(&[(make_tool_call("tc-1", "read_file"), result_1.clone())], false);
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0].0, "assistant-1");
        assert_eq!(deltas[0].1.len(), 1);
        assert_eq!(deltas[0].1[0].id, "tc-1");
        assert_eq!(deltas[0].1[0].status.as_deref(), Some("complete"));

        // Re-applying identical result emits zero deltas (prevents duplicate IPC).
        let duplicate_deltas = history
            .update_tool_call_status_deltas(&[(make_tool_call("tc-1", "read_file"), result_1)], false);
        assert!(duplicate_deltas.is_empty());

        // Updating tc-2 (assistant-1) and tc-3 (assistant-2) emits grouped deltas without re-emitting tc-1.
        let result_2 = ToolResult {
            success: false,
            content: String::new(),
            error: Some("not found".to_string()),
            skipped: false,
        };
        let result_3 = ToolResult {
            success: true,
            content: "written".to_string(),
            error: None,
            skipped: false,
        };
        let multi_deltas = history.update_tool_call_status_deltas(
            &[
                (make_tool_call("tc-2", "grep_search"), result_2),
                (make_tool_call("tc-3", "write_file"), result_3),
            ],
            false,
        );
        assert_eq!(multi_deltas.len(), 2);
        assert_eq!(multi_deltas[0].0, "assistant-1");
        assert_eq!(multi_deltas[0].1.len(), 1);
        assert_eq!(multi_deltas[0].1[0].id, "tc-2");
        assert_eq!(multi_deltas[0].1[0].status.as_deref(), Some("error"));
        assert_eq!(multi_deltas[1].0, "assistant-2");
        assert_eq!(multi_deltas[1].1.len(), 1);
        assert_eq!(multi_deltas[1].1[0].id, "tc-3");
        assert_eq!(multi_deltas[1].1[0].status.as_deref(), Some("complete"));
    }
}
