pub mod parser;
pub mod pretty;
pub mod query;
pub mod timestamp;

use std::borrow::Cow;

use serde_json::Value;

use crate::domain::query::ParsedQuery;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
    Unknown,
}

impl LogLevel {
    pub const ALL: [Self; 6] = [
        Self::Error,
        Self::Warn,
        Self::Info,
        Self::Debug,
        Self::Trace,
        Self::Unknown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
            Self::Unknown => "OTHER",
        }
    }

    pub fn from_value(value: &Value) -> Self {
        match value {
            Value::String(s) => Self::from_str_loose(s),
            Value::Number(n) => match n.as_u64() {
                Some(50..) => Self::Error,
                Some(40..50) => Self::Warn,
                Some(30..40) => Self::Info,
                Some(20..30) => Self::Debug,
                Some(1..20) => Self::Trace,
                _ => Self::Unknown,
            },
            _ => Self::Unknown,
        }
    }

    pub fn from_str_loose(raw: &str) -> Self {
        let trimmed = raw.trim();
        let base = strip_slog_offset(trimmed);
        if base.eq_ignore_ascii_case("error")
            || base.eq_ignore_ascii_case("err")
            || base.eq_ignore_ascii_case("fatal")
            || base.eq_ignore_ascii_case("critical")
            || base.eq_ignore_ascii_case("crit")
            || base.eq_ignore_ascii_case("panic")
            || base.eq_ignore_ascii_case("emerg")
            || base.eq_ignore_ascii_case("emergency")
            || base.eq_ignore_ascii_case("alert")
        {
            Self::Error
        } else if base.eq_ignore_ascii_case("warn") || base.eq_ignore_ascii_case("warning") {
            Self::Warn
        } else if base.eq_ignore_ascii_case("info")
            || base.eq_ignore_ascii_case("information")
            || base.eq_ignore_ascii_case("notice")
        {
            Self::Info
        } else if base.eq_ignore_ascii_case("debug") || base.eq_ignore_ascii_case("dbg") {
            Self::Debug
        } else if base.eq_ignore_ascii_case("trace") || base.eq_ignore_ascii_case("verbose") {
            Self::Trace
        } else {
            Self::Unknown
        }
    }
}

/// Strip Go `log/slog` custom level suffixes such as `DEBUG-4` or `INFO+2`.
fn strip_slog_offset(s: &str) -> &str {
    if let Some(pos) = s.rfind(['+', '-'])
        && pos > 0
        && !s[pos + 1..].is_empty()
        && s[pos + 1..].bytes().all(|b| b.is_ascii_digit())
    {
        return &s[..pos];
    }
    s
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub line_number: usize,
    pub timestamp: Option<Box<str>>,
    pub(crate) timestamp_key: Option<Cow<'static, str>>,
    pub level: LogLevel,
    pub(crate) level_raw: Option<(Cow<'static, str>, Box<str>)>,
    pub target: Option<Box<str>>,
    pub(crate) target_key: Option<Cow<'static, str>>,
    pub message: Box<str>,
    pub(crate) message_key: Option<Cow<'static, str>>,
    /// Structured fields displayed in the detail pane (excludes only actually consumed keys).
    pub fields: Box<[(Box<str>, Box<str>)]>,
    pub raw_json: Box<str>,
    pub is_valid_json: bool,
    pub has_invalid_utf8: bool,
}

/// Result of matching a structured `key:value` query against a single log entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldMatch {
    Matched,
    /// The queried key (or a built-in alias) exists on this entry (or is always
    /// treated as a field filter), so callers must not fall back to full-text.
    KeyPresent,
    /// No field matched the queried key and it is not a built-in alias.
    KeyAbsent,
}

impl LogEntry {
    /// Format the raw JSON on demand for the detail pane or clipboard copy,
    /// avoiding storing a pretty-printed copy for every line in memory.
    ///
    /// The original tokens are kept verbatim (number spelling, key order and
    /// duplicate keys), so the result is the same document as the raw line.
    pub fn format_pretty_json(&self) -> String {
        self.format_pretty_json_capped(None).0
    }

    /// Like `format_pretty_json`, but stops after roughly `max_chars` characters
    /// so displaying a huge line stays cheap. The flag tells whether text was cut.
    pub fn format_pretty_json_capped(&self, max_chars: Option<usize>) -> (String, bool) {
        if self.is_valid_json {
            return pretty::pretty_print_raw_json(&self.raw_json, max_chars);
        }
        match max_chars {
            Some(limit) if self.raw_json.len() > limit => {
                let cut: String = self.raw_json.chars().take(limit).collect();
                let truncated = cut.len() < self.raw_json.len();
                (cut, truncated)
            }
            _ => (self.raw_json.to_string(), false),
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        ParsedQuery::parse(query).matches(self)
    }

    pub fn matches_parsed_query(&self, query: &ParsedQuery) -> bool {
        query.matches(self)
    }

    pub(crate) fn matches_full_text(&self, needle_lower: &str) -> bool {
        if contains_ascii_icase(&self.raw_json, needle_lower) {
            return true;
        }
        if !self.raw_json.as_bytes().contains(&b'\\') {
            return false;
        }
        if contains_ascii_icase(&self.message, needle_lower) {
            return true;
        }
        if self
            .target
            .as_deref()
            .is_some_and(|t| contains_ascii_icase(t, needle_lower))
        {
            return true;
        }
        if self
            .timestamp
            .as_deref()
            .is_some_and(|t| contains_ascii_icase(t, needle_lower))
        {
            return true;
        }
        self.fields.iter().any(|(k, v)| {
            contains_ascii_icase(v, needle_lower) || contains_ascii_icase(k, needle_lower)
        })
    }

    pub(crate) fn matches_field_query(&self, key_lower: &str, val_lower: &str) -> FieldMatch {
        let mut key_present = false;

        // 1. Check consumed original keys (exact key or parent prefix at `.` boundary).
        if let (Some(k), Some(v)) = (self.timestamp_key.as_deref(), self.timestamp.as_deref())
            && key_matches_or_prefix(k, key_lower)
        {
            key_present = true;
            if value_matches(v, val_lower) {
                return FieldMatch::Matched;
            }
        }
        if let Some((k, v)) = &self.level_raw
            && key_matches_or_prefix(k, key_lower)
        {
            key_present = true;
            if value_matches(v, val_lower) {
                return FieldMatch::Matched;
            }
        }
        if let (Some(k), Some(v)) = (self.target_key.as_deref(), self.target.as_deref())
            && key_matches_or_prefix(k, key_lower)
        {
            key_present = true;
            if value_matches(v, val_lower) {
                return FieldMatch::Matched;
            }
        }
        if let Some(k) = self.message_key.as_deref()
            && key_matches_or_prefix(k, key_lower)
        {
            key_present = true;
            if value_matches(&self.message, val_lower) {
                return FieldMatch::Matched;
            }
        }

        // 2. Check structured fields (also matching `fields.<key>` when unprefixed during parsing).
        let unprefixed_query = key_lower.strip_prefix("fields.");
        for (k, v) in &self.fields {
            let matched_key = key_matches_or_prefix(k, key_lower)
                || unprefixed_query.is_some_and(|uq| key_matches_or_prefix(k, uq));
            if matched_key {
                key_present = true;
                if value_matches(v, val_lower) {
                    return FieldMatch::Matched;
                }
            }
        }

        // 3. Fall back to normalized aliases.
        if val_lower.is_empty() {
            return if key_present {
                FieldMatch::KeyPresent
            } else {
                FieldMatch::KeyAbsent
            };
        }
        match key_lower {
            "level" | "lvl" | "severity" => {
                if contains_ascii_icase(self.level.label(), val_lower) {
                    FieldMatch::Matched
                } else {
                    FieldMatch::KeyPresent
                }
            }
            "target" | "service" => {
                if self
                    .target
                    .as_deref()
                    .is_some_and(|t| contains_ascii_icase(t, val_lower))
                {
                    FieldMatch::Matched
                } else {
                    FieldMatch::KeyPresent
                }
            }
            "msg" | "message" => {
                if contains_ascii_icase(&self.message, val_lower) {
                    FieldMatch::Matched
                } else {
                    FieldMatch::KeyPresent
                }
            }
            "timestamp" | "time" | "ts" => {
                if self
                    .timestamp
                    .as_deref()
                    .is_some_and(|t| contains_ascii_icase(t, val_lower))
                {
                    FieldMatch::Matched
                } else {
                    FieldMatch::KeyPresent
                }
            }
            _ if key_present => FieldMatch::KeyPresent,
            _ => FieldMatch::KeyAbsent,
        }
    }
}

#[inline]
fn key_matches_or_prefix(field_key: &str, query_key_lower: &str) -> bool {
    let f_bytes = field_key.as_bytes();
    let q_bytes = query_key_lower.as_bytes();
    if f_bytes.len() == q_bytes.len() {
        return field_key.eq_ignore_ascii_case(query_key_lower);
    }
    if !q_bytes.is_empty() && f_bytes.len() > q_bytes.len() && f_bytes[q_bytes.len()] == b'.' {
        return f_bytes[..q_bytes.len()].eq_ignore_ascii_case(q_bytes);
    }
    false
}

#[inline]
fn value_matches(field_val: &str, query_val_lower: &str) -> bool {
    if query_val_lower.is_empty() {
        field_val.is_empty()
    } else {
        contains_ascii_icase(field_val, query_val_lower)
    }
}

/// Allocation-free ASCII case-insensitive substring check where `needle_lower`
/// is already lowercased.
#[inline]
pub(crate) fn contains_ascii_icase(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    let first_lower = n[0];
    let first_upper = first_lower.to_ascii_uppercase();
    let last_start = h.len() - n.len();
    let mut i = 0;
    while i <= last_start {
        let b = h[i];
        if (b == first_lower || b == first_upper) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return true;
        }
        i += 1;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LevelCounts {
    pub error: usize,
    pub warn: usize,
    pub info: usize,
    pub debug: usize,
    pub trace: usize,
    pub other: usize,
    pub invalid_json: usize,
}

impl LevelCounts {
    pub fn from_entries(entries: &[LogEntry]) -> Self {
        let mut counts = Self::default();
        for entry in entries {
            counts.add_entry(entry);
        }
        counts
    }

    pub fn add_entry(&mut self, entry: &LogEntry) {
        match entry.level {
            LogLevel::Error => self.error += 1,
            LogLevel::Warn => self.warn += 1,
            LogLevel::Info => self.info += 1,
            LogLevel::Debug => self.debug += 1,
            LogLevel::Trace => self.trace += 1,
            LogLevel::Unknown => self.other += 1,
        }
        if !entry.is_valid_json {
            self.invalid_json += 1;
        }
    }

    pub fn remove_entry(&mut self, entry: &LogEntry) {
        match entry.level {
            LogLevel::Error => self.error = self.error.saturating_sub(1),
            LogLevel::Warn => self.warn = self.warn.saturating_sub(1),
            LogLevel::Info => self.info = self.info.saturating_sub(1),
            LogLevel::Debug => self.debug = self.debug.saturating_sub(1),
            LogLevel::Trace => self.trace = self.trace.saturating_sub(1),
            LogLevel::Unknown => self.other = self.other.saturating_sub(1),
        }
        if !entry.is_valid_json {
            self.invalid_json = self.invalid_json.saturating_sub(1);
        }
    }

    pub fn count(&self, level: LogLevel) -> usize {
        match level {
            LogLevel::Error => self.error,
            LogLevel::Warn => self.warn,
            LogLevel::Info => self.info,
            LogLevel::Debug => self.debug,
            LogLevel::Trace => self.trace,
            LogLevel::Unknown => self.other,
        }
    }

    pub fn total(self) -> usize {
        self.error + self.warn + self.info + self.debug + self.trace + self.other
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFilter {
    pub show_error: bool,
    pub show_warn: bool,
    pub show_info: bool,
    pub show_debug: bool,
    pub show_trace: bool,
    pub show_other: bool,
    pub only_invalid_json: bool,
    pub query: String,
}

impl Default for LogFilter {
    fn default() -> Self {
        Self {
            show_error: true,
            show_warn: true,
            show_info: true,
            show_debug: true,
            show_trace: true,
            show_other: true,
            only_invalid_json: false,
            query: String::new(),
        }
    }
}

impl LogFilter {
    pub fn matches(&self, entry: &LogEntry) -> bool {
        let parsed = ParsedQuery::parse(&self.query);
        self.matches_with_parsed_query(entry, &parsed)
    }

    pub fn matches_with_parsed_query(&self, entry: &LogEntry, parsed_query: &ParsedQuery) -> bool {
        if self.only_invalid_json && entry.is_valid_json {
            return false;
        }
        self.is_level_enabled(entry.level) && parsed_query.matches(entry)
    }

    pub fn is_level_enabled(&self, level: LogLevel) -> bool {
        match level {
            LogLevel::Error => self.show_error,
            LogLevel::Warn => self.show_warn,
            LogLevel::Info => self.show_info,
            LogLevel::Debug => self.show_debug,
            LogLevel::Trace => self.show_trace,
            LogLevel::Unknown => self.show_other,
        }
    }

    pub fn toggle_level(&mut self, level: LogLevel) {
        let slot = match level {
            LogLevel::Error => &mut self.show_error,
            LogLevel::Warn => &mut self.show_warn,
            LogLevel::Info => &mut self.show_info,
            LogLevel::Debug => &mut self.show_debug,
            LogLevel::Trace => &mut self.show_trace,
            LogLevel::Unknown => &mut self.show_other,
        };
        *slot = !*slot;
    }

    /// Show only the given level, or restore all levels if it is already soloed.
    pub fn solo_level(&mut self, level: LogLevel) {
        let target_state = (
            level == LogLevel::Error,
            level == LogLevel::Warn,
            level == LogLevel::Info,
            level == LogLevel::Debug,
            level == LogLevel::Trace,
            level == LogLevel::Unknown,
        );
        let current_state = (
            self.show_error,
            self.show_warn,
            self.show_info,
            self.show_debug,
            self.show_trace,
            self.show_other,
        );
        if current_state == target_state {
            self.show_error = true;
            self.show_warn = true;
            self.show_info = true;
            self.show_debug = true;
            self.show_trace = true;
            self.show_other = true;
        } else {
            self.show_error = target_state.0;
            self.show_warn = target_state.1;
            self.show_info = target_state.2;
            self.show_debug = target_state.3;
            self.show_trace = target_state.4;
            self.show_other = target_state.5;
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::{LevelCounts, LogFilter, LogLevel};
    use crate::domain::parser::parse_jsonl_str;

    #[test]
    fn classifies_gcp_alert_emergency_and_slog_offset_levels() {
        assert_eq!(LogLevel::from_str_loose("ALERT"), LogLevel::Error);
        assert_eq!(LogLevel::from_str_loose("EMERGENCY"), LogLevel::Error);
        assert_eq!(LogLevel::from_str_loose("DEBUG-4"), LogLevel::Debug);
        assert_eq!(LogLevel::from_str_loose("INFO+2"), LogLevel::Info);
        assert_eq!(LogLevel::from_str_loose("WARN+1"), LogLevel::Warn);
        assert_eq!(LogLevel::from_str_loose("ERROR+4"), LogLevel::Error);
        assert_eq!(LogLevel::from_str_loose("TRACE-1"), LogLevel::Trace);
    }

    #[test]
    fn level_counts_sum_matches_total_and_solo_toggles_cleanly() {
        let entries = parse_jsonl_str(
            r#"{"level":"ALERT","msg":"a"}
{"level":"WARN","msg":"b"}
{"level":"INFO+2","msg":"c"}
{"level":"DEBUG-4","msg":"d"}
{"level":"TRACE","msg":"e"}
{"level":"CUSTOM","msg":"f"}"#,
        );
        let counts = LevelCounts::from_entries(&entries);
        assert_eq!(counts.error, 1);
        assert_eq!(counts.warn, 1);
        assert_eq!(counts.info, 1);
        assert_eq!(counts.debug, 1);
        assert_eq!(counts.trace, 1);
        assert_eq!(counts.other, 1);
        assert_eq!(counts.total(), entries.len());

        let mut filter = LogFilter::default();
        filter.solo_level(LogLevel::Trace);
        assert!(filter.show_trace);
        assert!(!filter.show_debug);
        assert!(!filter.show_error);
        // Calling solo on the already-soloed level restores all levels.
        filter.solo_level(LogLevel::Trace);
        assert!(filter.is_default());

        for level in LogLevel::ALL {
            assert_eq!(counts.count(level), 1);
            assert!(filter.is_level_enabled(level));
            filter.toggle_level(level);
            assert!(!filter.is_level_enabled(level));
            filter.toggle_level(level);
            assert!(filter.is_level_enabled(level));
        }
    }
}
