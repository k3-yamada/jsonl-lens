pub mod parser;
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
        if trimmed.eq_ignore_ascii_case("error")
            || trimmed.eq_ignore_ascii_case("err")
            || trimmed.eq_ignore_ascii_case("fatal")
            || trimmed.eq_ignore_ascii_case("critical")
            || trimmed.eq_ignore_ascii_case("crit")
            || trimmed.eq_ignore_ascii_case("panic")
            || trimmed.eq_ignore_ascii_case("emerg")
        {
            Self::Error
        } else if trimmed.eq_ignore_ascii_case("warn") || trimmed.eq_ignore_ascii_case("warning") {
            Self::Warn
        } else if trimmed.eq_ignore_ascii_case("info")
            || trimmed.eq_ignore_ascii_case("information")
            || trimmed.eq_ignore_ascii_case("notice")
        {
            Self::Info
        } else if trimmed.eq_ignore_ascii_case("debug") || trimmed.eq_ignore_ascii_case("dbg") {
            Self::Debug
        } else if trimmed.eq_ignore_ascii_case("trace") || trimmed.eq_ignore_ascii_case("verbose") {
            Self::Trace
        } else {
            Self::Unknown
        }
    }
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

impl LogEntry {
    /// Format the raw JSON on demand for the detail pane or clipboard copy,
    /// avoiding storing a pretty-printed copy for every line in memory.
    pub fn format_pretty_json(&self) -> String {
        if !self.is_valid_json {
            return self.raw_json.to_string();
        }
        serde_json::from_str::<Value>(&self.raw_json)
            .and_then(|v| serde_json::to_string_pretty(&v))
            .unwrap_or_else(|_| self.raw_json.to_string())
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

    pub(crate) fn matches_field_query(&self, key_lower: &str, val_lower: &str) -> bool {
        // 1. Check consumed original keys (exact key or parent prefix at `.` boundary).
        if let (Some(k), Some(v)) = (self.timestamp_key.as_deref(), self.timestamp.as_deref())
            && key_matches_or_prefix(k, key_lower)
            && value_matches(v, val_lower)
        {
            return true;
        }
        if let Some((k, v)) = &self.level_raw
            && key_matches_or_prefix(k, key_lower)
            && value_matches(v, val_lower)
        {
            return true;
        }
        if let (Some(k), Some(v)) = (self.target_key.as_deref(), self.target.as_deref())
            && key_matches_or_prefix(k, key_lower)
            && value_matches(v, val_lower)
        {
            return true;
        }
        if let Some(k) = self.message_key.as_deref()
            && key_matches_or_prefix(k, key_lower)
            && value_matches(&self.message, val_lower)
        {
            return true;
        }

        // 2. Check structured fields (also matching `fields.<key>` when unprefixed during parsing).
        let unprefixed_query = key_lower.strip_prefix("fields.");
        if self.fields.iter().any(|(k, v)| {
            let matched_key = key_matches_or_prefix(k, key_lower)
                || unprefixed_query.is_some_and(|uq| key_matches_or_prefix(k, uq));
            matched_key && value_matches(v, val_lower)
        }) {
            return true;
        }

        // 3. Fall back to normalized aliases.
        if val_lower.is_empty() {
            return false;
        }
        match key_lower {
            "level" | "lvl" | "severity" => contains_ascii_icase(self.level.label(), val_lower),
            "target" | "service" => self
                .target
                .as_deref()
                .is_some_and(|t| contains_ascii_icase(t, val_lower)),
            "msg" | "message" => contains_ascii_icase(&self.message, val_lower),
            "timestamp" | "time" | "ts" => self
                .timestamp
                .as_deref()
                .is_some_and(|t| contains_ascii_icase(t, val_lower)),
            _ => false,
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
    pub other: usize,
    pub invalid_json: usize,
}

impl LevelCounts {
    pub fn from_entries(entries: &[LogEntry]) -> Self {
        let mut counts = Self::default();
        for entry in entries {
            match entry.level {
                LogLevel::Error => counts.error += 1,
                LogLevel::Warn => counts.warn += 1,
                LogLevel::Info => counts.info += 1,
                LogLevel::Debug | LogLevel::Trace => counts.debug += 1,
                LogLevel::Unknown => counts.other += 1,
            }
            if !entry.is_valid_json {
                counts.invalid_json += 1;
            }
        }
        counts
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFilter {
    pub show_error: bool,
    pub show_warn: bool,
    pub show_info: bool,
    pub show_debug: bool,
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
        let level_ok = match entry.level {
            LogLevel::Error => self.show_error,
            LogLevel::Warn => self.show_warn,
            LogLevel::Info => self.show_info,
            LogLevel::Debug | LogLevel::Trace => self.show_debug,
            LogLevel::Unknown => self.show_other,
        };
        level_ok && parsed_query.matches(entry)
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
