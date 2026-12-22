use std::path::PathBuf;

use crate::domain::LogEntry;
use crate::domain::parser::parse_jsonl_str;
use crate::usecase::port::LogSource;

pub struct FileLogSource {
    path: PathBuf,
}

impl FileLogSource {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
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
        let content = std::fs::read_to_string(&self.path)
            .map_err(|err| format!("Failed to read {}: {}", self.path.display(), err))?;
        Ok(parse_jsonl_str(&content))
    }
}
