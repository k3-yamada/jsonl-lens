use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::domain::LogEntry;
use crate::domain::parser::parse_jsonl_bytes_from_line;
use crate::usecase::port::{LogSource, LogUpdate};

#[cfg(unix)]
fn file_identity(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn file_identity(_meta: &Metadata) -> Option<(u64, u64)> {
    None
}

#[derive(Debug, Default)]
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

fn parse_full_and_update_cursor(
    bytes: &[u8],
    file_id: Option<(u64, u64)>,
    cursor: &mut FollowCursor,
) -> Vec<LogEntry> {
    let complete_end = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);

    let (mut entries, next_line) = if complete_end > 0 {
        parse_jsonl_bytes_from_line(&bytes[..complete_end], 1)
    } else {
        (Vec::new(), 1)
    };
    let complete_count = entries.len();

    let tail = &bytes[complete_end..];
    if !tail.is_empty() {
        let (tail_entries, _) = parse_jsonl_bytes_from_line(tail, next_line);
        entries.extend(tail_entries);
    }

    cursor.offset = complete_end as u64;
    cursor.next_line = next_line;
    cursor.has_provisional_tail = entries.len() > complete_count;
    cursor.last_seen_len = bytes.len() as u64;
    cursor.file_id = file_id;

    entries
}

pub struct FileLogSource {
    path: PathBuf,
    is_regular_file: AtomicBool,
    has_loaded: AtomicBool,
    cursor: Mutex<FollowCursor>,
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
            cursor: Mutex::new(FollowCursor {
                offset: 0,
                next_line: 1,
                has_provisional_tail: false,
                last_seen_len: 0,
                file_id: None,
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

        let mut cursor = self
            .cursor
            .lock()
            .map_err(|_| "Follow cursor lock poisoned")?;
        let entries = parse_full_and_update_cursor(&bytes, file_id, &mut cursor);
        self.has_loaded.store(true, Ordering::Relaxed);
        Ok(entries)
    }

    fn supports_follow(&self) -> bool {
        self.is_regular_file.load(Ordering::Relaxed)
    }

    fn supports_reload(&self) -> bool {
        self.is_regular_file.load(Ordering::Relaxed)
    }

    fn poll_follow(&self) -> Result<Option<LogUpdate>, String> {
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

        let (prev_offset, prev_next_line, prev_has_provisional, prev_seen_len, prev_id) = {
            let guard = self
                .cursor
                .lock()
                .map_err(|_| "Follow cursor lock poisoned")?;
            (
                guard.offset,
                guard.next_line,
                guard.has_provisional_tail,
                guard.last_seen_len,
                guard.file_id,
            )
        };

        let rotated = prev_id.is_some() && current_id.is_some() && prev_id != current_id;
        let truncated = file_len < prev_offset || file_len < prev_seen_len;

        // File was rotated (different inode/dev) or truncated: reload from the beginning.
        if rotated || truncated {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;
            let mut cursor = self
                .cursor
                .lock()
                .map_err(|_| "Follow cursor lock poisoned")?;
            let entries = parse_full_and_update_cursor(&bytes, current_id, &mut cursor);
            return Ok(Some(LogUpdate::Replace(entries)));
        }

        if file_len == prev_seen_len {
            return Ok(None);
        }

        // Read newly appended bytes starting from the last complete line boundary (`prev_offset`).
        file.seek(SeekFrom::Start(prev_offset))
            .map_err(|err| format!("Failed to seek {}: {}", self.path.display(), err))?;
        let mut chunk = Vec::new();
        file.read_to_end(&mut chunk)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;

        let complete_end = chunk
            .iter()
            .rposition(|&b| b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);

        let (mut entries, next_line) = if complete_end > 0 {
            parse_jsonl_bytes_from_line(&chunk[..complete_end], prev_next_line)
        } else {
            (Vec::new(), prev_next_line)
        };
        let complete_count = entries.len();

        let tail = &chunk[complete_end..];
        if !tail.is_empty() {
            let (tail_entries, _) = parse_jsonl_bytes_from_line(tail, next_line);
            entries.extend(tail_entries);
        }
        let new_has_provisional = entries.len() > complete_count;

        if let Ok(mut cursor) = self.cursor.lock() {
            cursor.offset = prev_offset + complete_end as u64;
            cursor.next_line = next_line;
            cursor.has_provisional_tail = new_has_provisional;
            cursor.last_seen_len = prev_offset + chunk.len() as u64;
            cursor.file_id = current_id;
        }

        if entries.is_empty() {
            Ok(None)
        } else if prev_has_provisional {
            Ok(Some(LogUpdate::ReplaceLastAndAppend(entries)))
        } else {
            Ok(Some(LogUpdate::Append(entries)))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::Write;

    use super::FileLogSource;
    use crate::usecase::port::{LogSource, LogUpdate};
    use crate::usecase::session::LogSession;

    #[test]
    fn poll_follow_detects_appends_and_truncation() {
        let path = std::env::temp_dir().join("jsonl_lens_follow_test.jsonl");
        std::fs::write(&path, "{\"level\":\"INFO\",\"msg\":\"line 1\"}\n").unwrap();

        let source = FileLogSource::new(path.clone());
        let initial = source.load_entries().unwrap();
        assert_eq!(initial.len(), 1);
        assert!(source.poll_follow().unwrap().is_none());

        // Append a new line
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(f, r#"{{"level":"ERROR","msg":"line 2"}}"#).unwrap();
        }
        match source.poll_follow().unwrap() {
            Some(LogUpdate::Append(entries)) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].line_number, 2);
                assert_eq!(entries[0].message.as_ref(), "line 2");
            }
            other => panic!("expected Append, got {other:?}"),
        }

        // Truncate / rotate file to shorter content
        std::fs::write(&path, "{\"level\":\"WARN\",\"msg\":\"rot\"}\n").unwrap();
        match source.poll_follow().unwrap() {
            Some(LogUpdate::Replace(entries)) => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].line_number, 1);
                assert_eq!(entries[0].message.as_ref(), "rot");
            }
            other => panic!("expected Replace after truncation, got {other:?}"),
        }

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn poll_follow_replaces_partial_trailing_line_and_preserves_line_numbers() {
        // Case 1: Mid-write partial JSON line completed on next follow poll (#26.1)
        let path1 = std::env::temp_dir().join("jsonl_lens_partial_line_test.jsonl");
        std::fs::write(&path1, "{\"msg\":\"one\"}\n{\"msg\":\"tw").unwrap();

        let source1 = FileLogSource::new(path1.clone());
        let mut session1 = LogSession::from_entries(source1.load_entries().unwrap());
        assert_eq!(session1.total_len(), 2);
        assert!(!session1.entry_at_filtered_pos(1).unwrap().is_valid_json);

        {
            let mut f = OpenOptions::new().append(true).open(&path1).unwrap();
            write!(f, "o\"}}\n{{\"msg\":\"three\"}}\n").unwrap();
        }
        match source1.poll_follow().unwrap() {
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
        let _ = std::fs::remove_file(path1);

        // Case 2: Complete JSON file without trailing newline, then newline + line 3 appended (#26.2)
        let path2 = std::env::temp_dir().join("jsonl_lens_no_trailing_nl_test.jsonl");
        std::fs::write(&path2, "{\"msg\":\"one\"}\n{\"msg\":\"two\"}").unwrap();

        let source2 = FileLogSource::new(path2.clone());
        let mut session2 = LogSession::from_entries(source2.load_entries().unwrap());
        assert_eq!(session2.total_len(), 2);
        assert_eq!(
            session2.entry_at_filtered_pos(1).unwrap().message.as_ref(),
            "two"
        );

        {
            let mut f = OpenOptions::new().append(true).open(&path2).unwrap();
            write!(f, "\n{{\"msg\":\"three\"}}\n").unwrap();
        }
        match source2.poll_follow().unwrap() {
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
        let _ = std::fs::remove_file(path2);
    }

    #[cfg(unix)]
    #[test]
    fn poll_follow_detects_rename_rotation_to_larger_and_same_size_files() {
        let path = std::env::temp_dir().join("jsonl_lens_rotation_test.jsonl");
        let tmp = std::env::temp_dir().join("jsonl_lens_rotation_test.jsonl.new");

        // Initial 1-line file
        let initial_content = "{\"msg\":\"old-1\"}\n";
        std::fs::write(&path, initial_content).unwrap();
        let source = FileLogSource::new(path.clone());
        let initial = source.load_entries().unwrap();
        assert_eq!(initial.len(), 1);

        // Rotate via rename to a LARGER 2-line file (#28)
        std::fs::write(
            &tmp,
            "{\"msg\":\"new-first-line\"}\n{\"msg\":\"new-second-line\"}\n",
        )
        .unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        match source.poll_follow().unwrap() {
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
        std::fs::write(&tmp, same_size).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        match source.poll_follow().unwrap() {
            Some(LogUpdate::Replace(entries)) => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].line_number, 1);
                assert_eq!(entries[0].message.as_ref(), "same-size-line");
                assert_eq!(entries[1].line_number, 2);
                assert_eq!(entries[1].message.as_ref(), "same-size-two!!");
            }
            other => panic!("expected Replace on same-size rename rotation, got {other:?}"),
        }

        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(tmp);
    }

    #[cfg(unix)]
    #[test]
    fn named_pipe_disables_follow_and_does_not_erase_loaded_lines() {
        let fifo_path =
            std::env::temp_dir().join(format!("jsonl_lens_fifo_test_{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&fifo_path);
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .expect("mkfifo should succeed on Unix");
        assert!(status.success());

        let source = FileLogSource::new(fifo_path.clone());
        assert!(!source.supports_follow());

        let writer_path = fifo_path.clone();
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
        assert!(source.poll_follow().unwrap().is_none());
        // Reloading a FIFO with no writer connected must fail immediately instead of blocking
        let reload_err = source.load_entries().unwrap_err();
        assert!(
            reload_err.contains("not supported"),
            "unexpected reload error: {reload_err}"
        );

        let _ = std::fs::remove_file(fifo_path);
    }
}
