use crate::domain::LogEntry;

/// Outbound port for loading structured log entries from any source
/// (local file, built-in sample, stdin, etc.).
pub trait LogSource: Send + Sync + 'static {
    /// Human-readable source label shown in the UI header.
    fn label(&self) -> String;

    /// Load and parse log entries from the underlying source.
    fn load_entries(&self) -> Result<Vec<LogEntry>, String>;
}
