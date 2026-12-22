pub mod parser;

use serde_json::Value;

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
        match raw.trim().to_ascii_lowercase().as_str() {
            "error" | "err" | "fatal" | "critical" | "crit" | "panic" | "emerg" => Self::Error,
            "warn" | "warning" => Self::Warn,
            "info" | "information" | "notice" => Self::Info,
            "debug" | "dbg" => Self::Debug,
            "trace" | "verbose" => Self::Trace,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub line_number: usize,
    pub timestamp: Option<String>,
    pub level: LogLevel,
    pub target: Option<String>,
    pub message: String,
    pub fields: Vec<(String, String)>,
    pub raw_json: String,
    pub pretty_json: String,
    pub is_valid_json: bool,
    pub(crate) search_haystack: String,
}

impl LogEntry {
    pub fn matches_query(&self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        trimmed.split_whitespace().all(|token| {
            let (negated, raw) = match token.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, token),
            };
            let needle = raw.to_ascii_lowercase();
            let matched = if let Some((key, val)) =
                needle.split_once(':').or_else(|| needle.split_once('='))
                && !key.is_empty()
                && !val.is_empty()
            {
                self.matches_field_query(key, val)
            } else {
                self.search_haystack.contains(&needle)
            };
            if negated { !matched } else { matched }
        })
    }

    fn matches_field_query(&self, key: &str, val: &str) -> bool {
        match key {
            "level" | "lvl" => self.level.label().to_ascii_lowercase().contains(val),
            "target" | "service" => self
                .target
                .as_deref()
                .is_some_and(|t| t.to_ascii_lowercase().contains(val)),
            "msg" | "message" => self.message.to_ascii_lowercase().contains(val),
            _ => self.fields.iter().any(|(k, v)| {
                k.to_ascii_lowercase() == key && v.to_ascii_lowercase().contains(val)
            }),
        }
    }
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
        level_ok && entry.matches_query(&self.query)
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}
