use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::domain::LogEntry;
use crate::domain::parser::{parse_jsonl_bytes, parse_jsonl_bytes_from_line};
use crate::usecase::port::{LogSource, LogUpdate};

#[derive(Debug, Default)]
struct FollowCursor {
    offset: u64,
    next_line: usize,
}

pub struct FileLogSource {
    path: PathBuf,
    cursor: Mutex<FollowCursor>,
}

impl FileLogSource {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cursor: Mutex::new(FollowCursor {
                offset: 0,
                next_line: 1,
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
        let bytes = std::fs::read(&self.path)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;
        let (entries, next_line) = parse_jsonl_bytes_from_line(&bytes, 1);
        if let Ok(mut cursor) = self.cursor.lock() {
            cursor.offset = bytes.len() as u64;
            cursor.next_line = next_line;
        }
        Ok(entries)
    }

    fn supports_follow(&self) -> bool {
        true
    }

    fn poll_follow(&self) -> Result<Option<LogUpdate>, String> {
        let metadata = std::fs::metadata(&self.path)
            .map_err(|err| format!("Failed to stat {}: {}", self.path.display(), err))?;
        let file_len = metadata.len();

        let (prev_offset, prev_next_line) = {
            let guard = self
                .cursor
                .lock()
                .map_err(|_| "Follow cursor lock poisoned")?;
            (guard.offset, guard.next_line)
        };

        if file_len == prev_offset {
            return Ok(None);
        }

        // File was truncated or rotated: reload from the beginning.
        if file_len < prev_offset {
            let bytes = std::fs::read(&self.path)
                .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;
            let (entries, next_line) = parse_jsonl_bytes_from_line(&bytes, 1);
            if let Ok(mut cursor) = self.cursor.lock() {
                cursor.offset = bytes.len() as u64;
                cursor.next_line = next_line;
            }
            return Ok(Some(LogUpdate::Replace(entries)));
        }

        // Read newly appended bytes starting at `prev_offset`.
        let mut file = File::open(&self.path)
            .map_err(|err| format!("Failed to open {}: {}", self.path.display(), err))?;
        file.seek(SeekFrom::Start(prev_offset))
            .map_err(|err| format!("Failed to seek {}: {}", self.path.display(), err))?;

        let mut chunk = Vec::new();
        file.read_to_end(&mut chunk)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;

        // Only consume up to the last complete newline so partial writes aren't split.
        let Some(last_nl) = chunk.iter().rposition(|&b| b == b'\n') else {
            return Ok(None);
        };
        let complete = &chunk[..=last_nl];
        let new_offset = prev_offset + complete.len() as u64;

        let (entries, next_line) = if prev_offset == 0 {
            let (e, nl) = parse_jsonl_bytes_from_line(complete, 1);
            (e, nl)
        } else {
            parse_jsonl_bytes_from_line(complete, prev_next_line)
        };

        if let Ok(mut cursor) = self.cursor.lock() {
            cursor.offset = new_offset;
            cursor.next_line = next_line;
        }

        if entries.is_empty() {
            // Keep `parse_jsonl_bytes` referenced for consistency if needed.
            let _ = parse_jsonl_bytes(&[]);
            Ok(None)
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
}
