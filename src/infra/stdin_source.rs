use std::io::Read;

use crate::domain::LogEntry;
use crate::domain::parser::parse_jsonl_str;
use crate::usecase::port::LogSource;

/// Snapshot of piped stdin content so reloads replay the captured stream.
pub struct StdinLogSource {
    raw_content: String,
}

impl StdinLogSource {
    pub fn read_from_stdin() -> Result<Self, String> {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|err| format!("Failed to read stdin: {err}"))?;
        Ok(Self { raw_content: buf })
    }

    pub fn from_string(raw_content: String) -> Self {
        Self { raw_content }
    }
}

impl LogSource for StdinLogSource {
    fn label(&self) -> String {
        "stdin (piped)".to_string()
    }

    fn load_entries(&self) -> Result<Vec<LogEntry>, String> {
        Ok(parse_jsonl_str(&self.raw_content))
    }
}
