use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::usecase::port::LogExporter;

#[derive(Debug, Default)]
pub struct FileLogExporter {
    target_path: Option<PathBuf>,
}

impl FileLogExporter {
    pub fn with_path(path: PathBuf) -> Self {
        Self {
            target_path: Some(path),
        }
    }
}

impl LogExporter for FileLogExporter {
    fn export_jsonl(&self, content: &str) -> Result<String, String> {
        let path = self.target_path.clone().unwrap_or_else(default_export_path);
        export_jsonl_to_path(&path, content)?;
        Ok(path.display().to_string())
    }
}

/// Write raw JSONL lines to disk verbatim.
pub fn export_jsonl_to_path(path: &Path, content: &str) -> Result<(), String> {
    std::fs::write(path, content)
        .map_err(|err| format!("Failed to export to {}: {}", path.display(), err))
}

/// Build a timestamped export path inside the current working directory.
pub fn default_export_path() -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let filename = format!("jsonl-lens-export-{secs}.jsonl");
    std::env::current_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join(filename)
}
