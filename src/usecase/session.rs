use std::collections::VecDeque;
use std::sync::Arc;

use crate::domain::query::{ParsedQuery, close_unclosed_quote, format_field_filter_token};
use crate::domain::{LevelCounts, LogEntry, LogFilter};

/// Fixed chunk size for `ChunkedEntries`. Keeping chunks small ensures that
/// `Arc::make_mut` during an append overlapping with a background search clones
/// at most `CHUNK_SIZE` entries rather than the entire log buffer.
const CHUNK_SIZE: usize = 4_096;

/// Default cap on retained entries during long-running streaming/tailing so
/// unbounded streams cannot exhaust memory. Not applied to initial file loads.
pub const DEFAULT_MAX_ENTRIES: usize = 1_000_000;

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

    pub fn iter(&self) -> impl Iterator<Item = &LogEntry> {
        (0..self.len).filter_map(|i| self.get(i))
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

/// Pure filtering function safe to run on a background thread over a slice.
pub fn filter_entries(
    entries: &[LogEntry],
    filter: &LogFilter,
    parsed_query: &ParsedQuery,
) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(ix, entry)| {
            filter
                .matches_with_parsed_query(entry, parsed_query)
                .then_some(ix)
        })
        .collect()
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
}

/// Application-layer state machine managing loaded log entries, active filters,
/// level counts, retention state, and cursor selection without any UI framework dependency.
#[derive(Debug)]
pub struct LogSession {
    entries: ChunkedEntries,
    /// Monotonic entry ID of `entries.get(0)`. Incremented on front eviction so
    /// `filtered_indices` never needs an O(N) re-indexing pass.
    base_index: usize,
    /// Sorted monotonic entry IDs (`>= base_index`) matching the active filter.
    filtered_indices: VecDeque<usize>,
    counts: LevelCounts,
    filter: LogFilter,
    parsed_query: ParsedQuery,
    /// Selection anchored to the monotonic entry ID (`>= base_index`) so filter
    /// changes keep the same log entry selected whenever it remains visible.
    selected_entry_id: Option<usize>,
    /// Cached position of `selected_entry_id` inside `filtered_indices`.
    selected_pos: Option<usize>,
    /// Explicit user intent to stay pinned to the latest visible row when follow mode is active.
    /// Mutated ONLY by user selection / follow operations — never by search, append, eviction, or reload.
    stick_to_tail: bool,
    /// Configured retention cap for streaming/follow appends.
    max_entries: usize,
    /// Effective retention cap for appends: `max(max_entries, loaded_file_len)`
    /// so following a file that already exceeded `max_entries` does not immediately
    /// discard loaded lines.
    effective_max_entries: usize,
    /// Number of oldest entries discarded during streaming/follow due to the cap.
    dropped_count: usize,
    /// Monotonically increasing generation bumped on `replace_entries` or
    /// `replace_last_and_append` so stale background search indices are rejected.
    generation: u64,
}

impl Default for LogSession {
    fn default() -> Self {
        Self {
            entries: ChunkedEntries::new(),
            base_index: 0,
            filtered_indices: VecDeque::new(),
            counts: LevelCounts::default(),
            filter: LogFilter::default(),
            parsed_query: ParsedQuery::default(),
            selected_entry_id: None,
            selected_pos: None,
            stick_to_tail: true,
            max_entries: DEFAULT_MAX_ENTRIES,
            effective_max_entries: DEFAULT_MAX_ENTRIES,
            dropped_count: 0,
            generation: 0,
        }
    }
}

impl LogSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        self.max_entries = cap;
        self.effective_max_entries = cap.max(self.entries.len());
        self
    }

    pub fn with_stick_to_tail(mut self, stick_to_tail: bool) -> Self {
        self.stick_to_tail = stick_to_tail;
        self
    }

    pub fn stick_to_tail(&self) -> bool {
        self.stick_to_tail
    }

    pub fn from_entries(entries: Vec<LogEntry>) -> Self {
        let mut session = Self::new().with_stick_to_tail(false);
        session.replace_entries(entries);
        session
    }

    /// Replace all loaded entries with pre-chunked `PreparedEntries` without
    /// running the active filter synchronously. Never modifies `stick_to_tail`;
    /// re-anchors selection by `line_number` in O(log N) binary search.
    /// Returns the displaced `ChunkedEntries` for off-thread deallocation.
    pub fn replace_prepared_entries_without_filter(
        &mut self,
        prepared: PreparedEntries,
    ) -> ChunkedEntries {
        let prev_line_number = self
            .selected_entry_id
            .and_then(|id| id.checked_sub(self.base_index))
            .and_then(|idx| self.entries.get(idx))
            .map(|e| e.line_number);
        self.counts = prepared.counts;
        self.base_index = 0;
        self.dropped_count = 0;
        self.effective_max_entries = self.max_entries.max(prepared.entries.len());
        let old_entries = std::mem::replace(&mut self.entries, prepared.entries);
        self.generation = self.generation.wrapping_add(1);
        self.filtered_indices.clear();
        self.selected_pos = None;

        self.selected_entry_id = prev_line_number.and_then(|line_no| {
            if self.entries.is_empty() {
                return None;
            }
            // Binary search on ascending line numbers lands on exact match or nearest surviving line.
            let mut lo = 0usize;
            let mut hi = self.entries.len();
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self
                    .entries
                    .get(mid)
                    .is_some_and(|e| e.line_number < line_no)
                {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            Some(lo.min(self.entries.len() - 1))
        });
        old_entries
    }

    /// Replace all loaded entries without running the active filter synchronously.
    pub fn replace_entries_without_filter(&mut self, entries: Vec<LogEntry>) -> ChunkedEntries {
        self.replace_prepared_entries_without_filter(PreparedEntries::from_vec(entries))
    }

    /// Replace all loaded entries (e.g. on initial file load, reload, or rotation).
    /// File loads are never truncated by `max_entries`; if the loaded file exceeds
    /// `max_entries`, the effective follow cap expands to preserve loaded lines.
    /// Returns the displaced `ChunkedEntries` so UI callers can drop large buffers
    /// on a background thread without stalling rendering.
    pub fn replace_entries(&mut self, entries: Vec<LogEntry>) -> ChunkedEntries {
        let old_entries = self.replace_entries_without_filter(entries);
        self.rebuild_filtered();
        old_entries
    }

    /// Snap selection to the last filtered row without changing `stick_to_tail`.
    fn snap_selection_to_last(&mut self) -> bool {
        if let Some(last) = self.filtered_indices.len().checked_sub(1) {
            self.selected_pos = Some(last);
            self.selected_entry_id = Some(self.filtered_indices[last]);
            true
        } else {
            false
        }
    }

    /// Append newly arrived entries incrementally without rescanning existing rows.
    pub fn append_entries(&mut self, new_entries: Vec<LogEntry>, auto_follow: bool) -> bool {
        self.append_entries_with_search_state(new_entries, auto_follow, false)
    }

    /// Replace the provisional trailing entry (e.g. an incomplete line without `\n`)
    /// and append any following entries that arrived with it.
    pub fn replace_last_and_append_with_search_state(
        &mut self,
        new_entries: Vec<LogEntry>,
        auto_follow: bool,
        defer_filter_update: bool,
    ) -> bool {
        if !self.entries.is_empty() {
            let last_id = self.base_index + self.entries.len() - 1;
            self.entries.pop_back(&mut self.counts);
            if self.filtered_indices.back() == Some(&last_id) {
                self.filtered_indices.pop_back();
            }
            if self.selected_entry_id == Some(last_id) {
                if self.filtered_indices.is_empty() {
                    self.selected_pos = None;
                    self.selected_entry_id = None;
                } else {
                    self.snap_selection_to_last();
                }
            }
            self.generation = self.generation.wrapping_add(1);
        }

        let followed =
            self.append_entries_with_search_state(new_entries, auto_follow, defer_filter_update);
        if !defer_filter_update
            && auto_follow
            && self.stick_to_tail
            && self.snap_selection_to_last()
        {
            true
        } else {
            followed
        }
    }

    /// Append newly arrived entries incrementally. When `defer_filter_update` is true
    /// (a background search for a new filter is currently running), `filtered_indices`
    /// is not mixed with new-filter matches; instead, `apply_background_search_result`
    /// will catch up the appended range once the search finishes.
    pub fn append_entries_with_search_state(
        &mut self,
        new_entries: Vec<LogEntry>,
        auto_follow: bool,
        defer_filter_update: bool,
    ) -> bool {
        if new_entries.is_empty() {
            return false;
        }
        let start_id = self.base_index + self.entries.len();

        for (offset, entry) in new_entries.into_iter().enumerate() {
            self.counts.add_entry(&entry);
            let entry_id = start_id + offset;
            if !defer_filter_update
                && self
                    .filter
                    .matches_with_parsed_query(&entry, &self.parsed_query)
            {
                self.filtered_indices.push_back(entry_id);
            }
            self.entries.push(entry);
        }

        // Enforce retention cap in whole-chunk increments (4,096 entries) for large
        // caps so each eviction stays well under 8ms on the UI thread, while keeping
        // exact eviction for small caps (< CHUNK_SIZE) used in tests.
        let evict_slack = if self.effective_max_entries >= CHUNK_SIZE {
            CHUNK_SIZE
        } else {
            0
        };
        if self.entries.len() > self.effective_max_entries + evict_slack {
            let drop_count = self.entries.len() - self.effective_max_entries;
            let dropped = self.entries.pop_front_n(drop_count, &mut self.counts);
            self.base_index += dropped;
            self.dropped_count += dropped;

            // Pop only evicted IDs from the front of `filtered_indices` — O(evicted), no O(N) shift.
            let mut cut = 0usize;
            while self
                .filtered_indices
                .front()
                .is_some_and(|&id| id < self.base_index)
            {
                self.filtered_indices.pop_front();
                cut += 1;
            }

            if self.filtered_indices.is_empty() {
                self.selected_pos = None;
                if self
                    .selected_entry_id
                    .is_some_and(|id| id < self.base_index)
                {
                    self.selected_entry_id = None;
                }
            } else if let Some(prev_id) = self.selected_entry_id {
                if prev_id < self.base_index {
                    self.selected_pos = Some(0);
                    self.selected_entry_id = Some(self.filtered_indices[0]);
                } else if let Some(pos) = self.selected_pos {
                    self.selected_pos = Some(pos.saturating_sub(cut));
                }
            }
        }

        if !defer_filter_update && self.selected_pos.is_none() && !self.filtered_indices.is_empty()
        {
            self.selected_pos = Some(0);
            self.selected_entry_id = Some(self.filtered_indices[0]);
        }

        !defer_filter_update && auto_follow && self.stick_to_tail && self.snap_selection_to_last()
    }

    pub fn total_len(&self) -> usize {
        self.entries.len()
    }

    pub fn dropped_count(&self) -> usize {
        self.dropped_count
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn filtered_len(&self) -> usize {
        self.filtered_indices.len()
    }

    pub fn counts(&self) -> LevelCounts {
        self.counts
    }

    pub fn filter(&self) -> &LogFilter {
        &self.filter
    }

    pub fn selected_pos(&self) -> Option<usize> {
        self.selected_pos
    }

    pub fn entry_at_filtered_pos(&self, pos: usize) -> Option<&LogEntry> {
        let entry_id = *self.filtered_indices.get(pos)?;
        let idx = entry_id.checked_sub(self.base_index)?;
        self.entries.get(idx)
    }

    pub fn selected_entry(&self) -> Option<&LogEntry> {
        self.selected_pos
            .and_then(|pos| self.entry_at_filtered_pos(pos))
    }

    /// Collect all currently filtered entries as verbatim raw JSONL lines
    /// separated by newlines (preserving original formatting, large numbers, and duplicate keys).
    pub fn filtered_raw_lines_jsonl(&self) -> String {
        let mut out = String::new();
        for &entry_id in &self.filtered_indices {
            if let Some(idx) = entry_id.checked_sub(self.base_index)
                && let Some(entry) = self.entries.get(idx)
            {
                out.push_str(&entry.raw_json);
                out.push('\n');
            }
        }
        out
    }

    pub fn select_pos(&mut self, pos: usize) -> Option<usize> {
        let entry_id = *self.filtered_indices.get(pos)?;
        self.selected_entry_id = Some(entry_id);
        self.selected_pos = Some(pos);
        self.stick_to_tail = pos + 1 == self.filtered_indices.len();
        Some(pos)
    }

    pub fn select_next(&mut self) -> Option<usize> {
        if self.filtered_indices.is_empty() {
            return None;
        }
        let next = self
            .selected_pos
            .map(|p| (p + 1).min(self.filtered_indices.len() - 1))
            .unwrap_or(0);
        self.select_pos(next)
    }

    pub fn select_prev(&mut self) -> Option<usize> {
        if self.filtered_indices.is_empty() {
            return None;
        }
        let prev = self.selected_pos.map(|p| p.saturating_sub(1)).unwrap_or(0);
        self.select_pos(prev)
    }

    pub fn select_first(&mut self) -> Option<usize> {
        self.select_pos(0)
    }

    pub fn select_last(&mut self) -> Option<usize> {
        self.stick_to_tail = true;
        let last = self.filtered_indices.len().checked_sub(1)?;
        self.select_pos(last)
    }

    /// Snapshot the current entries, filter state, generation, base_index, and length for background filtering.
    pub fn snapshot_for_search(&self) -> SearchSnapshot {
        SearchSnapshot {
            entries: self.entries.snapshot(),
            filter: self.filter.clone(),
            parsed_query: self.parsed_query.clone(),
            generation: self.generation,
            snapshot_base_index: self.base_index,
            snapshot_len: self.entries.len(),
        }
    }

    /// Apply indices computed by a background search.
    /// - Returns `false` if `generation` changed (due to `replace_entries` or
    ///   `replace_last_and_append`), signaling that the caller must re-run the search.
    /// - Front evictions do NOT invalidate the search: indices from the snapshot are
    ///   shifted using `snapshot_base_index` vs `self.base_index`, evicted IDs are
    ///   dropped, and newly appended entries after `snapshot_end_id` are caught up.
    /// - If `auto_follow` is true and `stick_to_tail` is true, snaps selection to
    ///   the new last visible row without modifying `stick_to_tail` (#33, #36, #40).
    pub fn apply_background_search_result(
        &mut self,
        snapshot_generation: u64,
        snapshot_base_index: usize,
        snapshot_len: usize,
        indices: Vec<usize>,
        auto_follow: bool,
    ) -> bool {
        if snapshot_generation != self.generation {
            return false;
        }
        let snapshot_end_id = snapshot_base_index.saturating_add(snapshot_len);

        // Retain surviving matches from the snapshot using monotonic entry IDs.
        let mut merged_ids: VecDeque<usize> = indices
            .into_iter()
            .filter_map(|idx| {
                let id = snapshot_base_index.checked_add(idx)?;
                (id >= self.base_index).then_some(id)
            })
            .collect();

        // Catch up any entries appended after `snapshot_end_id` (clamped if evicted past it).
        let catchup_start_idx = snapshot_end_id.saturating_sub(self.base_index);
        for (idx, entry) in self.entries.iter_from(catchup_start_idx) {
            if self
                .filter
                .matches_with_parsed_query(entry, &self.parsed_query)
            {
                merged_ids.push_back(self.base_index + idx);
            }
        }

        self.apply_filtered_ids(merged_ids);
        if auto_follow && self.stick_to_tail {
            self.snap_selection_to_last();
        }
        true
    }

    pub fn toggle_error_state(&mut self) {
        self.filter.show_error = !self.filter.show_error;
    }

    pub fn toggle_warn_state(&mut self) {
        self.filter.show_warn = !self.filter.show_warn;
    }

    pub fn toggle_info_state(&mut self) {
        self.filter.show_info = !self.filter.show_info;
    }

    pub fn toggle_debug_state(&mut self) {
        self.filter.show_debug = !self.filter.show_debug;
    }

    pub fn toggle_trace_state(&mut self) {
        self.filter.show_trace = !self.filter.show_trace;
    }

    pub fn toggle_other_state(&mut self) {
        self.filter.show_other = !self.filter.show_other;
    }

    pub fn solo_level_state(&mut self, level: crate::domain::LogLevel) {
        self.filter.solo_level(level);
    }

    pub fn toggle_invalid_only_state(&mut self) {
        self.filter.only_invalid_json = !self.filter.only_invalid_json;
    }

    pub fn reset_filters_state(&mut self) {
        self.filter = LogFilter::default();
        self.parsed_query = ParsedQuery::default();
    }

    pub fn set_query_state(&mut self, query: impl Into<String>) {
        self.filter.query = query.into();
        self.parsed_query = ParsedQuery::parse(&self.filter.query);
    }

    pub fn push_query_str_state(&mut self, text: &str) {
        self.filter.query.push_str(text);
        self.parsed_query = ParsedQuery::parse(&self.filter.query);
    }

    pub fn pop_query_char_state(&mut self) {
        self.filter.query.pop();
        self.parsed_query = ParsedQuery::parse(&self.filter.query);
    }

    pub fn append_field_filter_state(&mut self, key: &str, value: &str) -> Option<String> {
        if self.parsed_query.contains_positive_field_filter(key, value) {
            return None;
        }
        let token = format_field_filter_token(key, value);
        let existing = close_unclosed_quote(&self.filter.query);
        let next = if existing.trim().is_empty() {
            token.clone()
        } else {
            format!("{existing} {token}")
        };
        self.set_query_state(next);
        Some(token)
    }

    pub fn toggle_error(&mut self) {
        self.toggle_error_state();
        self.rebuild_filtered();
    }

    pub fn toggle_warn(&mut self) {
        self.toggle_warn_state();
        self.rebuild_filtered();
    }

    pub fn toggle_info(&mut self) {
        self.toggle_info_state();
        self.rebuild_filtered();
    }

    pub fn toggle_debug(&mut self) {
        self.toggle_debug_state();
        self.rebuild_filtered();
    }

    pub fn toggle_trace(&mut self) {
        self.toggle_trace_state();
        self.rebuild_filtered();
    }

    pub fn toggle_other(&mut self) {
        self.toggle_other_state();
        self.rebuild_filtered();
    }

    pub fn solo_level(&mut self, level: crate::domain::LogLevel) {
        self.solo_level_state(level);
        self.rebuild_filtered();
    }

    pub fn toggle_invalid_only(&mut self) {
        self.toggle_invalid_only_state();
        self.rebuild_filtered();
    }

    pub fn reset_filters(&mut self) {
        self.reset_filters_state();
        self.rebuild_filtered();
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.set_query_state(query);
        self.rebuild_filtered();
    }

    pub fn push_query_str(&mut self, text: &str) {
        self.push_query_str_state(text);
        self.rebuild_filtered();
    }

    pub fn pop_query_char(&mut self) {
        self.pop_query_char_state();
        self.rebuild_filtered();
    }

    /// Append a positive `key:value` click-filter token unless an equivalent
    /// non-negated field filter is already present in the parsed query.
    /// Returns `Some(token)` when appended, or `None` when skipped as duplicate.
    pub fn append_field_filter(&mut self, key: &str, value: &str) -> Option<String> {
        let token = self.append_field_filter_state(key, value)?;
        self.rebuild_filtered();
        Some(token)
    }

    pub fn rebuild_filtered(&mut self) {
        let snapshot = self.entries.snapshot();
        let indices = filter_snapshot(&snapshot, &self.filter, &self.parsed_query);
        self.apply_filtered_indices(indices);
    }

    pub fn rebuild_filtered_with_follow(&mut self, auto_follow: bool) {
        self.rebuild_filtered();
        if auto_follow && self.stick_to_tail {
            self.snap_selection_to_last();
        }
    }

    /// Apply precomputed 0-based filtered indices (e.g. from a background search task)
    /// while preserving selection on the same entry or nearest surviving neighbor.
    pub fn apply_filtered_indices(&mut self, filtered_indices: Vec<usize>) {
        let base = self.base_index;
        let ids: VecDeque<usize> = filtered_indices.into_iter().map(|idx| base + idx).collect();
        self.apply_filtered_ids(ids);
    }

    fn apply_filtered_ids(&mut self, filtered_ids: VecDeque<usize>) {
        self.filtered_indices = filtered_ids;
        if self.filtered_indices.is_empty() {
            // Keep `selected_entry_id` intact so clearing or editing a transient
            // 0-match query restores the previously selected entry.
            self.selected_pos = None;
            return;
        }

        let Some(prev_id) = self.selected_entry_id else {
            self.selected_pos = Some(0);
            self.selected_entry_id = Some(self.filtered_indices[0]);
            return;
        };

        // `filtered_indices` is strictly ascending, so `binary_search` finds either
        // the exact entry or the nearest surviving neighbor.
        let pos = match self.filtered_indices.binary_search(&prev_id) {
            Ok(exact_pos) => exact_pos,
            Err(insert_pos) => {
                if insert_pos == 0 {
                    0
                } else if insert_pos >= self.filtered_indices.len() {
                    self.filtered_indices.len() - 1
                } else {
                    let before_dist = prev_id - self.filtered_indices[insert_pos - 1];
                    let after_dist = self.filtered_indices[insert_pos] - prev_id;
                    if before_dist <= after_dist {
                        insert_pos - 1
                    } else {
                        insert_pos
                    }
                }
            }
        };

        self.selected_pos = Some(pos);
        self.selected_entry_id = Some(self.filtered_indices[pos]);
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::LogLevel;
    use crate::domain::parser::{parse_jsonl_bytes_from_line, parse_jsonl_str};
    use crate::usecase::session::{LogSession, filter_snapshot};

    fn fixture() -> &'static str {
        r#"{"timestamp":"2026-12-22T00:00:01Z","level":"INFO","service":"api","message":"A"}
{"timestamp":"2026-12-22T00:00:02Z","level":"ERROR","service":"checkout","message":"B","status":504}
{"timestamp":"2026-12-22T00:00:03Z","level":"INFO","service":"api","message":"C"}
{"timestamp":"2026-12-22T00:00:04Z","level":"INFO","service":"api","message":"D"}
malformed raw stderr line"#
    }

    #[test]
    fn preserves_selected_entry_across_filter_toggles_and_resets() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));

        // Select row 2 (line #3, INFO "C")
        session.select_pos(2);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));

        // Hide ERROR -> line #3 is still visible and must remain selected (now at filtered pos 1)
        session.toggle_error();
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));
        assert_eq!(session.selected_pos(), Some(1));

        // Show only invalid JSON -> line #3 is hidden, nearest surviving neighbor is line #5
        session.toggle_invalid_only();
        assert_eq!(session.filtered_len(), 1);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(5));

        // Reset filters -> line #5 remains selected at filtered pos 4
        session.reset_filters();
        assert_eq!(session.filtered_len(), 5);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(5));
        assert_eq!(session.selected_pos(), Some(4));
    }

    #[test]
    fn typing_field_query_char_by_char_and_transient_zero_matches_preserve_selection() {
        let mut session = LogSession::from_entries(parse_jsonl_str(
            r#"{"level":"INFO","service":"api","message":"first"}
{"level":"INFO","service":"checkout","message":"second"}
{"level":"ERROR","service":"checkout","message":"third"}"#,
        ));

        session.select_last();
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));

        // Typing `service:checkout` char by char keeps line #3 selected the whole time
        for ch in "service:checkout".chars() {
            let mut buf = [0u8; 4];
            session.push_query_str(ch.encode_utf8(&mut buf));
            assert_eq!(
                session.selected_entry().map(|e| e.line_number),
                Some(3),
                "selection jumped while typing `{}`",
                session.filter().query
            );
        }

        // Transient 0-match query, then backspacing back to valid match restores line #3
        session.push_query_str("z");
        assert_eq!(session.filtered_len(), 0);
        assert!(session.selected_entry().is_none());

        session.pop_query_char();
        assert_eq!(session.filtered_len(), 2);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));
    }

    #[test]
    fn reload_preserves_selected_line_number() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));
        session.select_pos(3);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(4));

        session.replace_entries(parse_jsonl_str(fixture()));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(4));
        assert_eq!(session.counts().error, 1);
        assert_eq!(session.counts().invalid_json, 1);
    }

    #[test]
    fn append_field_filter_deduplicates_using_parsed_tokens() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));

        // Negated filter must not block positive click-filter
        session.set_query("-level:error");
        assert_eq!(
            session.append_field_filter("level", "error"),
            Some("level:error".to_string())
        );
        // Duplicate positive filter is skipped (case-insensitive)
        assert_eq!(session.append_field_filter("LEVEL", "ERROR"), None);

        // Substring key collision (`order_id:12` must not block `id:12`)
        session.set_query("order_id:12");
        assert_eq!(
            session.append_field_filter("id", "12"),
            Some("id:12".to_string())
        );
        assert_eq!(session.filter().query, "order_id:12 id:12");

        // Quoted value and quoted key deduplication
        session.set_query("");
        assert_eq!(
            session.append_field_filter("reason", "out of stock"),
            Some(r#"reason:"out of stock""#.to_string())
        );
        assert_eq!(session.append_field_filter("reason", "out of stock"), None);

        assert_eq!(
            session.append_field_filter("k8s:app", "web"),
            Some(r#""k8s:app":web"#.to_string())
        );
        assert_eq!(session.append_field_filter("k8s:app", "web"), None);
    }

    #[test]
    fn append_field_filter_closes_unclosed_quote_into_separate_conditions() {
        let mut session = LogSession::from_entries(parse_jsonl_str(
            r#"{"level":"INFO","service":"checkout","msg":"A"}
{"level":"INFO","service":"api","msg":"A"}"#,
        ));

        session.set_query(r#"msg:"A"#);
        assert_eq!(
            session.append_field_filter("service", "checkout"),
            Some("service:checkout".to_string())
        );
        assert_eq!(session.filter().query, r#"msg:"A" service:checkout"#);
        assert_eq!(session.filtered_len(), 1);
        assert_eq!(
            session.selected_entry().and_then(|e| e.target.as_deref()),
            Some("checkout")
        );

        // Dangling empty quote must not turn into explicit msg:""
        session.set_query(r#"msg:""#);
        assert_eq!(
            session.append_field_filter("service", "checkout"),
            Some("service:checkout".to_string())
        );
        assert_eq!(session.filter().query, "msg: service:checkout");
        assert_eq!(session.filtered_len(), 1);
    }

    #[test]
    fn append_entries_preserves_older_selection_and_auto_follows_only_at_end() {
        let mut session = LogSession::from_entries(parse_jsonl_str(
            r#"{"level":"INFO","msg":"line 1"}
{"level":"INFO","msg":"line 2"}"#,
        ));

        // Cursor starts at row 0 (older line, NOT pinned to tail)
        assert_eq!(session.selected_pos(), Some(0));
        assert!(!session.stick_to_tail());

        let (batch1, next_line) =
            parse_jsonl_bytes_from_line(br#"{"level":"ERROR","msg":"line 3"}"#, 3);
        assert_eq!(next_line, 4);
        let followed = session.append_entries(batch1, true);
        assert!(!followed);
        assert_eq!(session.total_len(), 3);
        assert_eq!(session.filtered_len(), 3);
        assert_eq!(session.counts().error, 1);
        assert_eq!(session.selected_pos(), Some(0));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(1));

        // Move to the end, then append with auto_follow = true -> advances to new last row
        session.select_last();
        assert!(session.stick_to_tail());
        let (batch2, _) = parse_jsonl_bytes_from_line(br#"{"level":"WARN","msg":"line 4"}"#, 4);
        let followed = session.append_entries(batch2, true);
        assert!(followed);
        assert_eq!(session.selected_pos(), Some(3));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(4));

        // Append with auto_follow = false while at end -> stays on line 4
        let (batch3, _) = parse_jsonl_bytes_from_line(br#"{"level":"INFO","msg":"line 5"}"#, 5);
        let followed = session.append_entries(batch3, false);
        assert!(!followed);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(4));
    }

    #[test]
    fn append_entries_enforces_max_entries_retention_cap_and_tracks_dropped_count() {
        let mut session = LogSession::new().with_max_entries(3);
        let entries = parse_jsonl_str(
            r#"{"level":"INFO","msg":"1"}
{"level":"WARN","msg":"2"}
{"level":"ERROR","msg":"3"}"#,
        );
        session.append_entries(entries, true);
        assert_eq!(session.total_len(), 3);
        assert_eq!(session.dropped_count(), 0);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));

        let (more, _) = parse_jsonl_bytes_from_line(
            b"{\"level\":\"DEBUG\",\"msg\":\"4\"}\n{\"level\":\"INFO\",\"msg\":\"5\"}\n",
            4,
        );
        session.append_entries(more, true);
        assert_eq!(session.total_len(), 3);
        assert_eq!(session.dropped_count(), 2);
        assert_eq!(session.filtered_len(), 3);
        assert_eq!(
            session.entry_at_filtered_pos(0).map(|e| e.line_number),
            Some(3)
        );
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(5));
        assert_eq!(session.counts().error, 1);
        assert_eq!(session.counts().debug, 1);
        assert_eq!(session.counts().info, 1);
        assert_eq!(session.counts().warn, 0);
    }

    #[test]
    fn file_replace_entries_never_drops_lines_and_expands_follow_cap() {
        let mut session = LogSession::new().with_max_entries(3);
        let entries = parse_jsonl_str(
            r#"{"level":"INFO","msg":"1"}
{"level":"INFO","msg":"2"}
{"level":"INFO","msg":"3"}
{"level":"INFO","msg":"4"}
{"level":"INFO","msg":"5"}"#,
        );
        session.replace_entries(entries);
        // All 5 lines must be retained without silent dropping (#27)
        assert_eq!(session.total_len(), 5);
        assert_eq!(session.dropped_count(), 0);
        assert_eq!(
            session.entry_at_filtered_pos(0).map(|e| e.line_number),
            Some(1)
        );

        // Following after loading 5 lines keeps cap at max(5, 3) = 5, so 1 new line drops only 1
        let (extra, _) = parse_jsonl_bytes_from_line(br#"{"level":"ERROR","msg":"6"}"#, 6);
        session.append_entries(extra, true);
        assert_eq!(session.total_len(), 5);
        assert_eq!(session.dropped_count(), 1);
        assert_eq!(
            session.entry_at_filtered_pos(0).map(|e| e.line_number),
            Some(2)
        );
    }

    #[test]
    fn background_search_catches_up_appends_and_evictions_without_restarting() {
        let mut session = LogSession::new().with_max_entries(10);
        let mut initial = String::new();
        for i in 1..=10 {
            let lvl = if i % 5 == 0 { "ERROR" } else { "INFO" };
            initial.push_str(&format!(r#"{{"level":"{lvl}","msg":"line {i}"}}"#));
            initial.push('\n');
        }
        session.append_entries(parse_jsonl_str(&initial), false);
        assert_eq!(session.total_len(), 10);

        // Case 1: Append while search is in-flight (no eviction) -> caught up on 1st pass
        let mut session_no_evict = LogSession::new().with_max_entries(100);
        session_no_evict.append_entries(parse_jsonl_str(&initial), false);
        session_no_evict.set_query_state("level:error");
        let snap = session_no_evict.snapshot_for_search();
        let indices = filter_snapshot(&snap.entries, &snap.filter, &snap.parsed_query);
        assert_eq!(indices.len(), 2);

        let (extra, _) = parse_jsonl_bytes_from_line(br#"{"level":"ERROR","msg":"line 11"}"#, 11);
        session_no_evict.append_entries_with_search_state(extra, false, true);
        let applied = session_no_evict.apply_background_search_result(
            snap.generation,
            snap.snapshot_base_index,
            snap.snapshot_len,
            indices,
            false,
        );
        assert!(applied);
        assert_eq!(session_no_evict.filtered_len(), 3);

        // Case 2: Heavy front eviction while search is in-flight -> completes on 1st pass via base_index (#34.1)
        session.set_query_state("level:error");
        let snap1 = session.snapshot_for_search();
        let indices1 = filter_snapshot(&snap1.entries, &snap1.filter, &snap1.parsed_query);
        let (evicting, _) = parse_jsonl_bytes_from_line(
            b"{\"level\":\"INFO\",\"msg\":\"11\"}\n{\"level\":\"ERROR\",\"msg\":\"12\"}\n{\"level\":\"INFO\",\"msg\":\"13\"}\n{\"level\":\"INFO\",\"msg\":\"14\"}\n{\"level\":\"INFO\",\"msg\":\"15\"}\n",
            11,
        );
        session.append_entries_with_search_state(evicting, false, true);
        // Must succeed on the very first apply without restarting!
        assert!(session.apply_background_search_result(
            snap1.generation,
            snap1.snapshot_base_index,
            snap1.snapshot_len,
            indices1,
            false,
        ));
        // Surviving ERROR lines are #10 and #12 (line #5 was evicted).
        assert_eq!(session.filtered_len(), 2);
        assert_eq!(
            session.entry_at_filtered_pos(0).map(|e| e.line_number),
            Some(10)
        );
        assert_eq!(
            session.entry_at_filtered_pos(1).map(|e| e.line_number),
            Some(12)
        );
        for pos in 0..session.filtered_len() {
            assert_eq!(
                session.entry_at_filtered_pos(pos).unwrap().level,
                LogLevel::Error
            );
        }

        // Case 3: Full replace_entries bumps generation so stale search IS rejected,
        // and returns the old ChunkedEntries for off-thread drop (#34.2).
        let snap2 = session.snapshot_for_search();
        let stale = filter_snapshot(&snap2.entries, &snap2.filter, &snap2.parsed_query);
        let displaced = session.replace_entries(parse_jsonl_str(r#"{"level":"INFO","msg":"new"}"#));
        assert_eq!(displaced.len(), 10);
        assert!(!session.apply_background_search_result(
            snap2.generation,
            snap2.snapshot_base_index,
            snap2.snapshot_len,
            stale,
            false,
        ));
    }

    #[test]
    fn zero_match_background_search_preserves_middle_selection_and_tail_follow() {
        use crate::usecase::session::PreparedEntries;

        let mut raw = String::new();
        for i in 1..=3_000 {
            raw.push_str(&format!(r#"{{"level":"ERROR","msg":"err {i}"}}"#));
            raw.push('\n');
        }
        let mut session = LogSession::new();
        session.replace_entries(parse_jsonl_str(&raw));

        // Middle selection (line #101) -> 0-match -> consecutive 0-match -> full match restores #101
        session.select_pos(100);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(101));

        session.set_query_state("level:errpr");
        let snap_empty1 = session.snapshot_for_search();
        let empty1 = filter_snapshot(
            &snap_empty1.entries,
            &snap_empty1.filter,
            &snap_empty1.parsed_query,
        );
        assert!(empty1.is_empty());
        assert!(session.apply_background_search_result(
            snap_empty1.generation,
            snap_empty1.snapshot_base_index,
            snap_empty1.snapshot_len,
            empty1,
            true,
        ));
        assert!(session.selected_entry().is_none());
        assert!(!session.stick_to_tail());

        // Consecutive 0-match must not overwrite `stick_to_tail`
        session.set_query_state("level:errprx");
        let snap_empty2 = session.snapshot_for_search();
        let empty2 = filter_snapshot(
            &snap_empty2.entries,
            &snap_empty2.filter,
            &snap_empty2.parsed_query,
        );
        assert!(session.apply_background_search_result(
            snap_empty2.generation,
            snap_empty2.snapshot_base_index,
            snap_empty2.snapshot_len,
            empty2,
            true,
        ));
        assert!(!session.stick_to_tail());

        session.set_query_state("level:error");
        let snap_full = session.snapshot_for_search();
        let full = filter_snapshot(
            &snap_full.entries,
            &snap_full.filter,
            &snap_full.parsed_query,
        );
        assert_eq!(full.len(), 3_000);
        assert!(session.apply_background_search_result(
            snap_full.generation,
            snap_full.snapshot_base_index,
            snap_full.snapshot_len,
            full,
            true,
        ));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(101));

        // Tail selection (line #3,000) -> 0-match -> append 5 lines -> full match selects #3,005 and continues following
        session.select_last();
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3_000));
        session.set_query_state("level:errpr");
        let snap_tail_empty = session.snapshot_for_search();
        let tail_empty = filter_snapshot(
            &snap_tail_empty.entries,
            &snap_tail_empty.filter,
            &snap_tail_empty.parsed_query,
        );
        assert!(session.apply_background_search_result(
            snap_tail_empty.generation,
            snap_tail_empty.snapshot_base_index,
            snap_tail_empty.snapshot_len,
            tail_empty,
            true,
        ));
        assert!(session.stick_to_tail());

        let mut appended = String::new();
        for i in 3_001..=3_005 {
            appended.push_str(&format!(r#"{{"level":"ERROR","msg":"err {i}"}}"#));
            appended.push('\n');
        }
        let (extra, _) = parse_jsonl_bytes_from_line(appended.as_bytes(), 3_001);
        session.append_entries_with_search_state(extra, true, true);

        session.set_query_state("level:error");
        let snap_tail_full = session.snapshot_for_search();
        let tail_full = filter_snapshot(
            &snap_tail_full.entries,
            &snap_tail_full.filter,
            &snap_tail_full.parsed_query,
        );
        assert!(session.apply_background_search_result(
            snap_tail_full.generation,
            snap_tail_full.snapshot_base_index,
            snap_tail_full.snapshot_len,
            tail_full,
            true,
        ));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3_005));

        let (extra2, _) =
            parse_jsonl_bytes_from_line(br#"{"level":"ERROR","msg":"err 3006"}"#, 3_006);
        assert!(session.append_entries(extra2, true));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3_006));

        // Verify PreparedEntries length helper
        let prepared = PreparedEntries::from_vec(parse_jsonl_str(&raw));
        assert_eq!(prepared.len(), 3_000);
        assert!(!prepared.is_empty());
    }

    #[test]
    fn replace_prepared_entries_without_filter_preserves_selection_for_deferred_search() {
        use crate::usecase::session::PreparedEntries;

        let mut raw = String::new();
        for i in 1..=30 {
            let svc = if i % 3 == 0 { "checkout" } else { "api" };
            raw.push_str(&format!(
                r#"{{"level":"INFO","service":"{svc}","msg":"m {i}"}}"#
            ));
            raw.push('\n');
        }
        let mut session = LogSession::new();
        session.replace_entries(parse_jsonl_str(&raw));
        session.set_query("service:checkout");
        assert_eq!(session.filtered_len(), 10);
        session.select_pos(4); // 5th checkout entry -> line #15
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(15));

        let prepared = PreparedEntries::from_vec(parse_jsonl_str(&raw));
        let displaced = session.replace_prepared_entries_without_filter(prepared);
        assert_eq!(displaced.len(), 30);
        // Filter was NOT run synchronously
        assert_eq!(session.filtered_len(), 0);
        assert_eq!(session.filter().query, "service:checkout");
        assert!(!session.stick_to_tail());

        let snap = session.snapshot_for_search();
        let indices = filter_snapshot(&snap.entries, &snap.filter, &snap.parsed_query);
        assert!(session.apply_background_search_result(
            snap.generation,
            snap.snapshot_base_index,
            snap.snapshot_len,
            indices,
            false,
        ));
        assert_eq!(session.filtered_len(), 10);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(15));
    }

    #[test]
    fn randomized_operations_and_appends_preserve_stick_to_tail_invariants() {
        struct XorShift64(u64);
        impl XorShift64 {
            fn next_u64(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn gen_range(&mut self, upper: usize) -> usize {
                (self.next_u64() as usize) % upper
            }
        }

        let queries = [
            "",
            "level:error",
            "level:info",
            "level:nonexistent",
            "svc:a",
        ];
        let make_line = |line_no: usize, rng: &mut XorShift64| -> String {
            let lvl = match rng.gen_range(3) {
                0 => "ERROR",
                1 => "INFO",
                _ => "WARN",
            };
            let svc = if rng.gen_range(2) == 0 { "a" } else { "b" };
            format!(r#"{{"level":"{lvl}","svc":"{svc}","msg":"line {line_no}"}}"#)
        };

        for seed in [0x1234_5678_9abc_def0_u64, 0xfedc_ba98_7654_3210, 42, 999] {
            let mut rng = XorShift64(seed);
            let mut session = LogSession::new().with_max_entries(40);
            let mut follow_mode = rng.gen_range(2) == 0;
            let mut expected_stick = session.stick_to_tail();
            let mut next_line = 1usize;
            let mut pending_search: Option<(u64, usize, usize, Vec<usize>)> = None;

            for step in 0..1_200 {
                let op = rng.gen_range(12);
                match op {
                    0 => {
                        // Toggle follow mode (like pressing `f`).
                        follow_mode = !follow_mode;
                        if follow_mode {
                            session.select_last();
                            expected_stick = true;
                        }
                        if pending_search.is_none()
                            && follow_mode
                            && expected_stick
                            && session.filtered_len() > 0
                        {
                            assert_eq!(
                                session.selected_pos(),
                                Some(session.filtered_len() - 1),
                                "seed={seed} step={step}: follow ON must select last"
                            );
                        }
                    }
                    1 => {
                        // Select a random visible row (if any).
                        if session.filtered_len() > 0 {
                            let pos = rng.gen_range(session.filtered_len());
                            let res = session.select_pos(pos);
                            assert_eq!(res, Some(pos));
                            expected_stick = pos + 1 == session.filtered_len();
                        }
                    }
                    2 => {
                        if let Some(pos) = session.select_next() {
                            expected_stick = pos + 1 == session.filtered_len();
                        }
                    }
                    3 => {
                        if let Some(pos) = session.select_prev() {
                            expected_stick = pos + 1 == session.filtered_len();
                        }
                    }
                    4 => {
                        if let Some(pos) = session.select_first() {
                            expected_stick = pos + 1 == session.filtered_len();
                        }
                    }
                    5 => {
                        session.select_last();
                        expected_stick = true;
                    }
                    6 => {
                        // Synchronous filter change (cancels pending search).
                        pending_search = None;
                        let q = queries[rng.gen_range(queries.len())];
                        session.set_query_state(q);
                        session.rebuild_filtered_with_follow(follow_mode);
                        if follow_mode && expected_stick && session.filtered_len() > 0 {
                            assert_eq!(
                                session.selected_pos(),
                                Some(session.filtered_len() - 1),
                                "seed={seed} step={step}: sync filter with stick_to_tail must snap to last"
                            );
                        }
                    }
                    7 => {
                        // Start a background search (may overlap with appends/evictions/reloads).
                        let q = queries[rng.gen_range(queries.len())];
                        session.set_query_state(q);
                        let snap = session.snapshot_for_search();
                        let indices =
                            filter_snapshot(&snap.entries, &snap.filter, &snap.parsed_query);
                        pending_search = Some((
                            snap.generation,
                            snap.snapshot_base_index,
                            snap.snapshot_len,
                            indices,
                        ));
                    }
                    8 => {
                        // Complete pending background search (if any).
                        if let Some((generation, base, len, indices)) = pending_search.take() {
                            let applied = session.apply_background_search_result(
                                generation,
                                base,
                                len,
                                indices,
                                follow_mode,
                            );
                            if !applied {
                                // Mirrors LogInspectorView re-running search on generation mismatch.
                                session.rebuild_filtered_with_follow(follow_mode);
                            }
                            if follow_mode && expected_stick && session.filtered_len() > 0 {
                                assert_eq!(
                                    session.selected_pos(),
                                    Some(session.filtered_len() - 1),
                                    "seed={seed} step={step}: bg search finish with stick_to_tail must snap to last"
                                );
                            }
                        }
                    }
                    9 => {
                        // Append 1..=6 lines (triggers eviction once over max_entries = 40).
                        let count = 1 + rng.gen_range(6);
                        let mut buf = String::new();
                        for _ in 0..count {
                            buf.push_str(&make_line(next_line, &mut rng));
                            buf.push('\n');
                            next_line += 1;
                        }
                        let (batch, updated_next) =
                            parse_jsonl_bytes_from_line(buf.as_bytes(), next_line - count);
                        next_line = updated_next;

                        let prev_line = session.selected_entry().map(|e| e.line_number);
                        let defer = pending_search.is_some();
                        session.append_entries_with_search_state(batch, follow_mode, defer);

                        if !defer {
                            if follow_mode && expected_stick && session.filtered_len() > 0 {
                                assert_eq!(
                                    session.selected_pos(),
                                    Some(session.filtered_len() - 1),
                                    "seed={seed} step={step}: append with follow & stick must track last"
                                );
                            } else if let Some(prev) = prev_line
                                && session
                                    .entries
                                    .get(0)
                                    .is_some_and(|first| prev >= first.line_number)
                            {
                                assert_eq!(
                                    session.selected_entry().map(|e| e.line_number),
                                    Some(prev),
                                    "seed={seed} step={step}: append without follow/stick must preserve selected line #{prev}"
                                );
                            }
                        }
                    }
                    10 => {
                        // Replace provisional tail and append 1..=2 lines.
                        let line_base = if session.total_len() > 0 {
                            next_line - 1
                        } else {
                            next_line
                        };
                        let count = 1 + rng.gen_range(2);
                        let mut buf = String::new();
                        for offset in 0..count {
                            buf.push_str(&make_line(line_base + offset, &mut rng));
                            buf.push('\n');
                        }
                        let (batch, updated_next) =
                            parse_jsonl_bytes_from_line(buf.as_bytes(), line_base);
                        next_line = updated_next;
                        let defer = pending_search.is_some();
                        session.replace_last_and_append_with_search_state(
                            batch,
                            follow_mode,
                            defer,
                        );
                        if !defer && follow_mode && expected_stick && session.filtered_len() > 0 {
                            assert_eq!(
                                session.selected_pos(),
                                Some(session.filtered_len() - 1),
                                "seed={seed} step={step}: tail replace with follow & stick must track last"
                            );
                        }
                    }
                    _ => {
                        // Full reload / rotation (must NOT alter stick_to_tail).
                        pending_search = None;
                        let count = rng.gen_range(25);
                        let mut buf = String::new();
                        for i in 1..=count {
                            buf.push_str(&make_line(i, &mut rng));
                            buf.push('\n');
                        }
                        next_line = count + 1;
                        session.replace_entries_without_filter(parse_jsonl_str(&buf));
                        session.rebuild_filtered_with_follow(follow_mode);
                        if follow_mode && expected_stick && session.filtered_len() > 0 {
                            assert_eq!(
                                session.selected_pos(),
                                Some(session.filtered_len() - 1),
                                "seed={seed} step={step}: reload with follow & stick must track last"
                            );
                        }
                    }
                }

                // Core invariant #40: `stick_to_tail` ONLY changes on explicit user operations.
                assert_eq!(
                    session.stick_to_tail(),
                    expected_stick,
                    "seed={seed} step={step} op={op}: stick_to_tail drifted unexpectedly"
                );
                assert_eq!(
                    session.counts().total(),
                    session.total_len(),
                    "seed={seed} step={step}: LevelCounts total mismatch"
                );
                if pending_search.is_none() {
                    assert_eq!(
                        session.selected_pos().is_some(),
                        session.filtered_len() > 0,
                        "seed={seed} step={step}: selected_pos presence mismatch"
                    );
                    for pos in 0..session.filtered_len() {
                        let entry = session.entry_at_filtered_pos(pos).unwrap();
                        assert!(
                            session.filter().matches(entry),
                            "seed={seed} step={step}: filtered entry at pos {pos} does not match filter"
                        );
                    }
                }
            }
        }
    }
}
