use serde_json::Value;
use std::path::Path;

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
    search_haystack: String,
}

impl LogEntry {
    pub fn parse_line(line_number: usize, raw_line: &str) -> Self {
        let trimmed = raw_line.trim();
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(map)) => {
                let timestamp = extract_string(
                    &map,
                    &["timestamp", "time", "ts", "@timestamp", "datetime", "date"],
                );
                let level = ["level", "severity", "lvl", "log.level"]
                    .iter()
                    .find_map(|k| map.get(*k))
                    .map(LogLevel::from_value)
                    .unwrap_or(LogLevel::Unknown);
                let target = extract_string(
                    &map,
                    &["target", "service", "logger", "module", "component", "name"],
                );
                let message = extract_string(&map, &["message", "msg", "event", "error", "err"])
                    .unwrap_or_else(|| trimmed.to_string());

                let mut fields: Vec<(String, String)> = map
                    .iter()
                    .filter(|(k, _)| {
                        !matches!(
                            k.as_str(),
                            "timestamp"
                                | "time"
                                | "ts"
                                | "@timestamp"
                                | "datetime"
                                | "date"
                                | "level"
                                | "severity"
                                | "lvl"
                                | "log.level"
                                | "target"
                                | "service"
                                | "logger"
                                | "module"
                                | "component"
                                | "name"
                                | "message"
                                | "msg"
                        )
                    })
                    .map(|(k, v)| (k.clone(), format_compact_value(v)))
                    .collect();
                fields.sort_by(|a, b| a.0.cmp(&b.0));

                let pretty_json = serde_json::to_string_pretty(&Value::Object(map))
                    .unwrap_or_else(|_| trimmed.to_string());
                let search_haystack = trimmed.to_ascii_lowercase();

                Self {
                    line_number,
                    timestamp,
                    level,
                    target,
                    message,
                    fields,
                    raw_json: trimmed.to_string(),
                    pretty_json,
                    is_valid_json: true,
                    search_haystack,
                }
            }
            Ok(other) => {
                let pretty_json =
                    serde_json::to_string_pretty(&other).unwrap_or_else(|_| trimmed.to_string());
                Self {
                    line_number,
                    timestamp: None,
                    level: LogLevel::Unknown,
                    target: None,
                    message: format_compact_value(&other),
                    fields: Vec::new(),
                    raw_json: trimmed.to_string(),
                    pretty_json,
                    is_valid_json: true,
                    search_haystack: trimmed.to_ascii_lowercase(),
                }
            }
            Err(_) => Self {
                line_number,
                timestamp: None,
                level: LogLevel::Unknown,
                target: Some("raw".to_string()),
                message: trimmed.to_string(),
                fields: Vec::new(),
                raw_json: trimmed.to_string(),
                pretty_json: trimmed.to_string(),
                is_valid_json: false,
                search_haystack: trimmed.to_ascii_lowercase(),
            },
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return true;
        }
        trimmed.split_whitespace().all(|token| {
            let needle = token.to_ascii_lowercase();
            if let Some((key, val)) = needle.split_once(':').or_else(|| needle.split_once('='))
                && !key.is_empty()
                && !val.is_empty()
            {
                return self.matches_field_query(key, val);
            }
            self.search_haystack.contains(&needle)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
        let mut counts = Self {
            error: 0,
            warn: 0,
            info: 0,
            debug: 0,
            other: 0,
            invalid_json: 0,
        };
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

pub fn parse_jsonl_str(content: &str) -> Vec<LogEntry> {
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(ix, line)| LogEntry::parse_line(ix + 1, line))
        .collect()
}

pub fn parse_jsonl_file(path: &Path) -> Result<Vec<LogEntry>, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|err| format!("Failed to read {}: {}", path.display(), err))?;
    Ok(parse_jsonl_str(&content))
}

fn extract_string(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        map.get(*k).map(|v| match v {
            Value::String(s) => s.clone(),
            other => format_compact_value(other),
        })
    })
}

fn format_compact_value(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(value).unwrap_or_else(|_| "<invalid>".to_string())
        }
    }
}

pub fn sample_jsonl() -> &'static str {
    r#"{"timestamp":"2026-12-22T04:01:10.102Z","level":"INFO","service":"api-gateway","message":"HTTP server listening on 0.0.0.0:8080","port":8080,"workers":8}
{"timestamp":"2026-12-22T04:01:11.420Z","level":"DEBUG","service":"auth-worker","message":"JWKS cache refreshed","keys":3,"ttl_sec":3600}
{"timestamp":"2026-12-22T04:01:12.019Z","level":"INFO","service":"checkout","message":"Order created","order_id":"ord_9f82a","amount_jpy":12800,"region":"ap-northeast-1"}
{"timestamp":"2026-12-22T04:01:13.884Z","level":"WARN","service":"db-pool","message":"Connection pool nearing saturation","active":46,"max":50,"wait_ms":142}
{"timestamp":"2026-12-22T04:01:14.211Z","level":"ERROR","service":"payment-stripe","message":"Upstream gateway timeout after 3 retries","order_id":"ord_9f82a","status":504,"latency_ms":9012,"retryable":true}
{"timestamp":"2026-12-22T04:01:14.990Z","level":"INFO","service":"agent-runner","message":"Tool call completed","tool":"cargo_test","duration_ms":1840,"passed":24}
{"timestamp":"2026-12-22T04:01:15.302Z","level":40,"service":"pino-edge","message":"Rate limit threshold reached for tenant","tenant":"acme-jp","rpm":980}
{"timestamp":"2026-12-22T04:01:16.005Z","level":50,"service":"pino-edge","message":"Redis replica read failed; falling back to primary","shard":"ap-1","err_code":"ECONNRESET"}
{"timestamp":"2026-12-22T04:01:16.512Z","level":"DEBUG","service":"scheduler","message":"Enqueued nightly compaction job","job_id":"cmp_20261222","partitions":12}
this line is malformed raw output from stderr (not valid json)
{"timestamp":"2026-12-22T04:01:17.880Z","level":"INFO","service":"api-gateway","message":"Health check passed","status":200,"latency_ms":2}
{"timestamp":"2026-12-22T04:01:18.410Z","level":"ERROR","service":"checkout","message":"Failed to commit inventory reservation","order_id":"ord_9f82b","sku":"SKU-4410","reason":"insufficient_stock"}"#
}
