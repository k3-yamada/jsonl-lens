use std::collections::VecDeque;
use std::sync::Arc;

use crate::domain::query::ParsedQuery;
use crate::domain::{LevelCounts, LogEntry, LogFilter};

/// Fixed chunk size for `ChunkedEntries`. Keeping chunks small ensures that
/// `Arc::make_mut` during an append overlapping with a background search clones
/// at most `CHUNK_SIZE` entries rather than the entire log buffer.
pub(crate) const CHUNK_SIZE: usize = 4_096;

/// Chunked, copy-on-write log storage with O(1) indexing, O(1) chunked front
/// eviction, and near-zero-cost snapshots for background search threads.
#[derive(Debug, Default, Clone)]
pub struct ChunkedEntries {
    chunks: VecDeque<Arc<Vec<LogEntry>>>,
    front_skip: usize,
    len: usize,
}

/// Immutable snapshot of `ChunkedEntries` safe to send to a background thread.
#[derive(Debug, Clone)]
pub struct ChunkedEntriesSnapshot {
    chunks: Vec<Arc<Vec<LogEntry>>>,
    front_skip: usize,
    len: usize,
}

/// Snapshot captured at the start of an asynchronous background search.
#[derive(Debug, Clone)]
pub struct SearchSnapshot {
    pub entries: ChunkedEntriesSnapshot,
    pub filter: LogFilter,
    pub parsed_query: ParsedQuery,
    pub generation: u64,
    pub snapshot_base_index: usize,
    pub snapshot_len: usize,
}

impl ChunkedEntries {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_vec(mut entries: Vec<LogEntry>) -> Self {
        let len = entries.len();
        let mut chunks = VecDeque::with_capacity(len.div_ceil(CHUNK_SIZE));
        let mut drain = entries.drain(..);
        loop {
            let chunk: Vec<LogEntry> = drain.by_ref().take(CHUNK_SIZE).collect();
            if chunk.is_empty() {
                break;
            }
            chunks.push_back(Arc::new(chunk));
        }
        Self {
            chunks,
            front_skip: 0,
            len,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, idx: usize) -> Option<&LogEntry> {
        if idx >= self.len {
            return None;
        }
        let physical = self.front_skip + idx;
        let chunk_ix = physical / CHUNK_SIZE;
        let in_chunk = physical % CHUNK_SIZE;
        self.chunks.get(chunk_ix).and_then(|c| c.get(in_chunk))
    }

    pub fn push(&mut self, entry: LogEntry) {
        let need_new_chunk = self
            .chunks
            .back()
            .is_none_or(|chunk| chunk.len() >= CHUNK_SIZE);
        if need_new_chunk {
            self.chunks
                .push_back(Arc::new(Vec::with_capacity(CHUNK_SIZE)));
        }
        let last = self.chunks.back_mut().expect("chunk was just ensured");
        Arc::make_mut(last).push(entry);
        self.len += 1;
    }

    /// Pop the last entry from the tail while updating `counts` in O(1).
    pub fn pop_back(&mut self, counts: &mut LevelCounts) -> Option<LogEntry> {
        if self.len == 0 {
            return None;
        }
        let last_chunk = self.chunks.back_mut()?;
        let entry = Arc::make_mut(last_chunk).pop()?;
        counts.remove_entry(&entry);
        self.len -= 1;
        if self.chunks.back().is_some_and(|c| c.is_empty()) {
            self.chunks.pop_back();
        }
        if self.len == 0 {
            self.chunks.clear();
            self.front_skip = 0;
        }
        Some(entry)
    }

    /// Drop `count` oldest entries from the front while updating `counts` in O(count).
    pub fn pop_front_n(&mut self, count: usize, counts: &mut LevelCounts) -> usize {
        let to_drop = count.min(self.len);
        let mut remaining = to_drop;
        while remaining > 0 {
            let avail = self.chunks[0].len() - self.front_skip;
            if remaining >= avail {
                for entry in &self.chunks[0][self.front_skip..] {
                    counts.remove_entry(entry);
                }
                self.chunks.pop_front();
                self.front_skip = 0;
                remaining -= avail;
            } else {
                for entry in &self.chunks[0][self.front_skip..self.front_skip + remaining] {
                    counts.remove_entry(entry);
                }
                self.front_skip += remaining;
                remaining = 0;
            }
        }
        self.len -= to_drop;
        if self.len == 0 {
            self.chunks.clear();
            self.front_skip = 0;
        }
        to_drop
    }

    pub fn snapshot(&self) -> ChunkedEntriesSnapshot {
        ChunkedEntriesSnapshot {
            chunks: self.chunks.iter().cloned().collect(),
            front_skip: self.front_skip,
            len: self.len,
        }
    }

    pub fn iter_from(&self, start_idx: usize) -> impl Iterator<Item = (usize, &LogEntry)> {
        (start_idx.min(self.len)..self.len).filter_map(|i| self.get(i).map(|e| (i, e)))
    }
}

impl ChunkedEntriesSnapshot {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Pure filtering function safe to run on a background thread over a `ChunkedEntriesSnapshot`.
pub fn filter_snapshot(
    snapshot: &ChunkedEntriesSnapshot,
    filter: &LogFilter,
    parsed_query: &ParsedQuery,
) -> Vec<usize> {
    let mut out = Vec::new();
    let mut logical_idx = 0usize;
    let mut skip = snapshot.front_skip;

    for chunk in &snapshot.chunks {
        if logical_idx >= snapshot.len {
            break;
        }
        let start = skip.min(chunk.len());
        skip = 0;
        let remaining = snapshot.len - logical_idx;
        let slice = &chunk[start..chunk.len().min(start + remaining)];
        for entry in slice {
            if filter.matches_with_parsed_query(entry, parsed_query) {
                out.push(logical_idx);
            }
            logical_idx += 1;
        }
    }
    out
}

/// Pre-chunked log entries and precomputed level counts built on a background
/// thread so replacing large datasets on the UI thread stays O(log N).
#[derive(Debug)]
pub struct PreparedEntries {
    entries: ChunkedEntries,
    counts: LevelCounts,
}

impl PreparedEntries {
    pub fn from_vec(entries: Vec<LogEntry>) -> Self {
        let counts = LevelCounts::from_entries(&entries);
        let entries = ChunkedEntries::from_vec(entries);
        Self { entries, counts }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn into_parts(self) -> (ChunkedEntries, LevelCounts) {
        (self.entries, self.counts)
    }
}

#[cfg(test)]
mod tests {
    use super::{CHUNK_SIZE, ChunkedEntries, filter_snapshot};
    use crate::domain::parser::parse_line;
    use crate::domain::query::ParsedQuery;
    use crate::domain::{LevelCounts, LogFilter, LogLevel};

    #[test]
    fn chunked_entries_supports_multi_chunk_eviction_pop_back_and_filtering() {
        let total = CHUNK_SIZE + 5;
        let mut raw = Vec::with_capacity(total);
        for i in 1..=total {
            let level = if i % 2 == 0 { "ERROR" } else { "INFO" };
            raw.push(parse_line(
                i,
                &format!(r#"{{"level":"{level}","msg":"line {i}"}}"#),
            ));
        }

        let mut counts = LevelCounts::from_entries(&raw);
        let mut storage = ChunkedEntries::from_vec(raw);
        assert_eq!(storage.len(), total);
        assert_eq!(storage.get(0).map(|e| e.line_number), Some(1));
        assert_eq!(
            storage.get(CHUNK_SIZE).map(|e| e.line_number),
            Some(CHUNK_SIZE + 1)
        );
        assert!(storage.get(total).is_none());

        // Drop across chunk boundary (leaving 4 entries in the second chunk).
        let dropped = storage.pop_front_n(CHUNK_SIZE + 1, &mut counts);
        assert_eq!(dropped, CHUNK_SIZE + 1);
        assert_eq!(storage.len(), 4);
        assert_eq!(storage.get(0).map(|e| e.line_number), Some(CHUNK_SIZE + 2));
        assert_eq!(counts.total(), 4);

        let snap = storage.snapshot();
        assert_eq!(snap.len(), 4);
        assert!(!snap.is_empty());
        let mut filter = LogFilter::default();
        filter.solo_level(LogLevel::Error);
        let parsed = ParsedQuery::default();
        let error_indices = filter_snapshot(&snap, &filter, &parsed);
        assert_eq!(error_indices, vec![0, 2]);

        let popped = storage.pop_back(&mut counts).unwrap();
        assert_eq!(popped.line_number, total);
        assert_eq!(storage.len(), 3);
        assert_eq!(counts.total(), 3);
    }
}
