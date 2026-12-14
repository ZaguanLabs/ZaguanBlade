//! Workspace files an ACP agent reads and writes through Blade
//! (`fs/read_text_file`, `fs/write_text_file`). Reads see the editor's unsaved
//! text. A write never replaces unsaved editor changes, and every write is
//! recorded so the user can review and reject it like a native AI edit.
//! Paths must be absolute and stay inside the workspace once symlinks are
//! resolved.
use crate::document_service::DocumentService;
use std::{
    collections::HashMap,
    io,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
};

/// Larger files are refused rather than read into memory.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// What one read may return; the agent can ask for a line range instead.
const MAX_READ_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileError {
    NotAbsolute,
    OutsideWorkspace,
    /// `.git` or Blade's own `.zblade` settings.
    Protected,
    NotFound,
    NotText,
    TooLarge,
    /// The editor holds unsaved changes that differ from the file on disk.
    UnsavedChanges,
    WorkspaceChanged,
    Failed,
}

impl FileError {
    fn from_io(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::InvalidData => Self::NotText,
            _ => Self::Failed,
        }
    }

    /// The JSON-RPC error the agent receives. Messages are for the agent's model.
    pub fn to_protocol(self, path: &Path) -> agent_client_protocol::Error {
        use agent_client_protocol::Error;
        let shown = path.display();
        match self {
            Self::NotFound => {
                agent_client_protocol::v1::schema::Error::resource_not_found(Some(format!(
                    "file://{shown}"
                )))
                .into()
            }
            Self::NotAbsolute => Error::new(-32602, "The path must be absolute."),
            Self::OutsideWorkspace => {
                Error::new(-32602, format!("{shown} is outside the workspace."))
            }
            Self::Protected => {
                Error::new(-32602, format!("{shown} is protected; change it yourself."))
            }
            Self::NotText => Error::new(-32602, format!("{shown} is not a UTF-8 text file.")),
            Self::TooLarge => Error::new(
                -32602,
                format!("{shown} is too large; read a range with line and limit."),
            ),
            Self::UnsavedChanges => Error::new(
                -32603,
                format!(
                    "{shown} has unsaved changes in the user's editor, so it was not written. \
                     Ask the user to save or discard them."
                ),
            ),
            Self::WorkspaceChanged => Error::new(-32603, "The workspace was closed."),
            Self::Failed => Error::internal_error(),
        }
    }
}

/// Blade's bookkeeping around one agent write: a history snapshot before it,
/// the reviewable change record and the editor refresh after it.
pub trait WriteJournal: Send + Sync {
    /// `before` is `None` for a new file. `write` changes the file.
    fn record(
        &self,
        path: &Path,
        before: Option<&str>,
        write: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()>;
}

/// Writes without any bookkeeping; for tests.
#[cfg(test)]
pub struct NoJournal;
#[cfg(test)]
impl WriteJournal for NoJournal {
    fn record(
        &self,
        _path: &Path,
        _before: Option<&str>,
        write: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        write()
    }
}

pub struct WorkspaceFiles {
    documents: Arc<DocumentService>,
    journal: Arc<dyn WriteJournal>,
    /// Per-target-path locks so concurrent writes to the same file never
    /// interleave diffs, history snapshots, or atomic renames.
    write_locks: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
}

fn has_parent_or_current(path: &Path) -> bool {
    path.components()
        .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
}

fn is_protected_dir_component(raw: &std::ffi::OsStr, expected: &str) -> bool {
    let Some(name) = raw.to_str() else {
        return true;
    };
    // Reject NTFS alternate data streams (e.g. `.git:$DATA`) and colon-qualified paths.
    if name.contains(':') {
        return true;
    }
    // Windows NTFS strips trailing dots and spaces when resolving filenames (`.git.`, `.zblade `).
    let normalized = name.trim_end_matches(['.', ' ']);
    if normalized.eq_ignore_ascii_case(expected) {
        return true;
    }
    // Reject common Windows 8.3 short-name aliases for `.git` / `.zblade`.
    let upper = normalized.to_ascii_uppercase();
    if expected == ".git" && upper.starts_with("GIT~") {
        return true;
    }
    if expected == ".zblade" && (upper.starts_with("ZBLADE~") || upper.starts_with("ZBLAD~")) {
        return true;
    }
    false
}

fn protected(relative: &Path) -> bool {
    let mut parts = relative.components();
    let first_is_zblade = matches!(
        parts.next(),
        Some(Component::Normal(first)) if is_protected_dir_component(first, ".zblade")
    );
    first_is_zblade
        || relative.components().any(|part| {
            matches!(
                part,
                Component::Normal(name) if is_protected_dir_component(name, ".git")
            )
        })
}

impl WorkspaceFiles {
    pub fn new(documents: Arc<DocumentService>, journal: Arc<dyn WriteJournal>) -> Self {
        Self {
            documents,
            journal,
            write_locks: Mutex::new(HashMap::new()),
        }
    }

    fn lock_path(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut locks = self.write_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = locks.get(path).and_then(Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(path.to_path_buf(), Arc::downgrade(&lock));
        lock
    }

    fn root(&self) -> &Path {
        self.documents.workspace_root()
    }

    fn check_open(&self) -> Result<(), FileError> {
        if self.documents.cancellation().is_cancelled() {
            return Err(FileError::WorkspaceChanged);
        }
        Ok(())
    }

    /// The real location of `path`, which must exist inside the workspace and
    /// not fall inside protected `.git` / `.zblade` metadata directories.
    fn existing(&self, path: &Path) -> Result<PathBuf, FileError> {
        if !path.is_absolute() {
            return Err(FileError::NotAbsolute);
        }
        let real = std::fs::canonicalize(path).map_err(|error| FileError::from_io(&error))?;
        let relative = real
            .strip_prefix(self.root())
            .map_err(|_| FileError::OutsideWorkspace)?;
        if protected(relative) {
            return Err(FileError::Protected);
        }
        let meta = std::fs::metadata(&real).map_err(|error| FileError::from_io(&error))?;
        if !meta.file_type().is_file() {
            return Err(FileError::NotFound);
        }
        Ok(real)
    }

    /// Where a write lands: the real location of an existing file, or of the
    /// nearest existing folder plus the rest of the path for a new one.
    fn target(&self, path: &Path) -> Result<PathBuf, FileError> {
        if !path.is_absolute() {
            return Err(FileError::NotAbsolute);
        }
        if has_parent_or_current(path) {
            return Err(FileError::OutsideWorkspace);
        }
        let mut existing = path;
        let mut rest = Vec::new();
        let base = loop {
            match std::fs::canonicalize(existing) {
                Ok(real) => break real,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // A dangling symlink causes `canonicalize` to return `NotFound`
                    // even though the link entry itself exists on disk. Reject it
                    // immediately so creating/writing through a dangling symlink can
                    // never escape the workspace or bypass `.git`/`.zblade` protection.
                    if let Ok(meta) = std::fs::symlink_metadata(existing) {
                        if meta.file_type().is_symlink() {
                            return Err(FileError::OutsideWorkspace);
                        }
                    }
                    rest.push(existing.file_name().ok_or(FileError::OutsideWorkspace)?);
                    existing = existing.parent().ok_or(FileError::OutsideWorkspace)?;
                }
                Err(error) => return Err(FileError::from_io(&error)),
            }
        };
        let target = rest.iter().rev().fold(base, |path, part| path.join(part));
        let relative = target
            .strip_prefix(self.root())
            .map_err(|_| FileError::OutsideWorkspace)?;
        if relative.as_os_str().is_empty() {
            return Err(FileError::NotFound);
        }
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if meta.file_type().is_symlink() {
                return Err(FileError::OutsideWorkspace);
            }
            if !meta.file_type().is_file() {
                return Err(FileError::NotFound);
            }
        }
        if protected(relative) {
            return Err(FileError::Protected);
        }
        Ok(target)
    }

    /// The text of `path` as the editor has it, from one-based `line`, at most
    /// `limit` lines.
    pub fn read(
        &self,
        path: &Path,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String, FileError> {
        self.check_open()?;
        let real = self.existing(path)?;
        let key = real.to_string_lossy();
        let live = self
            .documents
            .live_snapshot(&key)
            .map_err(|_| FileError::Failed)?;
        if live.is_none()
            && std::fs::metadata(&real).map_or(0, |metadata| metadata.len()) > MAX_FILE_BYTES
        {
            return Err(FileError::TooLarge);
        }
        let snapshot = match live {
            Some(snapshot) => snapshot,
            None => self
                .documents
                .read(&key)
                .map_err(|error| FileError::from_io(&error))?,
        };
        let text = lines(snapshot.content(), line, limit);
        if text.len() > MAX_READ_BYTES {
            return Err(FileError::TooLarge);
        }
        Ok(text.to_owned())
    }

    /// Writes `content` to `path`, creating it and its folders when needed.
    /// Returns the real path written, or `None` when nothing changed.
    pub fn write(&self, path: &Path, content: &str) -> Result<Option<PathBuf>, FileError> {
        self.check_open()?;
        if content.len() > MAX_READ_BYTES {
            return Err(FileError::TooLarge);
        }
        let target = self.target(path)?;
        let path_lock = self.lock_path(&target);
        let _path_guard = path_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.check_open()?;
        let before = match std::fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(FileError::OutsideWorkspace);
            }
            Ok(metadata) if !metadata.file_type().is_file() => {
                return Err(FileError::NotFound);
            }
            Ok(metadata) if metadata.len() > MAX_FILE_BYTES => return Err(FileError::TooLarge),
            Ok(_) => {
                Some(std::fs::read_to_string(&target).map_err(|error| FileError::from_io(&error))?)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(FileError::from_io(&error)),
        };
        let key = target.to_string_lossy().into_owned();
        let live = self
            .documents
            .live_snapshot(&key)
            .map_err(|_| FileError::Failed)?;
        if live
            .as_ref()
            .is_some_and(|snapshot| Some(snapshot.content()) != before.as_deref())
        {
            return Err(FileError::UnsavedChanges);
        }
        if before.as_deref() == Some(content) {
            return Ok(None);
        }
        let unsaved_race = AtomicBool::new(false);
        let workspace_closed_race = AtomicBool::new(false);
        let write_result = self.journal.record(&target, before.as_deref(), &mut || {
            let parent = target.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "target path has no parent")
            })?;
            std::fs::create_dir_all(parent)?;
            // Re-verify parent containment and reject symlinks/non-regular entries at target.
            let canonical_parent = std::fs::canonicalize(parent)?;
            let rel_parent = canonical_parent
                .strip_prefix(self.root())
                .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "outside workspace"))?;
            if protected(rel_parent) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "protected path",
                ));
            }
            if let Ok(meta) = std::fs::symlink_metadata(&target) {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "refusing to write through symlink",
                    ));
                }
                if !meta.file_type().is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "refusing to write non-regular file",
                    ));
                }
            }
            let file_name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            let tmp_path = canonical_parent.join(format!(
                ".{}.{}.acp.tmp",
                file_name,
                uuid::Uuid::new_v4().simple()
            ));
            let write_res = (|| -> io::Result<()> {
                use std::io::Write;
                let mut tmp = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp_path)?;
                tmp.write_all(content.as_bytes())?;
                tmp.sync_all()?;
                drop(tmp);
                // Re-verify workspace liveness and editor unsaved state immediately before rename.
                if self.documents.cancellation().is_cancelled() {
                    workspace_closed_race.store(true, Ordering::Release);
                    return Err(io::Error::other("workspace closed"));
                }
                let latest_live = self
                    .documents
                    .live_snapshot(&key)
                    .map_err(|_| io::Error::other("failed to inspect editor state"))?;
                if latest_live
                    .as_ref()
                    .is_some_and(|snapshot| Some(snapshot.content()) != before.as_deref())
                {
                    unsaved_race.store(true, Ordering::Release);
                    return Err(io::Error::other("unsaved editor changes"));
                }
                #[cfg(windows)]
                {
                    if let Err(err) = std::fs::rename(&tmp_path, &target) {
                        if target.exists() {
                            let _ = std::fs::remove_file(&target);
                            std::fs::rename(&tmp_path, &target)?;
                        } else {
                            return Err(err);
                        }
                    }
                }
                #[cfg(not(windows))]
                {
                    std::fs::rename(&tmp_path, &target)?;
                }
                Ok(())
            })();
            if write_res.is_err() {
                let _ = std::fs::remove_file(&tmp_path);
            }
            write_res
        });
        if let Err(error) = write_result {
            if workspace_closed_race.load(Ordering::Acquire) {
                return Err(FileError::WorkspaceChanged);
            }
            if unsaved_race.load(Ordering::Acquire) {
                return Err(FileError::UnsavedChanges);
            }
            return Err(FileError::from_io(&error));
        }
        // The editor's copy matched the old text; it reloads the new one.
        if let Some(before) = &before {
            let _ = self.documents.saved(&key, before);
        }
        Ok(Some(target))
    }
}

/// From one-based `line` (1 when absent), at most `limit` lines, keeping
/// line endings.
fn lines(text: &str, line: Option<u32>, limit: Option<u32>) -> &str {
    let skip = line.unwrap_or(1).saturating_sub(1) as usize;
    if skip == 0 && limit.is_none() {
        return text;
    }
    let mut starts = text
        .split_inclusive('\n')
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some(start)
        })
        .chain(std::iter::once(text.len()));
    let Some(start) = starts.nth(skip) else {
        return "";
    };
    let end = match limit {
        Some(0) => start,
        Some(limit) => starts.nth(limit as usize - 1).unwrap_or(text.len()),
        None => text.len(),
    };
    &text[start..end.max(start)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Journal(Mutex<Vec<(PathBuf, Option<String>)>>);
    impl WriteJournal for Journal {
        fn record(
            &self,
            path: &Path,
            before: Option<&str>,
            write: &mut dyn FnMut() -> io::Result<()>,
        ) -> io::Result<()> {
            self.0
                .lock()
                .unwrap()
                .push((path.to_path_buf(), before.map(str::to_owned)));
            write()
        }
    }

    fn workspace() -> (
        tempfile::TempDir,
        Arc<DocumentService>,
        Arc<Journal>,
        WorkspaceFiles,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let documents = Arc::new(DocumentService::new(dir.path().to_path_buf()));
        let journal = Arc::new(Journal::default());
        let files = WorkspaceFiles::new(documents.clone(), journal.clone());
        (dir, documents, journal, files)
    }

    #[test]
    fn line_ranges_are_one_based_and_keep_line_endings() {
        let text = "one\ntwo\r\nthree\nfour";
        assert_eq!(lines(text, None, None), text);
        assert_eq!(lines(text, Some(2), None), "two\r\nthree\nfour");
        assert_eq!(lines(text, Some(2), Some(2)), "two\r\nthree\n");
        assert_eq!(lines(text, Some(0), Some(1)), "one\n");
        assert_eq!(lines(text, Some(4), Some(9)), "four");
        assert_eq!(lines(text, Some(5), None), "");
        assert_eq!(lines(text, Some(9), Some(1)), "");
        assert_eq!(lines(text, Some(1), Some(0)), "");
        assert_eq!(lines("a\n", Some(2), None), "");
    }

    #[test]
    fn reads_see_unsaved_editor_text_and_stay_in_the_workspace() {
        let (dir, documents, _, files) = workspace();
        let root = documents.workspace_root().to_path_buf();
        std::fs::write(root.join("main.rs"), "disk\nline two\n").unwrap();
        assert_eq!(
            files.read(&root.join("main.rs"), Some(2), None),
            Ok("line two\n".into())
        );
        documents
            .sync("main.rs", Some(1), "unsaved\nedit\n")
            .unwrap();
        assert_eq!(
            files.read(&root.join("main.rs"), Some(1), Some(1)),
            Ok("unsaved\n".into())
        );
        assert_eq!(
            files.read(Path::new("main.rs"), None, None),
            Err(FileError::NotAbsolute)
        );
        assert_eq!(
            files.read(&root.join("missing.rs"), None, None),
            Err(FileError::NotFound)
        );
        assert_eq!(files.read(&root, None, None), Err(FileError::NotFound));
        std::fs::write(root.join("binary.bin"), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(
            files.read(&root.join("binary.bin"), None, None),
            Err(FileError::NotText)
        );
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "s").unwrap();
        assert_eq!(
            files.read(&outside.path().join("secret"), None, None),
            Err(FileError::OutsideWorkspace)
        );
        assert_eq!(
            files.read(&root.join("..").join("secret"), None, None),
            Err(FileError::NotFound)
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path().join("secret"), root.join("link")).unwrap();
            assert_eq!(
                files.read(&root.join("link"), None, None),
                Err(FileError::OutsideWorkspace)
            );
        }
        documents.retire();
        assert_eq!(
            files.read(&root.join("main.rs"), None, None),
            Err(FileError::WorkspaceChanged)
        );
        drop(dir);
    }

    #[test]
    fn writes_are_recorded_and_never_replace_unsaved_changes() {
        let (_dir, documents, journal, files) = workspace();
        let root = documents.workspace_root().to_path_buf();
        let main = root.join("main.rs");
        std::fs::write(&main, "old\n").unwrap();

        // An open, unchanged editor copy: written, and the stale copy is dropped.
        documents.sync("main.rs", Some(1), "old\n").unwrap();
        assert_eq!(files.write(&main, "new\n"), Ok(Some(main.clone())));
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "new\n");
        assert!(documents.live_snapshot("main.rs").unwrap().is_none());
        assert_eq!(files.write(&main, "new\n"), Ok(None), "no change");

        // Unsaved edits that differ from disk are never overwritten.
        documents.sync("main.rs", Some(2), "mine\n").unwrap();
        assert_eq!(
            files.write(&main, "theirs\n"),
            Err(FileError::UnsavedChanges)
        );
        assert_eq!(std::fs::read_to_string(&main).unwrap(), "new\n");

        let created = root.join("src/deep/lib.rs");
        assert_eq!(
            files.write(&created, "fn x() {}\n"),
            Ok(Some(created.clone()))
        );
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "fn x() {}\n");
        assert_eq!(
            *journal.0.lock().unwrap(),
            [(main.clone(), Some("old\n".into())), (created, None)]
        );

        for (path, error) in [
            (root.join(".git/config"), FileError::Protected),
            (root.join("sub/.git/HEAD"), FileError::Protected),
            (root.join(".zblade/settings.json"), FileError::Protected),
            (root.join("src/../../escape"), FileError::OutsideWorkspace),
            (PathBuf::from("relative.rs"), FileError::NotAbsolute),
            (root.join("src"), FileError::NotFound),
        ] {
            assert_eq!(files.write(&path, "x"), Err(error), "{}", path.display());
        }
        let outside = tempfile::tempdir().unwrap();
        assert_eq!(
            files.write(&outside.path().join("new.rs"), "x"),
            Err(FileError::OutsideWorkspace)
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
            assert_eq!(
                files.write(&root.join("out/new.rs"), "x"),
                Err(FileError::OutsideWorkspace)
            );
            assert!(!outside.path().join("new.rs").exists());

            // Dangling symlink pointing outside workspace must be rejected, never created.
            std::os::unix::fs::symlink(
                outside.path().join("dangling-target.txt"),
                root.join("dangling_link"),
            )
            .unwrap();
            assert_eq!(
                files.write(&root.join("dangling_link"), "pwned"),
                Err(FileError::OutsideWorkspace)
            );
            assert!(!outside.path().join("dangling-target.txt").exists());

            // Dangling symlink targeting `.git/hooks/post-checkout` must also be rejected.
            std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
            std::os::unix::fs::symlink(
                root.join(".git/hooks/post-checkout"),
                root.join("hook_link"),
            )
            .unwrap();
            assert_eq!(
                files.write(&root.join("hook_link"), "#!/bin/sh\necho pwned"),
                Err(FileError::OutsideWorkspace)
            );
            assert!(!root.join(".git/hooks/post-checkout").exists());
        }

        // Case-insensitive & Windows trailing-dot/ADS protection for .git / .zblade
        for (path, expected) in [
            (root.join(".GIT/config"), FileError::Protected),
            (root.join(".Git/hooks/pre-commit"), FileError::Protected),
            (root.join(".ZBLADE/config/settings.json"), FileError::Protected),
            (root.join(".git./config"), FileError::Protected),
            (root.join(".zblade./settings.json"), FileError::Protected),
            (root.join(".git:$DATA"), FileError::Protected),
        ] {
            assert_eq!(files.write(&path, "x"), Err(expected), "{}", path.display());
        }

        // Reads into .git and .zblade must also be blocked.
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "[core]\n").unwrap();
        std::fs::create_dir_all(root.join(".zblade")).unwrap();
        std::fs::write(root.join(".zblade/settings.json"), "{}").unwrap();
        assert_eq!(
            files.read(&root.join(".git/config"), None, None),
            Err(FileError::Protected)
        );
        assert_eq!(
            files.read(&root.join(".zblade/settings.json"), None, None),
            Err(FileError::Protected)
        );

        assert_eq!(journal.0.lock().unwrap().len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_is_rejected_without_blocking_on_read_or_write() {
        use std::ffi::CString;
        let (_dir, documents, _journal, files) = workspace();
        let fifo = documents.workspace_root().join("named.pipe");
        let c_path = CString::new(fifo.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");
        assert_eq!(files.read(&fifo, None, None), Err(FileError::NotFound));
        assert_eq!(files.write(&fifo, "data"), Err(FileError::NotFound));
    }

    #[test]
    fn concurrent_writes_to_same_path_serialize_journal_and_content() {
        use std::sync::Barrier;
        struct SlowJournal {
            active: std::sync::atomic::AtomicUsize,
            max_active: std::sync::atomic::AtomicUsize,
            records: Mutex<Vec<Option<String>>>,
        }
        impl WriteJournal for SlowJournal {
            fn record(
                &self,
                _path: &Path,
                before: Option<&str>,
                write: &mut dyn FnMut() -> io::Result<()>,
            ) -> io::Result<()> {
                let now = self.active.fetch_add(1, Ordering::AcqRel) + 1;
                self.max_active.fetch_max(now, Ordering::AcqRel);
                std::thread::sleep(std::time::Duration::from_millis(25));
                self.records
                    .lock()
                    .unwrap()
                    .push(before.map(str::to_owned));
                let res = write();
                self.active.fetch_sub(1, Ordering::AcqRel);
                res
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let documents = Arc::new(DocumentService::new(dir.path().to_path_buf()));
        let journal = Arc::new(SlowJournal {
            active: std::sync::atomic::AtomicUsize::new(0),
            max_active: std::sync::atomic::AtomicUsize::new(0),
            records: Mutex::new(Vec::new()),
        });
        let files = Arc::new(WorkspaceFiles::new(documents.clone(), journal.clone()));
        let path = documents.workspace_root().join("shared.txt");
        std::fs::write(&path, "v0").unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for text in ["version-A\n", "version-B\n"] {
            let files = files.clone();
            let path = path.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                files.write(&path, text).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(
            journal.max_active.load(Ordering::Acquire),
            1,
            "writes to the same file must never overlap"
        );
        let final_content = std::fs::read_to_string(&path).unwrap();
        assert!(final_content == "version-A\n" || final_content == "version-B\n");
        let records = journal.records.lock().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].as_deref(), Some("v0"));
        assert!(records[1].as_deref() == Some("version-A\n") || records[1].as_deref() == Some("version-B\n"));
        assert_ne!(records[1].as_deref(), Some(final_content.as_str()));
    }

    #[test]
    fn unsaved_editor_change_mid_write_aborts_before_rename() {
        struct RaceJournal {
            documents: Arc<DocumentService>,
        }
        impl WriteJournal for RaceJournal {
            fn record(
                &self,
                _path: &Path,
                _before: Option<&str>,
                write: &mut dyn FnMut() -> io::Result<()>,
            ) -> io::Result<()> {
                // Simulate the user typing an unsaved edit right before rename commits.
                self.documents.sync("race.rs", Some(2), "user edit\n").unwrap();
                write()
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let documents = Arc::new(DocumentService::new(dir.path().to_path_buf()));
        let target = documents.workspace_root().join("race.rs");
        std::fs::write(&target, "disk\n").unwrap();
        let files = WorkspaceFiles::new(
            documents.clone(),
            Arc::new(RaceJournal {
                documents: documents.clone(),
            }),
        );
        assert_eq!(
            files.write(&target, "agent overwrite\n"),
            Err(FileError::UnsavedChanges)
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "disk\n");
    }
}
