use std::io::{BufRead, BufReader, Read};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::domain::LogEntry;
use crate::domain::parser::{parse_jsonl_bytes, parse_jsonl_bytes_from_line};
use crate::usecase::port::{LogSource, LogUpdate};

const STREAM_BATCH_SIZE: usize = 200;
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Snapshot of piped stdin bytes (or captured read error) used primarily for
/// deterministic unit tests and one-shot buffers.
pub struct StdinLogSource {
    result: Result<Vec<u8>, String>,
}

impl StdinLogSource {
    pub fn read_from_stdin() -> Self {
        let mut buf = Vec::new();
        let result = std::io::stdin()
            .read_to_end(&mut buf)
            .map(|_| buf)
            .map_err(|err| format!("Failed to read stdin: {err}"));
        Self { result }
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self { result: Ok(bytes) }
    }

    pub fn from_string(raw_content: String) -> Self {
        Self {
            result: Ok(raw_content.into_bytes()),
        }
    }

    pub fn from_error(message: impl Into<String>) -> Self {
        Self {
            result: Err(message.into()),
        }
    }
}

impl LogSource for StdinLogSource {
    fn label(&self) -> String {
        "stdin (piped)".to_string()
    }

    fn load_entries(&self) -> Result<Vec<LogEntry>, String> {
        match &self.result {
            Ok(bytes) => Ok(parse_jsonl_bytes(bytes)),
            Err(err) => Err(err.clone()),
        }
    }
}

/// Non-blocking streaming stdin source that opens the window immediately and
/// feeds parsed log batches from a background reader thread.
pub struct StreamingStdinSource {
    receiver: Mutex<Option<Receiver<LogUpdate>>>,
}

impl StreamingStdinSource {
    pub fn spawn_stdin() -> Self {
        Self::from_reader(std::io::stdin())
    }

    pub fn from_reader<R: Read + Send + 'static>(reader: R) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf_reader = BufReader::new(reader);
            let mut line_buf = Vec::new();
            let mut batch: Vec<LogEntry> = Vec::new();
            let mut next_line: usize = 1;
            let mut last_flush = Instant::now();

            loop {
                line_buf.clear();
                match buf_reader.read_until(b'\n', &mut line_buf) {
                    Ok(0) => {
                        if !batch.is_empty() {
                            let _ = tx.send(LogUpdate::Append(std::mem::take(&mut batch)));
                        }
                        break;
                    }
                    Ok(_) => {
                        let (parsed, updated_next) =
                            parse_jsonl_bytes_from_line(&line_buf, next_line);
                        next_line = updated_next;
                        batch.extend(parsed);

                        // Flush immediately on the first batch or when batch size/interval threshold hits.
                        if batch.len() >= STREAM_BATCH_SIZE
                            || last_flush.elapsed() >= STREAM_FLUSH_INTERVAL
                            || next_line <= 2
                        {
                            if !batch.is_empty()
                                && tx
                                    .send(LogUpdate::Append(std::mem::take(&mut batch)))
                                    .is_err()
                            {
                                break;
                            }
                            last_flush = Instant::now();
                        }
                    }
                    Err(err) => {
                        if !batch.is_empty() {
                            let _ = tx.send(LogUpdate::Append(std::mem::take(&mut batch)));
                        }
                        let _ = tx.send(LogUpdate::Error(format!("Failed to read stdin: {err}")));
                        break;
                    }
                }
            }
        });

        Self {
            receiver: Mutex::new(Some(rx)),
        }
    }
}

impl LogSource for StreamingStdinSource {
    fn label(&self) -> String {
        "stdin (streaming)".to_string()
    }

    fn load_entries(&self) -> Result<Vec<LogEntry>, String> {
        Ok(Vec::new())
    }

    fn is_streaming(&self) -> bool {
        true
    }

    fn start_stream(&self) -> Option<Receiver<LogUpdate>> {
        self.receiver.lock().ok().and_then(|mut guard| guard.take())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::StreamingStdinSource;
    use crate::usecase::port::{LogSource, LogUpdate};

    #[test]
    fn streaming_stdin_source_emits_parsed_batches() {
        let input =
            b"{\"level\":\"INFO\",\"msg\":\"one\"}\n{\"level\":\"ERROR\",\"msg\":\"two\"}\n";
        let source = StreamingStdinSource::from_reader(Cursor::new(input.to_vec()));
        assert!(source.is_streaming());

        let rx = source.start_stream().expect("receiver should be available");
        let mut collected = Vec::new();
        while let Ok(update) = rx.recv() {
            if let LogUpdate::Append(entries) = update {
                collected.extend(entries);
            }
        }
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[0].line_number, 1);
        assert_eq!(collected[0].message.as_ref(), "one");
        assert_eq!(collected[1].line_number, 2);
        assert_eq!(collected[1].message.as_ref(), "two");
    }
}
