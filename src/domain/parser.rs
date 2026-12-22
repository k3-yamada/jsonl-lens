use serde_json::Value;

use crate::domain::{LogEntry, LogLevel};

pub fn parse_jsonl_str(content: &str) -> Vec<LogEntry> {
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(ix, line)| parse_line(ix + 1, line))
        .collect()
}

pub fn parse_line(line_number: usize, raw_line: &str) -> LogEntry {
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

            LogEntry {
                line_number,
                timestamp,
                level,
                target,
                message,
                fields,
                raw_json: trimmed.to_string(),
                pretty_json,
                is_valid_json: true,
                search_haystack: trimmed.to_ascii_lowercase(),
            }
        }
        Ok(other) => {
            let pretty_json =
                serde_json::to_string_pretty(&other).unwrap_or_else(|_| trimmed.to_string());
            LogEntry {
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
        Err(_) => LogEntry {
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
