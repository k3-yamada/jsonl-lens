use std::sync::Arc;

use crate::domain::query::{ParsedQuery, close_unclosed_quote, format_field_filter_token};
use crate::domain::{LevelCounts, LogEntry, LogFilter};

/// Pure filtering function safe to run on a background thread.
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

/// Default cap on retained entries during long-running streaming/tailing so
/// unbounded streams cannot exhaust memory.
pub const DEFAULT_MAX_ENTRIES: usize = 1_000_000;

/// Application-layer state machine managing loaded log entries, active filters,
/// level counts, and cursor selection without any UI framework dependency.
#[derive(Debug)]
pub struct LogSession {
    entries: Arc<Vec<LogEntry>>,
    filtered_indices: Vec<usize>,
    counts: LevelCounts,
    filter: LogFilter,
    parsed_query: ParsedQuery,
    /// Selection anchored to the underlying `entries` index so filter changes
    /// keep the same log entry selected whenever it remains visible (including
    /// across transient 0-match queries while typing).
    selected_entry_idx: Option<usize>,
    /// Cached position of `selected_entry_idx` inside `filtered_indices`.
    selected_pos: Option<usize>,
    max_entries: usize,
}

impl Default for LogSession {
    fn default() -> Self {
        Self {
            entries: Arc::new(Vec::new()),
            filtered_indices: Vec::new(),
            counts: LevelCounts::default(),
            filter: LogFilter::default(),
            parsed_query: ParsedQuery::default(),
            selected_entry_idx: None,
            selected_pos: None,
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }
}

impl LogSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries.max(1);
        self
    }

    pub fn from_entries(entries: Vec<LogEntry>) -> Self {
        let mut session = Self::new();
        session.replace_entries(entries);
        session
    }

    /// Replace all loaded entries (e.g. on initial load, reload, or file truncation),
    /// preserving selection by `line_number` when the previously selected line still exists.
    pub fn replace_entries(&mut self, mut entries: Vec<LogEntry>) {
        if entries.len() > self.max_entries {
            let drop_count = entries.len() - self.max_entries;
            entries.drain(0..drop_count);
        }
        let prev_line_number = self
            .selected_entry_idx
            .and_then(|idx| self.entries.get(idx))
            .map(|e| e.line_number);
        self.counts = LevelCounts::from_entries(&entries);
        self.entries = Arc::new(entries);
        self.selected_entry_idx = prev_line_number.and_then(|line_no| {
            self.entries
                .iter()
                .position(|e| e.line_number == line_no)
                .or_else(|| {
                    if self.entries.is_empty() {
                        None
                    } else {
                        Some(
                            self.entries
                                .partition_point(|e| e.line_number < line_no)
                                .min(self.entries.len() - 1),
                        )
                    }
                })
        });
        self.rebuild_filtered();
    }

    /// Returns true if the current selection is at the last filtered row (or no rows exist yet).
    pub fn is_at_end(&self) -> bool {
        self.filtered_indices.is_empty()
            || self.selected_pos == Some(self.filtered_indices.len().saturating_sub(1))
    }

    /// Append newly arrived entries incrementally without rescanning existing rows.
    /// Keeps selection and position unchanged when viewing older entries; if
    /// `auto_follow` is true and the cursor was already at the end, advances
    /// selection to the new last visible row.
    pub fn append_entries(&mut self, new_entries: Vec<LogEntry>, auto_follow: bool) -> bool {
        if new_entries.is_empty() {
            return false;
        }
        let was_at_end = self.is_at_end();
        let entries_mut = Arc::make_mut(&mut self.entries);
        let start_idx = entries_mut.len();

        for (offset, entry) in new_entries.into_iter().enumerate() {
            self.counts.add_entry(&entry);
            let idx = start_idx + offset;
            if self
                .filter
                .matches_with_parsed_query(&entry, &self.parsed_query)
            {
                self.filtered_indices.push(idx);
            }
            entries_mut.push(entry);
        }

        // Enforce retention cap by dropping the oldest entries from the front.
        if entries_mut.len() > self.max_entries {
            let drop_count = entries_mut.len() - self.max_entries;
            entries_mut.drain(0..drop_count);
            self.counts = LevelCounts::from_entries(entries_mut);
            self.selected_entry_idx = self
                .selected_entry_idx
                .map(|idx| idx.saturating_sub(drop_count));
            self.rebuild_filtered();
        } else if self.selected_pos.is_none() && !self.filtered_indices.is_empty() {
            self.selected_pos = Some(0);
            self.selected_entry_idx = Some(self.filtered_indices[0]);
        }

        if auto_follow && was_at_end && !self.filtered_indices.is_empty() {
            let last = self.filtered_indices.len() - 1;
            self.selected_pos = Some(last);
            self.selected_entry_idx = Some(self.filtered_indices[last]);
            true
        } else {
            false
        }
    }

    pub fn total_len(&self) -> usize {
        self.entries.len()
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
        let idx = *self.filtered_indices.get(pos)?;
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
        for &idx in &self.filtered_indices {
            if let Some(entry) = self.entries.get(idx) {
                out.push_str(&entry.raw_json);
                out.push('\n');
            }
        }
        out
    }

    pub fn select_pos(&mut self, pos: usize) -> Option<usize> {
        let entry_idx = *self.filtered_indices.get(pos)?;
        self.selected_entry_idx = Some(entry_idx);
        self.selected_pos = Some(pos);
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
        let last = self.filtered_indices.len().checked_sub(1)?;
        self.select_pos(last)
    }

    /// Snapshot the current entries and filter state for background filtering.
    pub fn snapshot_for_search(&self) -> (Arc<Vec<LogEntry>>, LogFilter, ParsedQuery) {
        (
            Arc::clone(&self.entries),
            self.filter.clone(),
            self.parsed_query.clone(),
        )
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
        let indices = filter_entries(&self.entries, &self.filter, &self.parsed_query);
        self.apply_filtered_indices(indices);
    }

    /// Apply precomputed filtered indices (e.g. from a background search task)
    /// while preserving selection on the same entry or nearest surviving neighbor.
    pub fn apply_filtered_indices(&mut self, filtered_indices: Vec<usize>) {
        self.filtered_indices = filtered_indices;

        if self.filtered_indices.is_empty() {
            // Keep `selected_entry_idx` intact so clearing or editing a transient
            // 0-match query restores the previously selected entry.
            self.selected_pos = None;
            return;
        }

        let Some(prev_idx) = self.selected_entry_idx else {
            self.selected_pos = Some(0);
            self.selected_entry_idx = Some(self.filtered_indices[0]);
            return;
        };

        // `filtered_indices` is strictly ascending, so `binary_search` finds either
        // the exact entry or the nearest surviving neighbor.
        let pos = match self.filtered_indices.binary_search(&prev_idx) {
            Ok(exact_pos) => exact_pos,
            Err(insert_pos) => {
                if insert_pos == 0 {
                    0
                } else if insert_pos >= self.filtered_indices.len() {
                    self.filtered_indices.len() - 1
                } else {
                    let before_dist = prev_idx - self.filtered_indices[insert_pos - 1];
                    let after_dist = self.filtered_indices[insert_pos] - prev_idx;
                    if before_dist <= after_dist {
                        insert_pos - 1
                    } else {
                        insert_pos
                    }
                }
            }
        };

        self.selected_pos = Some(pos);
        self.selected_entry_idx = Some(self.filtered_indices[pos]);
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::LogLevel;
    use crate::domain::parser::parse_jsonl_str;
    use crate::usecase::session::LogSession;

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
        assert_eq!(session.total_len(), 5);
        assert_eq!(
            session.selected_entry().map(|e| e.level),
            Some(LogLevel::Info)
        );

        // Select "C" (index 2)
        session.select_pos(2);
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("C")
        );

        // Hide ERROR ("B"): "C" remains visible and MUST stay selected (now at filtered pos 1)
        session.toggle_error();
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("C")
        );
        assert_eq!(session.selected_pos(), Some(1));

        // Re-enable ERROR: "C" MUST stay selected (back at filtered pos 2)
        session.reset_filters();
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("C")
        );
        assert_eq!(session.selected_pos(), Some(2));

        // Find ERROR "B" via query, then clear filters -> "B" stays selected so surrounding context is visible
        session.set_query("service:checkout status:504");
        assert_eq!(session.filtered_len(), 1);
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("B")
        );

        session.reset_filters();
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("B")
        );
        assert_eq!(session.selected_pos(), Some(1));
    }

    #[test]
    fn reload_preserves_selected_line_number() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));
        session.select_pos(2); // line #3 ("C")
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));

        // Reload the same entries plus a new appended line
        let mut reloaded = parse_jsonl_str(fixture());
        reloaded.push(crate::domain::parser::parse_line(
            6,
            r#"{"level":"INFO","message":"E"}"#,
        ));
        session.replace_entries(reloaded);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("C")
        );
    }

    #[test]
    fn typing_field_query_char_by_char_and_transient_zero_matches_preserve_selection() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));
        // Select "B" (index 1, service:checkout)
        session.select_pos(1);
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("B")
        );

        for ch in "service:checkout".chars() {
            let mut s = [0u8; 4];
            session.push_query_str(ch.encode_utf8(&mut s));
            assert!(
                session.filtered_len() > 0,
                "query `{}` should never transiently drop to 0 rows",
                session.filter().query
            );
            assert_eq!(
                session.selected_entry().map(|e| e.message.as_ref()),
                Some("B"),
                "selection should remain on B while typing `{}`",
                session.filter().query
            );
        }

        // Transient 0-match query returns None from selected_entry,
        // then clearing/editing restores the previously selected entry.
        session.set_query("zzz");
        assert_eq!(session.filtered_len(), 0);
        assert_eq!(session.selected_entry(), None);

        session.reset_filters();
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_ref()),
            Some("B")
        );
        assert_eq!(session.selected_pos(), Some(1));
    }

    #[test]
    fn append_field_filter_deduplicates_using_parsed_tokens() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));

        session.set_query("status:504");
        assert_eq!(
            session.append_field_filter("status", "50"),
            Some("status:50".to_string())
        );
        assert_eq!(session.filter().query, "status:504 status:50");
        assert_eq!(session.append_field_filter("status", "504"), None);

        session.set_query("-region:ap");
        assert_eq!(
            session.append_field_filter("region", "ap"),
            Some("region:ap".to_string())
        );
        assert_eq!(session.filter().query, "-region:ap region:ap");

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

        // Cursor starts at row 0 (older line, NOT at end)
        assert_eq!(session.selected_pos(), Some(0));
        assert!(!session.is_at_end());

        let (batch1, next_line) = crate::domain::parser::parse_jsonl_bytes_from_line(
            br#"{"level":"ERROR","msg":"line 3"}"#,
            3,
        );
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
        assert!(session.is_at_end());
        let (batch2, _) = crate::domain::parser::parse_jsonl_bytes_from_line(
            br#"{"level":"WARN","msg":"line 4"}"#,
            4,
        );
        let followed = session.append_entries(batch2, true);
        assert!(followed);
        assert_eq!(session.selected_pos(), Some(3));
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(4));

        // Append with auto_follow = false while at end -> stays on line 4
        let (batch3, _) = crate::domain::parser::parse_jsonl_bytes_from_line(
            br#"{"level":"INFO","msg":"line 5"}"#,
            5,
        );
        let followed = session.append_entries(batch3, false);
        assert!(!followed);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(4));
    }

    #[test]
    fn append_entries_enforces_max_entries_retention_cap() {
        let mut session = LogSession::new().with_max_entries(3);
        let entries = parse_jsonl_str(
            r#"{"level":"INFO","msg":"1"}
{"level":"WARN","msg":"2"}
{"level":"ERROR","msg":"3"}"#,
        );
        session.append_entries(entries, true);
        assert_eq!(session.total_len(), 3);
        assert_eq!(session.selected_entry().map(|e| e.line_number), Some(3));

        let (more, _) = crate::domain::parser::parse_jsonl_bytes_from_line(
            b"{\"level\":\"DEBUG\",\"msg\":\"4\"}\n{\"level\":\"INFO\",\"msg\":\"5\"}\n",
            4,
        );
        session.append_entries(more, true);
        assert_eq!(session.total_len(), 3);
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
}
