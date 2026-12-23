use crate::domain::LogEntry;

/// Outbound port for loading structured log entries from any source
/// (local file, built-in sample, stdin, etc.).
pub trait LogSource: Send + Sync + 'static {
    /// Human-readable source label shown in the UI header.
    fn label(&self) -> String;

    /// Load and parse log entries from the underlying source.
    fn load_entries(&self) -> Result<Vec<LogEntry>, String>;
}

/// Outbound port for exporting filtered raw JSONL lines to external storage.
pub trait LogExporter: Send + Sync + 'static {
    /// Persist `content` and return a human-readable destination description (e.g. file path).
    fn export_jsonl(&self, content: &str) -> Result<String, String>;
}
