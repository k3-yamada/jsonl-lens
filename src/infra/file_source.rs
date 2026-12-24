use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::domain::LogEntry;
use crate::domain::parser::parse_jsonl_bytes_from_line;
use crate::usecase::port::{FollowReceipt, FollowUpdate, LogSource, LogUpdate};

#[cfg(unix)]
fn file_identity(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}

#[derive(Debug, Default, Clone)]
struct FollowCursor {
    /// Byte offset of the last consumed `\n` + 1 (always aligned to a complete line boundary).
    offset: u64,
    /// 1-based line number of the line starting at `offset`.
    next_line: usize,
    /// True if a trailing incomplete line (without `\n`) was emitted at `next_line`
    /// and should be replaced once more bytes arrive.
    has_provisional_tail: bool,
    /// Total file byte length observed on the last read.
    last_seen_len: u64,
    /// OS file identity `(dev, ino)` on Unix, used to detect rename-based log rotation
    /// even when the replacement file is larger than or equal in size to the previous file.
    file_id: Option<(u64, u64)>,
}

/// Maximum number of uncommitted follow reads remembered at once. Reads beyond
/// this are forgotten oldest-first; a forgotten read is simply polled again.
const MAX_PENDING_READS: usize = 8;

#[derive(Debug)]
struct PendingRead {
    receipt: u64,
    base_version: u64,
    cursor: FollowCursor,
}

/// Committed read position plus follow reads that are waiting to be committed.
#[derive(Debug, Default)]
struct FollowState {
    cursor: FollowCursor,
    /// Incremented whenever `cursor` changes, so a pending read computed from an
    /// older position can be recognized as stale.
    version: u64,
    next_receipt: u64,
    pending: Vec<PendingRead>,
}

impl FollowState {
    fn set_cursor(&mut self, cursor: FollowCursor) {
        self.cursor = cursor;
        self.version = self.version.wrapping_add(1);
        self.pending.clear();
    }
}

/// Parse `bytes` read from `base_offset` and return the entries together with
/// the read position that results from consuming them.
fn parse_chunk(
    bytes: &[u8],
    base_offset: u64,
    start_line: usize,
    file_id: Option<(u64, u64)>,
) -> (Vec<LogEntry>, FollowCursor) {
    let complete_end = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);

    let (mut entries, next_line) = if complete_end > 0 {
        parse_jsonl_bytes_from_line(&bytes[..complete_end], start_line)
    } else {
        (Vec::new(), start_line)
    };
    let complete_count = entries.len();

    let tail = &bytes[complete_end..];
    if !tail.is_empty() {
        let (tail_entries, _) = parse_jsonl_bytes_from_line(tail, next_line);
        entries.extend(tail_entries);
    }

    let cursor = FollowCursor {
        offset: base_offset + complete_end as u64,
        next_line,
        has_provisional_tail: entries.len() > complete_count,
        last_seen_len: base_offset + bytes.len() as u64,
        file_id,
    };
    (entries, cursor)
}

pub struct FileLogSource {
    path: PathBuf,
    is_regular_file: AtomicBool,
    has_loaded: AtomicBool,
    state: Mutex<FollowState>,
}

impl FileLogSource {
    pub fn new(path: PathBuf) -> Self {
        let is_regular = std::fs::metadata(&path)
            .map(|meta| meta.is_file())
            .unwrap_or(true);
        Self {
            path,
            is_regular_file: AtomicBool::new(is_regular),
            has_loaded: AtomicBool::new(false),
            state: Mutex::new(FollowState {
                cursor: FollowCursor {
                    next_line: 1,
                    ..FollowCursor::default()
                },
                ..FollowState::default()
            }),
        }
    }
}

impl LogSource for FileLogSource {
    fn label(&self) -> String {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    fn load_entries(&self) -> Result<Vec<LogEntry>, String> {
        if self.has_loaded.load(Ordering::Relaxed) {
            if !self.is_regular_file.load(Ordering::Relaxed) {
                return Err(format!(
                    "Reload is not supported for non-regular file {}",
                    self.path.display()
                ));
            }
            // Re-check via stat (non-blocking even on FIFOs) in case the path was replaced by a FIFO.
            if let Ok(meta) = std::fs::metadata(&self.path)
                && !meta.is_file()
            {
                self.is_regular_file.store(false, Ordering::Relaxed);
                return Err(format!(
                    "Reload is not supported for non-regular file {}",
                    self.path.display()
                ));
            }
        }

        let mut file = File::open(&self.path)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;
        let meta = file
            .metadata()
            .map_err(|err| format!("Failed to stat {}: {}", self.path.display(), err))?;
        self.is_regular_file
            .store(meta.is_file(), Ordering::Relaxed);
        let file_id = file_identity(&meta);

        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;

        // A full load defines the read position by itself, so it is committed here
        // and invalidates every follow read that is still waiting to be committed.
        let (entries, cursor) = parse_chunk(&bytes, 0, 1, file_id);
        self.state
            .lock()
            .map_err(|_| "Follow cursor lock poisoned")?
            .set_cursor(cursor);
        self.has_loaded.store(true, Ordering::Relaxed);
        Ok(entries)
    }

    fn supports_follow(&self) -> bool {
        self.is_regular_file.load(Ordering::Relaxed)
    }

    fn supports_reload(&self) -> bool {
        self.is_regular_file.load(Ordering::Relaxed)
    }

    fn poll_follow(&self) -> Result<Option<FollowUpdate>, String> {
        // Never follow non-regular files (e.g. named pipes / FIFOs where len == 0).
        if !self.is_regular_file.load(Ordering::Relaxed) {
            return Ok(None);
        }

        // Open first and inspect `File::metadata` on the open handle to avoid TOCTOU races.
        let mut file = File::open(&self.path)
            .map_err(|err| format!("Failed to open {}: {}", self.path.display(), err))?;
        let meta = file
            .metadata()
            .map_err(|err| format!("Failed to stat {}: {}", self.path.display(), err))?;
        if !meta.is_file() {
            self.is_regular_file.store(false, Ordering::Relaxed);
            return Ok(None);
        }
        let file_len = meta.len();
        let current_id = file_identity(&meta);

        let (prev, base_version) = {
            let state = self
                .state
                .lock()
                .map_err(|_| "Follow cursor lock poisoned")?;
            (state.cursor.clone(), state.version)
        };

        let rotated = prev.file_id.is_some() && current_id.is_some() && prev.file_id != current_id;
        let truncated = file_len < prev.offset || file_len < prev.last_seen_len;

        // File was rotated (different inode/dev) or truncated: reload from the beginning.
        if rotated || truncated {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;
            let (entries, cursor) = parse_chunk(&bytes, 0, 1, current_id);
            return self.stage_read(LogUpdate::Replace(entries), base_version, cursor);
        }

        if file_len == prev.last_seen_len {
            return Ok(None);
        }

        // Read newly appended bytes starting from the last complete line boundary.
        file.seek(SeekFrom::Start(prev.offset))
            .map_err(|err| format!("Failed to seek {}: {}", self.path.display(), err))?;
        let mut chunk = Vec::new();
        file.read_to_end(&mut chunk)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;

        let (entries, cursor) = parse_chunk(&chunk, prev.offset, prev.next_line, current_id);

        if entries.is_empty() {
            // Only blank lines arrived: nothing is shown, so the position can be
            // committed right away (unless it changed in the meantime).
            let mut state = self
                .state
                .lock()
                .map_err(|_| "Follow cursor lock poisoned")?;
            if state.version == base_version {
                state.set_cursor(cursor);
            }
            return Ok(None);
        }

        let update = if prev.has_provisional_tail {
            LogUpdate::ReplaceLastAndAppend(entries)
        } else {
            LogUpdate::Append(entries)
        };
        self.stage_read(update, base_version, cursor)
    }

    fn commit_follow(&self, receipt: FollowReceipt) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let Some(ix) = state.pending.iter().position(|p| p.receipt == receipt.0) else {
            return false;
        };
        let pending = state.pending.swap_remove(ix);
        if pending.base_version != state.version {
            return false;
        }
        state.set_cursor(pending.cursor);
        true
    }
}

impl FileLogSource {
    /// Remember the read position reached by `update` without committing it.
    fn stage_read(
        &self,
        update: LogUpdate,
        base_version: u64,
        cursor: FollowCursor,
    ) -> Result<Option<FollowUpdate>, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "Follow cursor lock poisoned")?;
        let receipt = state.next_receipt;
        state.next_receipt = state.next_receipt.wrapping_add(1);
        if state.pending.len() >= MAX_PENDING_READS {
            state.pending.remove(0);
        }
        state.pending.push(PendingRead {
            receipt,
            base_version,
            cursor,
        });
        Ok(Some(FollowUpdate {
            update,
            receipt: FollowReceipt(receipt),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::Write;

    use super::FileLogSource;
    use crate::test_util::TempFileGuard;
    use crate::usecase::port::{LogSource, LogUpdate};
    use crate::usecase::session::LogSession;

    /// Poll once and commit the read, as the view does when it applies an update.
    fn poll_committed(source: &FileLogSource) -> Option<LogUpdate> {
        let polled = source.poll_follow().unwrap()?;
        assert!(source.commit_follow(polled.receipt));
        Some(polled.update)
    }

    fn append_lines(path: &std::path::Path, start: usize, count: usize) {
        let mut f = OpenOptions::new().append(true).open(path).unwrap();
        for i in start..start + count {
            writeln!(f, r#"{{"level":"INFO","msg":"line {i}"}}"#).unwrap();
        }
    }

    fn appended_line_numbers(update: Option<LogUpdate>) -> Vec<usize> {
        match update {
            Some(LogUpdate::Append(entries)) => entries.iter().map(|e| e.line_number).collect(),
            other => panic!("expected Append, got {other:?}"),
        }
    }

    #[test]
    fn follow_read_is_read_again_until_it_is_committed() {
        let guard = TempFileGuard::unique("jsonl_lens_follow_commit_test");
        let path = guard.path();
        std::fs::write(path, "").unwrap();
        append_lines(path, 1, 2);

        let source = FileLogSource::new(guard.to_path_buf());
        assert_eq!(source.load_entries().unwrap().len(), 2);

        // A polled update that is dropped without commit (#44) must come back on the next poll.
        append_lines(path, 3, 1);
        let dropped = source.poll_follow().unwrap().expect("line 3 is available");
        let again = source
            .poll_follow()
            .unwrap()
            .expect("line 3 is still available");
        assert_eq!(appended_line_numbers(Some(again.update)), vec![3]);

        // Committing one read makes every other read from the same position stale.
        assert!(source.commit_follow(again.receipt));
        assert!(!source.commit_follow(dropped.receipt));
        assert!(!source.commit_follow(again.receipt));
        assert!(source.poll_follow().unwrap().is_none());

        append_lines(path, 4, 1);
        assert_eq!(appended_line_numbers(poll_committed(&source)), vec![4]);
    }

    #[test]
    fn reload_invalidates_follow_reads_that_were_not_committed() {
        let guard = TempFileGuard::unique("jsonl_lens_follow_reload_test");
        let path = guard.path();
        std::fs::write(path, "").unwrap();
        append_lines(path, 1, 2);

        let source = FileLogSource::new(guard.to_path_buf());
        assert_eq!(source.load_entries().unwrap().len(), 2);

        // A follow read is in flight while a reload re-reads the whole file (#44).
        append_lines(path, 3, 2);
        let in_flight = source
            .poll_follow()
            .unwrap()
            .expect("lines 3-4 are available");
        append_lines(path, 5, 1);
        assert_eq!(source.load_entries().unwrap().len(), 5);

        // The reload already returned lines 3-5: the older read must be rejected,
        // and the next poll must not return them a second time.
        assert!(!source.commit_follow(in_flight.receipt));
        assert!(source.poll_follow().unwrap().is_none());

        append_lines(path, 6, 1);
        assert_eq!(appended_line_numbers(poll_committed(&source)), vec![6]);
    }

    #[test]
    fn poll_follow_detects_appends_and_truncation() {
        let guard = TempFileGuard::unique("jsonl_lens_follow_test");
        let path = guard.path();
        std::fs::write(path, "{\"level\":\"INFO\",\"msg\":\"line 1\"}\n").unwrap();

        let source = FileLogSource::new(guard.to_path_buf());
        let initial = source.load_entries().unwrap();
        assert_eq!(initial.len(), 1);
        assert!(poll_committed(&source).is_none());

        // Append a new line
        {
            let mut f = OpenOptions::new().append(true).open(path).unwrap();
            writeln!(f, r#"{{"level":"ERROR","msg":"line 2"}}"#).unwrap();
        }
        match poll_committed(&source) {
            Some(LogUpdate::Append(entries)) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].line_number, 2);
                assert_eq!(entries[0].message.as_ref(), "line 2");
            }
            other => panic!("expected Append, got {other:?}"),
        }

        // Truncate / rotate file to shorter content
        std::fs::write(path, "{\"level\":\"WARN\",\"msg\":\"rot\"}\n").unwrap();
        match poll_committed(&source) {
            Some(LogUpdate::Replace(entries)) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].line_number, 1);
                assert_eq!(entries[0].message.as_ref(), "rot");
            }
            other => panic!("expected Replace after truncation, got {other:?}"),
        }
    }

    #[test]
    fn poll_follow_replaces_partial_trailing_line_and_preserves_line_numbers() {
        // Case 1: Mid-write partial JSON line completed on next follow poll (#26.1)
        let guard1 = TempFileGuard::unique("jsonl_lens_partial_line_test");
        let path1 = guard1.path();
        std::fs::write(path1, "{\"msg\":\"one\"}\n{\"msg\":\"tw").unwrap();

        let source1 = FileLogSource::new(guard1.to_path_buf());
        let mut session1 = LogSession::from_entries(source1.load_entries().unwrap());
        assert_eq!(session1.total_len(), 2);
        assert!(!session1.entry_at_filtered_pos(1).unwrap().is_valid_json);

        {
            let mut f = OpenOptions::new().append(true).open(path1).unwrap();
            write!(f, "o\"}}\n{{\"msg\":\"three\"}}\n").unwrap();
        }
        match poll_committed(&source1) {
            Some(LogUpdate::ReplaceLastAndAppend(entries)) => {
                session1.replace_last_and_append_with_search_state(entries, true, false);
            }
            other => panic!("expected ReplaceLastAndAppend, got {other:?}"),
        }
        assert_eq!(session1.total_len(), 3);
        let row2 = session1.entry_at_filtered_pos(1).unwrap();
        assert!(row2.is_valid_json);
        assert_eq!(row2.line_number, 2);
        assert_eq!(row2.message.as_ref(), "two");
        let row3 = session1.entry_at_filtered_pos(2).unwrap();
        assert!(row3.is_valid_json);
        assert_eq!(row3.line_number, 3);
        assert_eq!(row3.message.as_ref(), "three");

        // Case 2: Complete JSON file without trailing newline, then newline + line 3 appended (#26.2)
        let guard2 = TempFileGuard::unique("jsonl_lens_no_trailing_nl_test");
        let path2 = guard2.path();
        std::fs::write(path2, "{\"msg\":\"one\"}\n{\"msg\":\"two\"}").unwrap();

        let source2 = FileLogSource::new(guard2.to_path_buf());
        let mut session2 = LogSession::from_entries(source2.load_entries().unwrap());
        assert_eq!(session2.total_len(), 2);
        assert_eq!(
            session2.entry_at_filtered_pos(1).unwrap().message.as_ref(),
            "two"
        );

        {
            let mut f = OpenOptions::new().append(true).open(path2).unwrap();
            write!(f, "\n{{\"msg\":\"three\"}}\n").unwrap();
        }
        match poll_committed(&source2) {
            Some(LogUpdate::ReplaceLastAndAppend(entries)) => {
                session2.replace_last_and_append_with_search_state(entries, true, false);
            }
            other => panic!("expected ReplaceLastAndAppend, got {other:?}"),
        }
        assert_eq!(session2.total_len(), 3);
        assert_eq!(session2.entry_at_filtered_pos(2).unwrap().line_number, 3);
        assert_eq!(
            session2.entry_at_filtered_pos(2).unwrap().message.as_ref(),
            "three"
        );
    }

    #[cfg(unix)]
    #[test]
    fn poll_follow_detects_rename_rotation_to_larger_and_same_size_files() {
        let guard = TempFileGuard::unique("jsonl_lens_rotation_test");
        let tmp_guard = TempFileGuard::unique("jsonl_lens_rotation_test_new");
        let path = guard.path();
        let tmp = tmp_guard.path();

        // Initial 1-line file
        let initial_content = "{\"msg\":\"old-1\"}\n";
        std::fs::write(path, initial_content).unwrap();
        let source = FileLogSource::new(guard.to_path_buf());
        let initial = source.load_entries().unwrap();
        assert_eq!(initial.len(), 1);

        // Rotate via rename to a LARGER 2-line file (#28)
        std::fs::write(
            tmp,
            "{\"msg\":\"new-first-line\"}\n{\"msg\":\"new-second-line\"}\n",
        )
        .unwrap();
        std::fs::rename(tmp, path).unwrap();
        match poll_committed(&source) {
            Some(LogUpdate::Replace(entries)) => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].line_number, 1);
                assert!(entries[0].is_valid_json);
                assert_eq!(entries[0].message.as_ref(), "new-first-line");
                assert_eq!(entries[1].line_number, 2);
                assert_eq!(entries[1].message.as_ref(), "new-second-line");
            }
            other => panic!("expected Replace on larger rename rotation, got {other:?}"),
        }

        // Rotate via rename to a SAME-SIZE file (#28)
        let same_size = "{\"msg\":\"same-size-line\"}\n{\"msg\":\"same-size-two!!\"}\n";
        assert_eq!(
            same_size.len(),
            "{\"msg\":\"new-first-line\"}\n{\"msg\":\"new-second-line\"}\n".len()
        );
        std::fs::write(tmp, same_size).unwrap();
        std::fs::rename(tmp, path).unwrap();
        match poll_committed(&source) {
            Some(LogUpdate::Replace(entries)) => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].line_number, 1);
                assert_eq!(entries[0].message.as_ref(), "same-size-line");
                assert_eq!(entries[1].line_number, 2);
                assert_eq!(entries[1].message.as_ref(), "same-size-two!!");
            }
            other => panic!("expected Replace on same-size rename rotation, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn named_pipe_disables_follow_and_does_not_erase_loaded_lines() {
        let guard = TempFileGuard::unique("jsonl_lens_fifo_test");
        let fifo_path = guard.to_path_buf();
        let _ = std::fs::remove_file(&fifo_path);
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo should succeed on Unix");
        assert!(status.success());

        let source = FileLogSource::new(fifo_path.clone());
        assert!(!source.supports_follow());

        let writer_path = fifo_path;
        let writer = std::thread::spawn(move || {
            let mut f = OpenOptions::new().write(true).open(&writer_path).unwrap();
            writeln!(f, r#"{{"level":"INFO","msg":"fifo 1"}}"#).unwrap();
            writeln!(f, r#"{{"level":"ERROR","msg":"fifo 2"}}"#).unwrap();
        });

        let loaded = source.load_entries().unwrap();
        writer.join().unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(!source.supports_follow());
        assert!(!source.supports_reload());
        // Polling follow on a FIFO must return Ok(None), never Replace([])
        assert!(poll_committed(&source).is_none());
        // Reloading a FIFO with no writer connected must fail immediately instead of blocking
        let reload_err = source.load_entries().unwrap_err();
        assert!(
            reload_err.contains("not supported"),
            "unexpected reload error: {reload_err}"
        );
    }
}
