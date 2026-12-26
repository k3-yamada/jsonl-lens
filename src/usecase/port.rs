use std::sync::mpsc::Receiver;

use crate::domain::LogEntry;

/// Incremental or full update emitted by streaming / tailed log sources.
#[derive(Debug)]
pub enum LogUpdate {
    /// Replace all loaded entries (initial load, reload, or file truncation/rotation).
    Replace(Vec<LogEntry>),
    /// Append newly arrived entries incrementally.
    Append(Vec<LogEntry>),
    /// Replace the provisional last entry (an incomplete trailing line without `\n`)
    /// and append any subsequent entries that arrived together.
    ReplaceLastAndAppend(Vec<LogEntry>),
    /// Surface an I/O error in the UI without falling back to sample data.
    Error(String),
}

/// Receipt for a follow update whose read position is not committed yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowReceipt(pub u64);

/// An update returned by `LogSource::poll_follow` together with the receipt that
/// commits its read position once the update has actually been applied.
#[derive(Debug)]
pub struct FollowUpdate {
    pub update: LogUpdate,
    pub receipt: FollowReceipt,
}

/// Outbound port for loading structured log entries from any source
/// (local file, built-in sample, streaming stdin, etc.).
pub trait LogSource: Send + Sync + 'static {
    /// Human-readable source label shown in the UI header.
    fn label(&self) -> String;

    /// Load and parse all currently available log entries.
    fn load_entries(&self) -> Result<Vec<LogEntry>, String>;

    /// Whether this source delivers entries incrementally via `start_stream`
    /// (e.g. piped `stdin`), allowing the window to open immediately.
    fn is_streaming(&self) -> bool {
        false
    }

    /// Whether this source supports toggling live file tailing (`tail -f`).
    fn supports_follow(&self) -> bool {
        false
    }

    /// Whether this source supports reloading after the initial load
    /// (false for non-regular files such as named pipes / FIFOs, and streaming stdin).
    fn supports_reload(&self) -> bool {
        !self.is_streaming()
    }

    /// Start a background streaming receiver if `is_streaming()` is true.
    fn start_stream(&self) -> Option<Receiver<LogUpdate>> {
        None
    }

    /// Poll for incremental updates (appends or truncation/rotation) when following.
    ///
    /// Polling never consumes input by itself: the caller must pass the returned
    /// receipt to `commit_follow` when it applies the update. An update that is
    /// dropped (stale, cancelled, or superseded by a reload) is simply read again
    /// by a later poll, so no line is lost.
    fn poll_follow(&self) -> Result<Option<FollowUpdate>, String> {
        Ok(None)
    }

    /// Commit the read position of an update returned by `poll_follow`.
    /// Returns `false` when the receipt is stale (the position changed after the
    /// poll, e.g. through a reload); the caller must then discard the update.
    fn commit_follow(&self, _receipt: FollowReceipt) -> bool {
        true
    }
}

/// Outbound port for exporting filtered raw JSONL lines to external storage.
pub trait LogExporter: Send + Sync + 'static {
    /// Persist `content` and return a human-readable destination description (e.g. file path).
    fn export_jsonl(&self, content: &str) -> Result<String, String>;
}
