use std::io::Read;

use crate::domain::LogEntry;
use crate::domain::parser::parse_jsonl_bytes;
use crate::usecase::port::LogSource;

/// Snapshot of piped stdin bytes (or captured read error) so reloads replay the
/// stream and read failures surface in the UI instead of silently falling back
/// to sample logs.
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
