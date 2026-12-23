use std::io::{BufRead, BufReader, Read};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::domain::LogEntry;
use crate::domain::parser::{parse_jsonl_bytes, parse_jsonl_bytes_from_line};
use crate::usecase::port::{LogSource, LogUpdate};

const STREAM_BATCH_SIZE: usize = 200;
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const STREAM_READER_CAPACITY: usize = 64 * 1024;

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
            let mut buf_reader = BufReader::with_capacity(STREAM_READER_CAPACITY, reader);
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

                        // Flush when:
                        // 1. Batch reached STREAM_BATCH_SIZE (keeps bulk streams batched),
                        // 2. STREAM_FLUSH_INTERVAL elapsed,
                        // 3. First line arrived (immediate visual feedback), or
                        // 4. `buf_reader.buffer()` has no complete line (`\n`) left, meaning
                        //    the next `read_until(b'\n')` may block waiting for future input.
                        if batch.len() >= STREAM_BATCH_SIZE
                            || last_flush.elapsed() >= STREAM_FLUSH_INTERVAL
                            || next_line <= 2
                            || !buf_reader.buffer().contains(&b'\n')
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
    use std::io::{self, Cursor, Read};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::StreamingStdinSource;
    use crate::usecase::port::{LogSource, LogUpdate};

    /// Test reader that yields chunks sent through a channel and blocks when idle
    /// (simulating `tail -f` / live service output without closing EOF).
    struct ChannelReader {
        rx: mpsc::Receiver<Vec<u8>>,
        current: Vec<u8>,
        pos: usize,
    }

    impl ChannelReader {
        fn new() -> (mpsc::Sender<Vec<u8>>, Self) {
            let (tx, rx) = mpsc::channel();
            (
                tx,
                Self {
                    rx,
                    current: Vec::new(),
                    pos: 0,
                },
            )
        }
    }

    impl Read for ChannelReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.current.len() {
                match self.rx.recv() {
                    Ok(chunk) => {
                        self.current = chunk;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let remaining = &self.current[self.pos..];
            let n = remaining.len().min(buf.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pos += n;
            Ok(n)
        }
    }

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

    #[test]
    fn streaming_stdin_flushes_burst_without_waiting_for_next_input() {
        let (writer_tx, reader) = ChannelReader::new();
        let source = StreamingStdinSource::from_reader(reader);
        let rx = source.start_stream().expect("receiver should be available");

        // Write 6 lines in one burst and keep writer_tx alive (no EOF, no 7th line).
        let mut burst = String::new();
        for i in 1..=6 {
            burst.push_str(&format!(r#"{{"level":"ERROR","msg":"burst {i}"}}"#));
            burst.push('\n');
        }
        writer_tx.send(burst.into_bytes()).unwrap();

        let mut received = Vec::new();
        while received.len() < 6 {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(LogUpdate::Append(entries)) => received.extend(entries),
                Ok(other) => panic!("unexpected update: {other:?}"),
                Err(err) => panic!(
                    "timed out waiting for trailing burst lines (got {} of 6): {err}",
                    received.len()
                ),
            }
        }
        assert_eq!(received.len(), 6);
        assert_eq!(received[5].line_number, 6);
        assert_eq!(received[5].message.as_ref(), "burst 6");

        // Explicitly drop writer_tx only after all 6 lines were already received.
        drop(writer_tx);
    }

    #[test]
    fn streaming_stdin_batches_bulk_input_without_one_by_one_sends() {
        let mut bulk = String::new();
        for i in 1..=500 {
            bulk.push_str(&format!(r#"{{"level":"INFO","msg":"line {i}"}}"#));
            bulk.push('\n');
        }
        let source = StreamingStdinSource::from_reader(Cursor::new(bulk.into_bytes()));
        let rx = source.start_stream().expect("receiver should be available");

        let mut batch_count = 0usize;
        let mut total_lines = 0usize;
        while let Ok(update) = rx.recv() {
            if let LogUpdate::Append(entries) = update {
                batch_count += 1;
                total_lines += entries.len();
            }
        }
        assert_eq!(total_lines, 500);
        // Must stay batched (1st line flush + ~3 batches of 200), never 500 single-line sends.
        assert!(
            batch_count <= 10,
            "expected batched sends, got {batch_count} batches for 500 lines"
        );
    }

    #[test]
    fn streaming_stdin_flushes_completed_lines_when_chunk_ends_mid_line() {
        let (writer_tx, reader) = ChannelReader::new();
        let source = StreamingStdinSource::from_reader(reader);
        let rx = source.start_stream().expect("receiver should be available");

        // Send 10 complete lines plus an incomplete 11th line without closing the stream (#32).
        let mut chunk = String::new();
        for i in 1..=10 {
            chunk.push_str(&format!(r#"{{"level":"INFO","msg":"complete {i}"}}"#));
            chunk.push('\n');
        }
        chunk.push_str(r#"{"level":"ERROR","msg":"part"#);
        writer_tx.send(chunk.into_bytes()).unwrap();

        let mut received = Vec::new();
        while received.len() < 10 {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(LogUpdate::Append(entries)) => received.extend(entries),
                Ok(other) => panic!("unexpected update: {other:?}"),
                Err(err) => panic!(
                    "timed out waiting for completed lines before partial tail (got {} of 10): {err}",
                    received.len()
                ),
            }
        }
        assert_eq!(received.len(), 10);
        assert_eq!(received[9].line_number, 10);
        assert_eq!(received[9].message.as_ref(), "complete 10");

        // Now send the remainder of line 11 and close the stream.
        writer_tx.send(b"ial\"}\n".to_vec()).unwrap();
        drop(writer_tx);

        while let Ok(update) = rx.recv_timeout(Duration::from_millis(500)) {
            if let LogUpdate::Append(entries) = update {
                received.extend(entries);
            }
        }
        assert_eq!(received.len(), 11);
        assert_eq!(received[10].line_number, 11);
        assert_eq!(received[10].message.as_ref(), "partial");
    }
}
