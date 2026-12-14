use serde::{Deserialize, Serialize};
use similar::{Algorithm, TextDiff};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::history::HistoryService;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UncommittedChange {
    pub id: String,
    pub file_path: PathBuf,
    pub snapshot_id: String,
    pub unified_diff: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub timestamp: u64,
    #[serde(default)]
    pub file_modified_ms: Option<u64>,
}

pub struct UncommittedChangeTracker {
    changes: Mutex<HashMap<String, UncommittedChange>>,
}

impl UncommittedChangeTracker {
    pub fn new() -> Self {
        Self {
            changes: Mutex::new(HashMap::new()),
        }
    }

    pub fn track(&self, change: UncommittedChange) {
        let mut changes = self.changes.lock().unwrap();
        let file_path = change.file_path.clone();

        // Keep one canonical tracked change per file. If the same file is edited
        // multiple times, we replace the previous entry with the newest cumulative
        // representation rather than keeping multiple stale entries.
        changes.retain(|_, existing| existing.file_path != file_path);
        changes.insert(change.id.clone(), change);
    }

    pub fn get(&self, id: &str) -> Option<UncommittedChange> {
        let changes = self.changes.lock().unwrap();
        changes.get(id).cloned()
    }

    pub fn get_by_path(&self, path: &PathBuf) -> Option<UncommittedChange> {
        let changes = self.changes.lock().unwrap();
        changes.values().find(|c| &c.file_path == path).cloned()
    }

    pub fn get_all(&self) -> Vec<UncommittedChange> {
        let changes = self.changes.lock().unwrap();
        let mut result: Vec<_> = changes.values().cloned().collect();
        result.sort_by_key(|a| a.timestamp);
        result
    }

    pub fn replace_all(&self, incoming: Vec<UncommittedChange>) {
        let mut changes = self.changes.lock().unwrap();
        changes.clear();
        for change in incoming {
            changes.insert(change.id.clone(), change);
        }
    }

    /// Conditionally updates a tracked change only if the stored entry still
    /// matches `expected_snapshot_id` and `expected_timestamp`, preventing a
    /// stale background refresh from clobbering newer edits or resurrecting
    /// accepted/rejected changes.
    pub fn update_if_unchanged(
        &self,
        id: &str,
        expected_snapshot_id: &str,
        expected_timestamp: u64,
        updated: UncommittedChange,
    ) -> bool {
        let mut changes = self.changes.lock().unwrap();
        let matches = changes.get(id).is_some_and(|existing| {
            existing.snapshot_id == expected_snapshot_id
                && existing.timestamp == expected_timestamp
        });
        if matches {
            changes.insert(id.to_string(), updated);
        }
        matches
    }

    /// Conditionally removes a tracked change only if its identity still
    /// matches what was inspected before disk I/O.
    pub fn remove_if_unchanged(
        &self,
        id: &str,
        expected_snapshot_id: &str,
        expected_timestamp: u64,
    ) -> bool {
        let mut changes = self.changes.lock().unwrap();
        let matches = changes.get(id).is_some_and(|existing| {
            existing.snapshot_id == expected_snapshot_id
                && existing.timestamp == expected_timestamp
        });
        if matches {
            changes.remove(id);
        }
        matches
    }

    pub fn clear(&self) {
        let mut changes = self.changes.lock().unwrap();
        changes.clear();
    }

    pub fn accept(&self, id: &str) -> Option<UncommittedChange> {
        let mut changes = self.changes.lock().unwrap();
        changes.remove(id)
    }

    pub fn accept_all(&self) -> Vec<UncommittedChange> {
        let mut changes = self.changes.lock().unwrap();
        let all: Vec<_> = changes.drain().map(|(_, v)| v).collect();
        all
    }

    pub fn reject(
        &self,
        id: &str,
        history_service: &HistoryService,
    ) -> Result<UncommittedChange, String> {
        let change = {
            let changes = self.changes.lock().unwrap();
            changes.get(id).cloned()
        };

        match change {
            Some(c) => {
                history_service.revert_to(&c.snapshot_id)?;
                let mut changes = self.changes.lock().unwrap();
                changes.remove(id);
                Ok(c)
            }
            None => Err(format!("Change not found: {}", id)),
        }
    }

    /// Reverts every tracked change, removing all successfully reverted entries
    /// from the tracker even if a subset fails so tracker state never diverges
    /// from disk. Returns `(reverted_changes, error_messages)`.
    pub fn reject_all_partial(
        &self,
        history_service: &HistoryService,
    ) -> (Vec<UncommittedChange>, Vec<String>) {
        let all_changes = {
            let changes = self.changes.lock().unwrap();
            changes.values().cloned().collect::<Vec<_>>()
        };

        let mut rejected = Vec::new();
        let mut errors = Vec::new();

        for change in all_changes {
            match history_service.revert_to(&change.snapshot_id) {
                Ok(_) => rejected.push(change),
                Err(e) => errors.push(format!("{}: {}", change.file_path.display(), e)),
            }
        }

        if !rejected.is_empty() {
            let mut changes = self.changes.lock().unwrap();
            for change in &rejected {
                changes.remove(&change.id);
            }
        }

        (rejected, errors)
    }

    pub fn reject_all(
        &self,
        history_service: &HistoryService,
    ) -> Result<Vec<UncommittedChange>, String> {
        let (rejected, errors) = self.reject_all_partial(history_service);
        if errors.is_empty() {
            Ok(rejected)
        } else {
            Err(format!("Some reverts failed: {}", errors.join(", ")))
        }
    }

    pub fn count(&self) -> usize {
        let changes = self.changes.lock().unwrap();
        changes.len()
    }
}

impl Default for UncommittedChangeTracker {
    fn default() -> Self {
        Self::new()
    }
}

pub fn generate_unified_diff(base_content: &str, new_content: &str) -> String {
    // Patience diff is much more stable for repeated boilerplate blocks
    // (e.g. changelog sections) and avoids under-highlighting large insertions.
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Patience)
        .diff_lines(base_content, new_content);

    diff.unified_diff()
        .context_radius(3)
        .header("a/file", "b/file")
        .to_string()
}

pub fn count_diff_stats(diff: &str) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;

    for line in diff.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }

    (added, removed)
}

pub fn refresh_change_from_contents(
    mut change: UncommittedChange,
    base_content: &str,
    new_content: &str,
    current_modified_ms: Option<u64>,
) -> Option<UncommittedChange> {
    let unified_diff = generate_unified_diff(base_content, new_content);
    let (added, removed) = count_diff_stats(&unified_diff);

    if added == 0 && removed == 0 {
        return None;
    }

    change.unified_diff = unified_diff;
    change.added_lines = added;
    change.removed_lines = removed;
    change.file_modified_ms = current_modified_ms;

    Some(change)
}

pub fn file_modified_ms(path: &PathBuf) -> Option<u64> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_count_diff_stats() {
        let diff = r#"--- a/file.txt
+++ b/file.txt
@@ -1,3 +1,4 @@
 line1
-old line
+new line
+added line
 line3
"#;
        let (added, removed) = count_diff_stats(diff);
        assert_eq!(added, 2);
        assert_eq!(removed, 1);
    }

    #[test]
    fn test_tracker_basic() {
        let tracker = UncommittedChangeTracker::new();

        let change = UncommittedChange {
            id: "test-1".to_string(),
            file_path: PathBuf::from("/test/file.rs"),
            snapshot_id: "snap-1".to_string(),
            unified_diff: "+added\n-removed".to_string(),
            added_lines: 1,
            removed_lines: 1,
            timestamp: 12345,
            file_modified_ms: None,
        };

        tracker.track(change.clone());
        assert_eq!(tracker.count(), 1);

        let retrieved = tracker.get("test-1").unwrap();
        assert_eq!(retrieved.file_path, PathBuf::from("/test/file.rs"));

        let accepted = tracker.accept("test-1").unwrap();
        assert_eq!(accepted.id, "test-1");
        assert_eq!(tracker.count(), 0);
    }

    #[test]
    fn test_generate_unified_diff_marks_full_repeated_block_insertions() {
        let base = r#"<section class=\"changelog-section\">
  <div class=\"version-card\">
    <div class=\"version-header\">
      <h2 class=\"version-number\">v0.3.1</h2>
      <span class=\"version-date\">February 25, 2026</span>
    </div>
    <div class=\"version-content\">
      <ul class=\"changes-list\">
        <li>Previous entry</li>
      </ul>
    </div>
  </div>
</section>
"#;

        let next = r#"<section class=\"changelog-section\">
  <div class=\"version-card version-dev\">
    <div class=\"version-header\">
      <h2 class=\"version-number\">v0.3.2</h2>
      <span class=\"version-date\">TBD</span>
    </div>
    <div class=\"version-content\">
      <ul class=\"changes-list\">
        <li>Welcome screen alignment fix</li>
        <li>Clipboard image paste fix</li>
        <li>Keep focus on active tab</li>
      </ul>
    </div>
  </div>
</section>

<section class=\"changelog-section\">
  <div class=\"version-card\">
    <div class=\"version-header\">
      <h2 class=\"version-number\">v0.3.1</h2>
      <span class=\"version-date\">February 25, 2026</span>
    </div>
    <div class=\"version-content\">
      <ul class=\"changes-list\">
        <li>Previous entry</li>
      </ul>
    </div>
  </div>
</section>
"#;

        let diff = generate_unified_diff(base, next);
        let (added, removed) = count_diff_stats(&diff);

        assert!(
            added >= 10,
            "expected multi-line insertion to be represented in unified diff, got {added} added lines. diff:\n{diff}"
        );
        assert_eq!(
            removed, 0,
            "insertion-only change should not remove lines. diff:\n{diff}"
        );
    }

    #[test]
    fn refresh_change_from_contents_drops_noop_diff() {
        let change = UncommittedChange {
            id: "test-1".to_string(),
            file_path: PathBuf::from("/test/file.rs"),
            snapshot_id: "snap-1".to_string(),
            unified_diff: "-old\n+new".to_string(),
            added_lines: 1,
            removed_lines: 1,
            timestamp: 12345,
            file_modified_ms: Some(1),
        };

        let refreshed =
            refresh_change_from_contents(change, "same\ncontent\n", "same\ncontent\n", Some(2));

        assert!(refreshed.is_none());
    }

    #[test]
    fn refresh_change_from_contents_recomputes_stats_and_mtime() {
        let change = UncommittedChange {
            id: "test-1".to_string(),
            file_path: PathBuf::from("/test/file.rs"),
            snapshot_id: "snap-1".to_string(),
            unified_diff: "-old\n+new".to_string(),
            added_lines: 1,
            removed_lines: 1,
            timestamp: 12345,
            file_modified_ms: Some(1),
        };

        let refreshed =
            refresh_change_from_contents(change, "one\ntwo\n", "one\ntwo\nthree\n", Some(2))
                .expect("changed content should keep a refreshed record");

        assert_eq!(refreshed.added_lines, 1);
        assert_eq!(refreshed.removed_lines, 0);
        assert_eq!(refreshed.file_modified_ms, Some(2));
        assert!(
            refreshed.unified_diff.contains("+three"),
            "refreshed diff should reflect current disk content:\n{}",
            refreshed.unified_diff
        );
    }

    #[test]
    fn conditional_update_and_remove_preserve_concurrent_edits_and_accepts() {
        let tracker = UncommittedChangeTracker::new();
        let initial = UncommittedChange {
            id: "c1".to_string(),
            file_path: PathBuf::from("/ws/a.rs"),
            snapshot_id: "snap-1".to_string(),
            unified_diff: "-a\n+b".to_string(),
            added_lines: 1,
            removed_lines: 1,
            timestamp: 100,
            file_modified_ms: Some(1),
        };
        tracker.track(initial.clone());

        // Concurrent edit replaces c1 with c2 for another file and updates c1's timestamp.
        let newer = UncommittedChange {
            id: "c1".to_string(),
            file_path: PathBuf::from("/ws/a.rs"),
            snapshot_id: "snap-2".to_string(),
            unified_diff: "-a\n+c".to_string(),
            added_lines: 1,
            removed_lines: 1,
            timestamp: 200,
            file_modified_ms: Some(2),
        };
        tracker.track(newer.clone());
        let other = UncommittedChange {
            id: "c2".to_string(),
            file_path: PathBuf::from("/ws/b.rs"),
            snapshot_id: "snap-b".to_string(),
            unified_diff: "-x\n+y".to_string(),
            added_lines: 1,
            removed_lines: 1,
            timestamp: 201,
            file_modified_ms: Some(2),
        };
        tracker.track(other.clone());

        // Stale refresh for snap-1/100 must NOT overwrite snap-2/200 or drop c2.
        assert!(!tracker.update_if_unchanged("c1", "snap-1", 100, initial.clone()));
        assert!(!tracker.remove_if_unchanged("c1", "snap-1", 100));
        assert_eq!(tracker.get("c1").unwrap().snapshot_id, "snap-2");
        assert!(tracker.get("c2").is_some());

        // Matching identity updates and removes cleanly without touching c2.
        let mut refreshed = newer.clone();
        refreshed.added_lines = 5;
        assert!(tracker.update_if_unchanged("c1", "snap-2", 200, refreshed));
        assert_eq!(tracker.get("c1").unwrap().added_lines, 5);
        assert!(tracker.remove_if_unchanged("c1", "snap-2", 200));
        assert!(tracker.get("c1").is_none());
        assert!(tracker.get("c2").is_some());
    }
}
