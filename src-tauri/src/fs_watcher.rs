use crate::app_state::AppState;
use notify::{event::ModifyKind, EventKind, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager, Runtime};

#[derive(Clone, serde::Serialize)]
pub struct FileChangeEvent {
    pub count: usize,
    pub paths: Vec<String>,
}

/// Monotonic generation counter ensuring a slow recursive watch setup for an
/// old workspace can never overwrite a newer workspace's watcher or process
/// stale events after a switch.
static WATCHER_GENERATION: AtomicU64 = AtomicU64::new(0);

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(200);
const MAX_COALESCE_WAIT: Duration = Duration::from_millis(500);
const MAX_EMITTED_PATHS: usize = 256;

/// Directories whose churn must never trigger a worktree rebuild or reindex: VCS
/// internals, dependency/build output, and our own index files. Critically, an
/// active repo's `.git/` (and a git-aware shell prompt running `git status`)
/// touches files constantly — and the kernel's `.zblade/index/symbols.db` is
/// written throughout indexing — so without this filter every such event kicked
/// off a full O(workspace) worktree snapshot rebuild (a 77k-file recursive walk),
/// pegging a CPU core indefinitely.
const WATCHER_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".zblade",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    ".cargo",
    ".rustup",
    "vendor",
];

/// Whether `path` lives under an ignored directory (or outside the workspace).
fn is_under_ignored_dir(path: &Path, workspace_root: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(workspace_root) else {
        return true; // outside the workspace — never relevant
    };
    relative.components().any(|component| {
        matches!(component, std::path::Component::Normal(name)
            if name.to_str().is_some_and(|name| WATCHER_IGNORED_DIRS.contains(&name)))
    })
}

/// Filter a notify event's paths individually against `workspace_root`,
/// dropping ignored/external paths while keeping all relevant workspace paths.
fn filter_relevant_paths(paths: &[PathBuf], workspace_root: &Path) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| !is_under_ignored_dir(path, workspace_root))
        .cloned()
        .collect()
}

#[derive(Default)]
struct PendingBatch {
    /// Changed paths mapped to whether a Remove event was observed for them.
    paths: HashMap<PathBuf, bool>,
    first_queued_at: Option<Instant>,
    last_queued_at: Option<Instant>,
    closed: bool,
}

fn reindex_changed_batch(
    state: &AppState,
    workspace_root: &Path,
    batch: &[(PathBuf, bool)],
) {
    if !crate::index_policy::enabled(workspace_root).unwrap_or(false) {
        return;
    }
    let documents = match state.document_service() {
        Ok(documents) => documents,
        Err(_) => return,
    };
    if documents.workspace_root() != workspace_root {
        return;
    }
    let service = match state.language_service() {
        Ok(service) => service,
        Err(error) => {
            eprintln!(
                "[WATCHER] Failed to initialize language service for reindex: {}",
                error
            );
            return;
        }
    };

    if !service.uses_documents(&documents) {
        return;
    }
    for (path, is_delete) in batch {
        if documents.cancellation().is_cancelled() || service.lifetime.is_cancelled() {
            return;
        }
        let Ok(relative_path) = path.strip_prefix(workspace_root) else {
            continue;
        };

        let Some(relative_str) = relative_path.to_str().map(|value| value.replace('\\', "/"))
        else {
            continue;
        };

        if relative_str.is_empty() {
            continue;
        }

        let mut has_supported_language =
            crate::tree_sitter::Language::from_path(&relative_str).is_some();
        if !has_supported_language && !*is_delete && path.is_file() {
            // Support extensionless shebang scripts (e.g. `#!/usr/bin/env python3`).
            if let Ok(mut file) = std::fs::File::open(path) {
                use std::io::Read;
                let mut head = [0u8; 256];
                if let Ok(n) = file.read(&mut head) {
                    has_supported_language =
                        crate::tree_sitter::Language::detect_with_head(&relative_str, &head[..n])
                            .is_some();
                }
            }
        }

        if !has_supported_language {
            // A deleted directory, renamed-away directory, or deleted extensionless
            // script has no source extension; purge both exact file and directory prefix.
            if *is_delete || !path.exists() {
                let _ = service.remove_file(&relative_str);
                if let Err(error) = service.remove_directory(&relative_str) {
                    eprintln!(
                        "[WATCHER] Failed to remove directory {} from symbol index: {}",
                        relative_str, error
                    );
                }
            }
            continue;
        }

        if *is_delete || !path.exists() {
            if let Err(error) = service.remove_file(&relative_str) {
                eprintln!(
                    "[WATCHER] Failed to remove {} from symbol index: {}",
                    relative_str, error
                );
            }
            continue;
        }

        if path.is_file() {
            if let Err(error) = service.index_file(&relative_str) {
                eprintln!("[WATCHER] Failed to reindex {}: {}", relative_str, error);
            }
        }
    }
}

pub fn restart_fs_watcher<R: Runtime>(app_handle: &tauri::AppHandle<R>) {
    // Advance generation synchronously before spawning so any in-flight watcher
    // setup from a prior workspace switch is immediately invalidated.
    let generation = WATCHER_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let app_handle = app_handle.clone();

    std::thread::spawn(move || {
        let state = app_handle.state::<AppState>();
        let workspace_root = { state.workspace.lock().unwrap().workspace.clone() };

        {
            let mut watcher_guard = state.fs_watcher.lock().unwrap();
            *watcher_guard = None;
        }

        if WATCHER_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }

        if let Some(root) = workspace_root {
            if !root.exists() {
                eprintln!(
                    "[WATCHER] Workspace root does not exist: {}",
                    root.display()
                );
                return;
            }

            // Canonicalize root so symlinked workspaces and macOS FSEvents
            // (`/var` -> `/private/var`) match `strip_prefix` reliably.
            let canonical_root = std::fs::canonicalize(&root).unwrap_or(root);

            let pending = Arc::new((Mutex::new(PendingBatch::default()), Condvar::new()));
            let pending_for_cb = pending.clone();
            let pending_for_worker = pending.clone();
            let callback_root = canonical_root.clone();
            let worker_root = canonical_root.clone();
            let worker_app = app_handle.clone();

            // Coalesced trailing-debounce worker: absorbs bursts (git checkout,
            // builds, multi-file edits, renames) without dropping any path, and
            // runs off the notify callback thread.
            std::thread::spawn(move || {
                let refresh_in_flight = Arc::new(AtomicBool::new(false));
                let refresh_pending = Arc::new(AtomicBool::new(false));

                loop {
                    let batch: Vec<(PathBuf, bool)> = {
                        let (lock, cvar) = &*pending_for_worker;
                        let mut guard = lock.lock().unwrap();
                        while guard.paths.is_empty() && !guard.closed {
                            if WATCHER_GENERATION.load(Ordering::Acquire) != generation {
                                return;
                            }
                            let (next_guard, _) = cvar
                                .wait_timeout(guard, Duration::from_secs(1))
                                .unwrap();
                            guard = next_guard;
                        }
                        if guard.closed || WATCHER_GENERATION.load(Ordering::Acquire) != generation
                        {
                            return;
                        }

                        // Wait for a quiet trailing window, bounded by MAX_COALESCE_WAIT.
                        loop {
                            let now = Instant::now();
                            let first = guard.first_queued_at.unwrap_or(now);
                            let last = guard.last_queued_at.unwrap_or(now);
                            let since_last = now.saturating_duration_since(last);
                            let since_first = now.saturating_duration_since(first);
                            if since_last >= DEBOUNCE_WINDOW || since_first >= MAX_COALESCE_WAIT {
                                break;
                            }
                            let wait_for = (DEBOUNCE_WINDOW - since_last)
                                .min(MAX_COALESCE_WAIT - since_first);
                            let (next_guard, _) = cvar.wait_timeout(guard, wait_for).unwrap();
                            guard = next_guard;
                            if guard.closed
                                || WATCHER_GENERATION.load(Ordering::Acquire) != generation
                            {
                                return;
                            }
                        }

                        guard.first_queued_at = None;
                        guard.last_queued_at = None;
                        guard.paths.drain().collect()
                    };

                    if batch.is_empty()
                        || WATCHER_GENERATION.load(Ordering::Acquire) != generation
                    {
                        continue;
                    }

                    let state = worker_app.state::<AppState>();

                    // Rebuild the worktree snapshot off-thread, coalescing any
                    // changes arriving mid-refresh via `refresh_pending`.
                    refresh_pending.store(true, Ordering::Release);
                    if !refresh_in_flight.swap(true, Ordering::AcqRel) {
                        let store = state.worktree();
                        let in_flight = refresh_in_flight.clone();
                        let pending_flag = refresh_pending.clone();
                        std::thread::spawn(move || {
                            if let Ok(store) = store {
                                while pending_flag.swap(false, Ordering::AcqRel) {
                                    if WATCHER_GENERATION.load(Ordering::Acquire) != generation {
                                        break;
                                    }
                                    if let Err(error) = store.refresh() {
                                        eprintln!(
                                            "[WATCHER] Failed to refresh worktree snapshot: {}",
                                            error
                                        );
                                    }
                                }
                            }
                            in_flight.store(false, Ordering::Release);
                        });
                    }

                    reindex_changed_batch(&state, &worker_root, &batch);

                    let total_count = batch.len();
                    let paths: Vec<String> = batch
                        .iter()
                        .take(MAX_EMITTED_PATHS)
                        .map(|(p, _)| p.display().to_string())
                        .collect();
                    let file_change_event = FileChangeEvent {
                        count: total_count,
                        paths,
                    };
                    let _ = worker_app.emit("file-changes-detected", file_change_event);
                    crate::blade_event_scheduler::queue_refresh_explorer(&worker_app);
                }
            });

            let mut watcher =
                match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                    if WATCHER_GENERATION.load(Ordering::Acquire) != generation {
                        let (lock, cvar) = &*pending_for_cb;
                        if let Ok(mut guard) = lock.lock() {
                            guard.closed = true;
                            cvar.notify_all();
                        }
                        return;
                    }
                    match res {
                        Ok(event) => {
                            let relevant = matches!(
                                event.kind,
                                EventKind::Create(_)
                                    | EventKind::Remove(_)
                                    | EventKind::Modify(ModifyKind::Name(_))
                                    | EventKind::Modify(ModifyKind::Data(_))
                                    | EventKind::Modify(ModifyKind::Metadata(_))
                                    | EventKind::Modify(ModifyKind::Any)
                                    | EventKind::Modify(_)
                                    | EventKind::Any
                                    | EventKind::Other
                            );
                            if !relevant {
                                return;
                            }

                            let relevant_paths =
                                filter_relevant_paths(&event.paths, &callback_root);
                            if relevant_paths.is_empty() {
                                return;
                            }

                            let is_remove = matches!(event.kind, EventKind::Remove(_));
                            let (lock, cvar) = &*pending_for_cb;
                            if let Ok(mut guard) = lock.lock() {
                                let now = Instant::now();
                                guard.first_queued_at.get_or_insert(now);
                                guard.last_queued_at = Some(now);
                                for path in relevant_paths {
                                    guard
                                        .paths
                                        .entry(path)
                                        .and_modify(|prev_remove| {
                                            *prev_remove = is_remove;
                                        })
                                        .or_insert(is_remove);
                                }
                                cvar.notify_one();
                            }
                        }
                        Err(e) => eprintln!("[WATCHER] error: {}", e),
                    }
                }) {
                    Ok(w) => w,
                    Err(e) => {
                        eprintln!("[WATCHER] Failed to start: {}", e);
                        let (lock, cvar) = &*pending;
                        if let Ok(mut guard) = lock.lock() {
                            guard.closed = true;
                            cvar.notify_all();
                        }
                        return;
                    }
                };

            // Blocking recursive watch setup.
            if let Err(e) = watcher.watch(&canonical_root, RecursiveMode::Recursive) {
                eprintln!(
                    "[WATCHER] Failed to watch {}: {}",
                    canonical_root.display(),
                    e
                );
                let (lock, cvar) = &*pending;
                if let Ok(mut guard) = lock.lock() {
                    guard.closed = true;
                    cvar.notify_all();
                }
                return;
            }

            let mut watcher_guard = state.fs_watcher.lock().unwrap();
            if WATCHER_GENERATION.load(Ordering::Acquire) != generation {
                drop(watcher_guard);
                drop(watcher);
                let (lock, cvar) = &*pending;
                if let Ok(mut guard) = lock.lock() {
                    guard.closed = true;
                    cvar.notify_all();
                }
                return;
            }
            *watcher_guard = Some(watcher);
            eprintln!("[WATCHER] Watching workspace: {}", canonical_root.display());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_relevant_paths_drops_ignored_and_keeps_workspace_files() {
        let root = Path::new("/workspace/repo");
        let paths = vec![
            PathBuf::from("/workspace/repo/.git/index"),
            PathBuf::from("/workspace/repo/src/main.rs"),
            PathBuf::from("/workspace/repo/node_modules/pkg/index.js"),
            PathBuf::from("/outside/other.rs"),
            PathBuf::from("/workspace/repo/src/lib.rs"),
        ];
        let kept = filter_relevant_paths(&paths, root);
        assert_eq!(
            kept,
            vec![
                PathBuf::from("/workspace/repo/src/main.rs"),
                PathBuf::from("/workspace/repo/src/lib.rs"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonicalized_root_matches_symlinked_workspace_events() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real_ws");
        std::fs::create_dir_all(real.join("src")).unwrap();
        let symlink_ws = dir.path().join("link_ws");
        std::os::unix::fs::symlink(&real, &symlink_ws).unwrap();

        let canonical_root = std::fs::canonicalize(&symlink_ws).unwrap();
        let event_path = canonical_root.join("src/app.rs");
        assert!(!is_under_ignored_dir(&event_path, &canonical_root));
        assert!(is_under_ignored_dir(
            &canonical_root.join(".zblade/index/symbols.db"),
            &canonical_root
        ));
    }
}
