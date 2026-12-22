use crate::domain::{LevelCounts, LogEntry, LogFilter};

/// Application-layer state machine managing loaded log entries, active filters,
/// level counts, and cursor selection without any UI framework dependency.
#[derive(Debug, Default)]
pub struct LogSession {
    entries: Vec<LogEntry>,
    filtered_indices: Vec<usize>,
    counts: LevelCounts,
    filter: LogFilter,
    selected_pos: Option<usize>,
}

impl LogSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_entries(entries: Vec<LogEntry>) -> Self {
        let mut session = Self::new();
        session.replace_entries(entries);
        session
    }

    pub fn replace_entries(&mut self, entries: Vec<LogEntry>) {
        self.counts = LevelCounts::from_entries(&entries);
        self.entries = entries;
        self.rebuild_filtered();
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

    pub fn select_pos(&mut self, pos: usize) -> Option<usize> {
        if pos < self.filtered_indices.len() {
            self.selected_pos = Some(pos);
            Some(pos)
        } else {
            None
        }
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

    pub fn toggle_error(&mut self) {
        self.filter.show_error = !self.filter.show_error;
        self.rebuild_filtered();
    }

    pub fn toggle_warn(&mut self) {
        self.filter.show_warn = !self.filter.show_warn;
        self.rebuild_filtered();
    }

    pub fn toggle_info(&mut self) {
        self.filter.show_info = !self.filter.show_info;
        self.rebuild_filtered();
    }

    pub fn toggle_debug(&mut self) {
        self.filter.show_debug = !self.filter.show_debug;
        self.rebuild_filtered();
    }

    pub fn toggle_invalid_only(&mut self) {
        self.filter.only_invalid_json = !self.filter.only_invalid_json;
        self.rebuild_filtered();
    }

    pub fn reset_filters(&mut self) {
        self.filter = LogFilter::default();
        self.rebuild_filtered();
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.filter.query = query.into();
        self.rebuild_filtered();
    }

    pub fn push_query_str(&mut self, text: &str) {
        self.filter.query.push_str(text);
        self.rebuild_filtered();
    }

    pub fn pop_query_char(&mut self) {
        self.filter.query.pop();
        self.rebuild_filtered();
    }

    fn rebuild_filtered(&mut self) {
        self.filtered_indices = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(ix, entry)| self.filter.matches(entry).then_some(ix))
            .collect();

        if self.filtered_indices.is_empty() {
            self.selected_pos = None;
        } else {
            let clamped = self
                .selected_pos
                .unwrap_or(0)
                .min(self.filtered_indices.len().saturating_sub(1));
            self.selected_pos = Some(clamped);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::LogLevel;
    use crate::domain::parser::parse_jsonl_str;
    use crate::usecase::session::LogSession;

    fn fixture() -> &'static str {
        r#"{"timestamp":"2026-12-22T00:00:01Z","level":"INFO","service":"api","message":"started"}
{"timestamp":"2026-12-22T00:00:02Z","level":40,"service":"edge","message":"slow","latency_ms":420}
{"timestamp":"2026-12-22T00:00:03Z","level":50,"service":"checkout","message":"timeout","status":504}
malformed raw stderr line"#
    }

    #[test]
    fn session_navigates_and_filters_without_ui() {
        let mut session = LogSession::from_entries(parse_jsonl_str(fixture()));
        assert_eq!(session.total_len(), 4);
        assert_eq!(session.filtered_len(), 4);
        assert_eq!(session.counts().error, 1);
        assert_eq!(session.counts().warn, 1);
        assert_eq!(session.counts().invalid_json, 1);
        assert_eq!(
            session.selected_entry().map(|e| e.level),
            Some(LogLevel::Info)
        );

        session.select_next();
        session.select_next();
        assert_eq!(
            session.selected_entry().map(|e| e.message.as_str()),
            Some("timeout")
        );

        session.set_query("service:checkout status:504");
        assert_eq!(session.filtered_len(), 1);
        assert_eq!(session.selected_pos(), Some(0));

        session.reset_filters();
        session.toggle_invalid_only();
        assert_eq!(session.filtered_len(), 1);
        assert!(!session.selected_entry().unwrap().is_valid_json);
    }
}
