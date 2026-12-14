use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::local_index::{CodeReferenceIndex, ConversationIndex, LocalIndex, MomentIndex};
use crate::project_settings::get_zblade_dir;

/// Code reference within a message (stores reference, not actual code)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeReference {
    pub file: String,
    pub lines: (i32, i32),
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<CodeDiff>,
}

/// Diff information for code changes
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeDiff {
    #[serde(rename = "type")]
    pub diff_type: String,
    pub content: String,
}

/// A message in a conversation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: String,
    pub content: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_references: Vec<CodeReference>,
}

/// A moment (decision, pattern, solution) extracted from conversation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Moment {
    pub id: String,
    #[serde(rename = "type")]
    pub moment_type: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_references: Vec<CodeReference>,
    #[serde(default = "default_relevance")]
    pub relevance_score: f64,
}

fn default_relevance() -> f64 {
    0.5
}

/// Conversation metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(Default)]
pub struct ConversationMetadata {
    #[serde(default)]
    pub total_messages: i32,
    /// Absolute sequence of the first message present in this derived
    /// searchable projection.
    #[serde(default)]
    pub message_offset: i32,
    #[serde(default)]
    pub total_tokens: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models_used: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}


/// Full conversation artifact stored in .zblade/artifacts/conversations/
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationArtifact {
    pub version: String,
    pub conversation_id: String,
    pub project_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub title: String,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moments: Vec<Moment>,
    #[serde(default)]
    pub metadata: ConversationMetadata,
}

impl ConversationArtifact {
    pub fn new(conversation_id: String, project_id: String, title: String) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            version: "1.0".to_string(),
            conversation_id,
            project_id,
            created_at: now.clone(),
            updated_at: now,
            title,
            messages: Vec::new(),
            moments: Vec::new(),
            metadata: ConversationMetadata::default(),
        }
    }

    pub fn add_message(&mut self, message: Message) {
        self.messages.push(message);
        self.metadata.total_messages = self.messages.len() as i32;
        self.updated_at = chrono::Utc::now().to_rfc3339();
    }
}

/// Local artifact store for a project
pub struct LocalArtifactStore {
    project_path: PathBuf,
}

impl LocalArtifactStore {
    pub fn new(project_path: &Path) -> Self {
        Self {
            project_path: project_path.to_path_buf(),
        }
    }

    fn conversations_dir(&self) -> PathBuf {
        get_zblade_dir(&self.project_path)
            .join("artifacts")
            .join("conversations")
    }

    fn moments_dir(&self) -> PathBuf {
        get_zblade_dir(&self.project_path)
            .join("artifacts")
            .join("moments")
    }

    fn validate_artifact_id(id: &str) -> Result<(), String> {
        if id.is_empty()
            || id == "."
            || id == ".."
            || id.contains("..")
            || id.contains('/')
            || id.contains('\\')
            || id.contains('\0')
        {
            return Err(format!("Invalid artifact ID: {}", id));
        }
        Ok(())
    }

    fn conversation_path(&self, id: &str) -> Result<PathBuf, String> {
        Self::validate_artifact_id(id)?;
        let dir = self.conversations_dir();
        let candidate = dir.join(format!("{}.json", id));
        if candidate.parent() != Some(dir.as_path()) {
            return Err(format!("Invalid conversation path for ID: {}", id));
        }
        Ok(candidate)
    }

    /// Test-only accessor for the conversations directory path.
    #[doc(hidden)]
    pub fn conversations_dir_test(&self) -> PathBuf {
        self.conversations_dir()
    }

    fn moment_path(&self, id: &str) -> Result<PathBuf, String> {
        Self::validate_artifact_id(id)?;
        let dir = self.moments_dir();
        let candidate = dir.join(format!("{}.json", id));
        if candidate.parent() != Some(dir.as_path()) {
            return Err(format!("Invalid moment path for ID: {}", id));
        }
        Ok(candidate)
    }

    /// Save a conversation artifact to disk and update the index
    pub fn save_conversation(&self, artifact: &ConversationArtifact) -> Result<(), String> {
        // Ensure directory exists
        let dir = self.conversations_dir();
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create conversations directory: {}", e))?;

        // Write JSON file
        let path = self.conversation_path(&artifact.conversation_id)?;
        let json = serde_json::to_string(artifact)
            .map_err(|e| format!("Failed to serialize conversation: {}", e))?;
        crate::conversation_store::atomic_write(&path, json.as_bytes())?;

        // Update SQLite index in a single atomic transaction
        let mut index = LocalIndex::open(&self.project_path)
            .map_err(|e| format!("Failed to open index: {}", e))?;

        let conv_index = ConversationIndex {
            id: artifact.conversation_id.clone(),
            project_id: artifact.project_id.clone(),
            title: artifact.title.clone(),
            created_at: artifact.created_at.clone(),
            updated_at: artifact.updated_at.clone(),
            message_count: artifact.metadata.total_messages,
            tags: artifact.metadata.tags.clone(),
            artifact_path: path.to_string_lossy().to_string(),
        };

        let mut code_refs = Vec::new();
        for msg in &artifact.messages {
            for code_ref in &msg.code_references {
                code_refs.push(CodeReferenceIndex {
                    id: 0,
                    conversation_id: artifact.conversation_id.clone(),
                    message_id: msg.id.clone(),
                    file_path: code_ref.file.clone(),
                    start_line: code_ref.lines.0,
                    end_line: code_ref.lines.1,
                    context: code_ref.context.clone(),
                    created_at: msg.timestamp.clone(),
                });
            }
        }

        let mut moments = Vec::with_capacity(artifact.moments.len());
        for moment in &artifact.moments {
            let moment_file_path = self.moment_path(&moment.id)?;
            moments.push(MomentIndex {
                id: moment.id.clone(),
                conversation_id: artifact.conversation_id.clone(),
                moment_type: moment.moment_type.clone(),
                content: moment.content.clone(),
                context: moment.context.clone(),
                tags: moment.tags.clone(),
                created_at: moment.timestamp.clone(),
                relevance_score: moment.relevance_score,
                artifact_path: moment_file_path.to_string_lossy().to_string(),
            });
        }

        index
            .save_conversation_index(&conv_index, &code_refs, &moments)
            .map_err(|e| format!("Failed to update index: {}", e))?;

        Ok(())
    }

    /// Load a conversation artifact from disk
    pub fn load_conversation(&self, id: &str) -> Result<ConversationArtifact, String> {
        let path = self.conversation_path(id)?;

        if !path.exists() {
            return Err(format!("Conversation not found: {}", id));
        }

        let content =
            fs::read_to_string(&path).map_err(|e| format!("Failed to read conversation: {}", e))?;

        serde_json::from_str(&content).map_err(|e| format!("Failed to parse conversation: {}", e))
    }

    /// Delete a conversation artifact and remove from index
    pub fn delete_conversation(&self, id: &str) -> Result<(), String> {
        let path = self.conversation_path(id)?;

        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("Failed to delete conversation file: {}", e))?;
        }

        // Remove from index
        let index = LocalIndex::open(&self.project_path)
            .map_err(|e| format!("Failed to open index: {}", e))?;

        index
            .delete_conversation(id)
            .map_err(|e| format!("Failed to remove from index: {}", e))?;

        Ok(())
    }

    /// List all conversations from the index
    pub fn list_conversations(&self) -> Result<Vec<ConversationIndex>, String> {
        let index = LocalIndex::open(&self.project_path)
            .map_err(|e| format!("Failed to open index: {}", e))?;

        index
            .list_conversations()
            .map_err(|e| format!("Failed to list conversations: {}", e))
    }

    /// Search moments using full-text search
    pub fn search_moments(&self, query: &str, limit: i32) -> Result<Vec<MomentIndex>, String> {
        let index = LocalIndex::open(&self.project_path)
            .map_err(|e| format!("Failed to open index: {}", e))?;

        index
            .search_moments(query, limit)
            .map_err(|e| format!("Failed to search moments: {}", e))
    }

    /// Get code references for a file
    pub fn get_file_references(&self, file_path: &str) -> Result<Vec<CodeReferenceIndex>, String> {
        let index = LocalIndex::open(&self.project_path)
            .map_err(|e| format!("Failed to open index: {}", e))?;

        index
            .get_references_for_file(file_path)
            .map_err(|e| format!("Failed to get file references: {}", e))
    }
}

/// Resolve a code reference to actual file content
pub fn resolve_code_reference(
    project_path: &Path,
    code_ref: &CodeReference,
) -> Result<String, String> {
    let file_path =
        crate::tools::validate_path_under_workspace(project_path, Path::new(&code_ref.file))?;

    if !file_path.exists() {
        return Err(format!("File not found: {}", code_ref.file));
    }

    let content =
        fs::read_to_string(&file_path).map_err(|e| format!("Failed to read file: {}", e))?;

    let lines: Vec<&str> = content.lines().collect();
    if code_ref.lines.0 <= 0 || code_ref.lines.1 < code_ref.lines.0 {
        return Err(format!(
            "Invalid line range ({}, {}) for {}",
            code_ref.lines.0, code_ref.lines.1, code_ref.file
        ));
    }
    let start = code_ref.lines.0.saturating_sub(1).max(0) as usize;
    let end = (code_ref.lines.1.max(0) as usize).min(lines.len());

    if start >= lines.len() || start >= end {
        return Err(format!(
            "Line range ({}, {}) out of range (file has {} lines)",
            code_ref.lines.0,
            code_ref.lines.1,
            lines.len()
        ));
    }

    let slice = lines
        .get(start..end)
        .ok_or_else(|| format!("Invalid line slice {}..{}", start, end))?;
    Ok(slice.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_conversation_artifact_creation() {
        let artifact = ConversationArtifact::new(
            "conv_123".to_string(),
            "proj_456".to_string(),
            "Test Conversation".to_string(),
        );

        assert_eq!(artifact.version, "1.0");
        assert_eq!(artifact.conversation_id, "conv_123");
        assert!(artifact.messages.is_empty());
    }

    #[test]
    fn test_add_message() {
        let mut artifact = ConversationArtifact::new(
            "conv_123".to_string(),
            "proj_456".to_string(),
            "Test".to_string(),
        );

        let msg = Message {
            id: "msg_001".to_string(),
            role: "user".to_string(),
            content: "Hello".to_string(),
            timestamp: "2026-01-17T14:00:00Z".to_string(),
            code_references: vec![],
        };

        artifact.add_message(msg);

        assert_eq!(artifact.messages.len(), 1);
        assert_eq!(artifact.metadata.total_messages, 1);
    }

    #[test]
    fn test_save_and_load_conversation() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();

        // Initialize .zblade directory
        crate::project_settings::init_zblade_dir(project_path).unwrap();

        let store = LocalArtifactStore::new(project_path);

        let mut artifact = ConversationArtifact::new(
            "conv_test".to_string(),
            "proj_test".to_string(),
            "Test Conversation".to_string(),
        );

        artifact.add_message(Message {
            id: "msg_001".to_string(),
            role: "user".to_string(),
            content: "How do I implement auth?".to_string(),
            timestamp: "2026-01-17T14:00:00Z".to_string(),
            code_references: vec![CodeReference {
                file: "src/auth.ts".to_string(),
                lines: (10, 25),
                git_hash: None,
                context: Some("Authentication module".to_string()),
                diff: None,
            }],
        });

        // Save
        store.save_conversation(&artifact).unwrap();

        // Load
        let loaded = store.load_conversation("conv_test").unwrap();
        assert_eq!(loaded.title, "Test Conversation");
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(loaded.messages[0].code_references.len(), 1);

        // List
        let all = store.list_conversations().unwrap();
        assert_eq!(all.len(), 1);

        // Delete
        store.delete_conversation("conv_test").unwrap();
        let result = store.load_conversation("conv_test");
        assert!(result.is_err());
    }

    #[test]
    fn test_resolve_code_reference() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();

        // Create a test file
        let test_file = project_path.join("test.rs");
        fs::write(&test_file, "line 1\nline 2\nline 3\nline 4\nline 5").unwrap();

        let code_ref = CodeReference {
            file: "test.rs".to_string(),
            lines: (2, 4),
            git_hash: None,
            context: None,
            diff: None,
        };

        let content = resolve_code_reference(project_path, &code_ref).unwrap();
        assert_eq!(content, "line 2\nline 3\nline 4");
    }

    #[test]
    fn save_conversation_is_transactional_and_idempotent_across_resaves() {
        let temp = tempdir().unwrap();
        let project_path = temp.path();
        crate::project_settings::init_zblade_dir(project_path).unwrap();

        let store = LocalArtifactStore::new(project_path);
        let mut artifact = ConversationArtifact::new(
            "conv_txn".to_string(),
            "proj_txn".to_string(),
            "Transactional Save".to_string(),
        );
        artifact.add_message(Message {
            id: "msg_1".to_string(),
            role: "assistant".to_string(),
            content: "Updated src/app.ts:12-20".to_string(),
            timestamp: "2026-05-03T12:00:00Z".to_string(),
            code_references: vec![CodeReference {
                file: "src/app.ts".to_string(),
                lines: (12, 20),
                git_hash: None,
                context: Some("Initial context".to_string()),
                diff: None,
            }],
        });
        artifact.moments.push(Moment {
            id: "mom_1".to_string(),
            moment_type: "decision".to_string(),
            content: "Use single SQLite transaction".to_string(),
            context: Some("End-of-turn persistence".to_string()),
            message_id: Some("msg_1".to_string()),
            tags: vec!["sqlite".to_string()],
            code_references: vec![],
            timestamp: "2026-05-03T12:00:00Z".to_string(),
            relevance_score: 0.9,
        });

        store.save_conversation(&artifact).unwrap();
        // Update context and re-save: must update in place without duplicating code_references.
        artifact.messages[0].code_references[0].context = Some("Refined context".to_string());
        store.save_conversation(&artifact).unwrap();

        let index = LocalIndex::open(project_path).unwrap();
        let refs = index.get_references_for_conversation("conv_txn").unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].context.as_deref(), Some("Refined context"));

        let moments = index.search_moments("transaction", 10).unwrap();
        assert_eq!(moments.len(), 1);
        assert_eq!(moments[0].id, "mom_1");
    }

    #[test]
    fn test_resolve_code_reference_rejects_invalid_ranges_and_escapes() {
        let outer = tempdir().unwrap();
        let workspace = outer.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("test.rs"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
        fs::write(outer.path().join("outside.txt"), "secret\n").unwrap();

        let inverted = CodeReference {
            file: "test.rs".to_string(),
            lines: (4, 2),
            git_hash: None,
            context: None,
            diff: None,
        };
        assert!(resolve_code_reference(&workspace, &inverted).is_err());

        let negative = CodeReference {
            file: "test.rs".to_string(),
            lines: (1, -1),
            git_hash: None,
            context: None,
            diff: None,
        };
        assert!(resolve_code_reference(&workspace, &negative).is_err());

        let escape_rel = CodeReference {
            file: "../outside.txt".to_string(),
            lines: (1, 1),
            git_hash: None,
            context: None,
            diff: None,
        };
        assert!(resolve_code_reference(&workspace, &escape_rel).is_err());

        let valid = CodeReference {
            file: "test.rs".to_string(),
            lines: (2, 3),
            git_hash: None,
            context: None,
            diff: None,
        };
        assert_eq!(resolve_code_reference(&workspace, &valid).unwrap(), "l2\nl3");

        let store = LocalArtifactStore::new(&workspace);
        assert!(store.load_conversation("../other").is_err());
        assert!(store.delete_conversation("../other").is_err());
        assert!(store.load_conversation("nested/id").is_err());
    }
}
