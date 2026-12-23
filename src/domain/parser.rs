use std::borrow::Cow;
use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::domain::{LogEntry, LogLevel};

const MAX_NEST_DEPTH: usize = 6;
const UTF8_BOM_BYTES: &[u8] = b"\xEF\xBB\xBF";

/// Parse raw bytes as JSONL/NDJSON, stripping a leading UTF-8 BOM and converting
/// invalid UTF-8 sequences line-by-line with lossy replacement instead of failing
/// the entire stream.
pub fn parse_jsonl_bytes(bytes: &[u8]) -> Vec<LogEntry> {
    let bytes = bytes.strip_prefix(UTF8_BOM_BYTES).unwrap_or(bytes);
    bytes
        .split(|&b| b == b'\n')
        .enumerate()
        .filter_map(|(ix, raw_slice)| {
            let raw_slice = raw_slice.strip_suffix(b"\r").unwrap_or(raw_slice);
            let cow = String::from_utf8_lossy(raw_slice);
            if cow.trim().is_empty() {
                return None;
            }
            let has_invalid_utf8 = matches!(cow, Cow::Owned(_));
            Some(parse_line_with_flags(ix + 1, &cow, has_invalid_utf8))
        })
        .collect()
}

pub fn parse_jsonl_str(content: &str) -> Vec<LogEntry> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    content
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(ix, line)| parse_line_with_flags(ix + 1, line, false))
        .collect()
}

pub fn parse_line(line_number: usize, raw_line: &str) -> LogEntry {
    parse_line_with_flags(line_number, raw_line, false)
}

fn parse_line_with_flags(line_number: usize, raw_line: &str, has_invalid_utf8: bool) -> LogEntry {
    let trimmed = raw_line.trim();
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(map)) => parse_object_entry(line_number, trimmed, map, has_invalid_utf8),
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
                searchable_fields: Vec::new(),
                raw_json: trimmed.to_string(),
                pretty_json,
                is_valid_json: true,
                has_invalid_utf8,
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
            searchable_fields: Vec::new(),
            raw_json: trimmed.to_string(),
            pretty_json: trimmed.to_string(),
            is_valid_json: false,
            has_invalid_utf8,
            search_haystack: trimmed.to_ascii_lowercase(),
        },
    }
}

fn parse_object_entry(
    line_number: usize,
    trimmed: &str,
    map: Map<String, Value>,
    has_invalid_utf8: bool,
) -> LogEntry {
    let mut flattened: Vec<(String, Value)> = Vec::new();
    flatten_object(&map, "", 0, &mut flattened);

    let mut consumed_keys: HashSet<String> = HashSet::new();

    let timestamp = take_first_string(
        &flattened,
        &["timestamp", "time", "ts", "@timestamp", "datetime", "date"],
        &mut consumed_keys,
    );

    let level = take_first_value(
        &flattened,
        &["level", "severity", "lvl", "log.level"],
        &mut consumed_keys,
    )
    .map(LogLevel::from_value)
    .unwrap_or(LogLevel::Unknown);

    let target = take_first_string(
        &flattened,
        &[
            "target",
            "service",
            "service.name",
            "logger",
            "module",
            "component",
            "name",
        ],
        &mut consumed_keys,
    )
    .or_else(|| map.get("service").map(format_compact_value));

    let message = take_first_string(
        &flattened,
        &[
            "message",
            "msg",
            "fields.message",
            "event",
            "error",
            "error.message",
            "error.msg",
            "err",
            "err.message",
            "err.msg",
        ],
        &mut consumed_keys,
    )
    .or_else(|| {
        map.get("event")
            .or_else(|| map.get("error"))
            .or_else(|| map.get("err"))
            .map(format_compact_value)
    })
    .unwrap_or_else(|| trimmed.to_string());

    // Build searchable_fields from ALL flattened original keys + tracing `fields.*` unprefixed aliases.
    let mut searchable_fields: Vec<(String, String)> = Vec::with_capacity(flattened.len());
    let top_level_keys: HashSet<String> = map.keys().map(|k| k.to_ascii_lowercase()).collect();

    for (k, v) in &flattened {
        let val_str = format_compact_value(v);
        let key_lower = k.to_ascii_lowercase();
        let val_lower = val_str.to_ascii_lowercase();
        searchable_fields.push((key_lower.clone(), val_lower.clone()));

        if let Some(unprefixed) = key_lower.strip_prefix("fields.")
            && !unprefixed.is_empty()
            && !top_level_keys.contains(unprefixed)
        {
            searchable_fields.push((unprefixed.to_string(), val_lower));
        }
    }

    // Build display fields excluding ONLY the keys that were actually consumed above.
    let mut fields: Vec<(String, String)> = flattened
        .iter()
        .filter(|(k, _)| !consumed_keys.contains(k.as_str()))
        .map(|(k, v)| {
            let display_key = if let Some(unprefixed) = k.strip_prefix("fields.")
                && !unprefixed.is_empty()
                && !top_level_keys.contains(&unprefixed.to_ascii_lowercase())
            {
                unprefixed.to_string()
            } else {
                k.clone()
            };
            (display_key, format_compact_value(v))
        })
        .collect();
    fields.sort_by(|a, b| a.0.cmp(&b.0));

    let pretty_json =
        serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_else(|_| trimmed.to_string());

    LogEntry {
        line_number,
        timestamp,
        level,
        target,
        message,
        fields,
        searchable_fields,
        raw_json: trimmed.to_string(),
        pretty_json,
        is_valid_json: true,
        has_invalid_utf8,
        search_haystack: trimmed.to_ascii_lowercase(),
    }
}

fn flatten_object(
    map: &Map<String, Value>,
    prefix: &str,
    depth: usize,
    out: &mut Vec<(String, Value)>,
) {
    for (k, v) in map {
        let full_key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            Value::Object(child) if depth < MAX_NEST_DEPTH && !child.is_empty() => {
                flatten_object(child, &full_key, depth + 1, out);
            }
            other => {
                out.push((full_key, other.clone()));
            }
        }
    }
}

fn take_first_value<'a>(
    flattened: &'a [(String, Value)],
    candidates: &[&str],
    consumed: &mut HashSet<String>,
) -> Option<&'a Value> {
    for &candidate in candidates {
        if let Some((actual_key, value)) = flattened
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(candidate))
        {
            consumed.insert(actual_key.clone());
            return Some(value);
        }
    }
    None
}

fn take_first_string(
    flattened: &[(String, Value)],
    candidates: &[&str],
    consumed: &mut HashSet<String>,
) -> Option<String> {
    take_first_value(flattened, candidates, consumed).map(|v| match v {
        Value::String(s) => s.clone(),
        other => format_compact_value(other),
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

#[cfg(test)]
mod tests {
    use super::{parse_jsonl_bytes, parse_line};
    use crate::domain::LogLevel;

    #[test]
    fn parses_tracing_pino_zap_and_slog_default_outputs() {
        // tracing-subscriber 0.3 fmt().json()
        let tracing_entry = parse_line(
            1,
            r#"{"timestamp":"2026-12-22T22:29:53.916579Z","level":"INFO","fields":{"message":"server started","port":8080},"target":"bench"}"#,
        );
        assert_eq!(tracing_entry.message, "server started");
        assert_eq!(tracing_entry.level, LogLevel::Info);
        assert_eq!(tracing_entry.target.as_deref(), Some("bench"));
        assert!(tracing_entry.matches_query("port:8080"));
        assert!(tracing_entry.matches_query("fields.port:8080"));
        assert!(
            tracing_entry
                .fields
                .iter()
                .any(|(k, v)| k == "port" && v == "8080")
        );

        // pino default output
        let pino_entry = parse_line(
            2,
            r#"{"level":30,"time":1766376070102,"pid":42,"hostname":"web-1","msg":"request completed"}"#,
        );
        assert_eq!(pino_entry.level, LogLevel::Info);
        assert_eq!(pino_entry.message, "request completed");
        assert_eq!(pino_entry.timestamp.as_deref(), Some("1766376070102"));
        assert!(pino_entry.matches_query("hostname:web-1"));

        // zap default JSON output
        let zap_entry = parse_line(
            3,
            r#"{"level":"error","ts":1766376070.102,"caller":"app/main.go:42","msg":"db connect failed","err":{"code":"E1"}}"#,
        );
        assert_eq!(zap_entry.level, LogLevel::Error);
        assert_eq!(zap_entry.message, "db connect failed");
        assert!(zap_entry.matches_query("err.code:E1"));

        // Go log/slog default JSON output
        let slog_entry = parse_line(
            4,
            r#"{"time":"2026-12-22T04:01:10.102Z","level":"WARN","msg":"slow query","log":{"level":"error"},"duration_ms":350}"#,
        );
        assert_eq!(slog_entry.level, LogLevel::Warn);
        assert_eq!(slog_entry.message, "slow query");
        assert!(slog_entry.matches_query("duration_ms:350"));

        // Nested log.level extraction
        let nested_level = parse_line(5, r#"{"log":{"level":"error"},"msg":"nested"}"#);
        assert_eq!(nested_level.level, LogLevel::Error);
    }

    #[test]
    fn preserves_unconsumed_normalized_keys_and_searches_original_keys() {
        let entry = parse_line(
            1,
            r#"{"service":"api","logger":"db.pool","severity":"error","timestamp":"2026-12-22T00:00:01Z"}"#,
        );
        assert!(entry.matches_query("logger:db"));
        assert!(entry.matches_query("severity:error"));
        assert!(entry.matches_query("timestamp:2026"));
        assert!(!entry.matches_query("-logger:db"));

        // service was consumed as target; logger must remain visible in detail fields
        assert!(
            entry
                .fields
                .iter()
                .any(|(k, v)| k == "logger" && v == "db.pool")
        );
    }

    #[test]
    fn parses_bom_and_invalid_utf8_bytes_without_losing_valid_lines() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\xEF\xBB\xBF");
        bytes.extend_from_slice(br#"{"level":"INFO","msg":"first"}"#);
        bytes.push(b'\n');
        // Shift_JIS bytes mixed in second line
        bytes.extend_from_slice(b"{\"level\":\"WARN\",\"msg\":\"\x82\xA0\"}\n");
        bytes.extend_from_slice(br#"{"level":"ERROR","msg":"third"}"#);

        let entries = parse_jsonl_bytes(&bytes);
        assert_eq!(entries.len(), 3);
        assert!(entries[0].is_valid_json);
        assert!(!entries[0].has_invalid_utf8);
        assert_eq!(entries[0].message, "first");

        assert!(entries[1].has_invalid_utf8);
        assert_eq!(entries[2].message, "third");
        assert!(!entries[2].has_invalid_utf8);
    }

    #[test]
    fn extracts_nested_error_and_service_and_matches_parent_key_prefixes() {
        let error_obj = parse_line(
            1,
            r#"{"level":"error","error":{"message":"boom","code":"E1"}}"#,
        );
        assert_eq!(error_obj.message, "boom");
        assert!(
            error_obj
                .fields
                .iter()
                .any(|(k, v)| k == "error.code" && v == "E1")
        );
        assert!(error_obj.matches_query("error:boom"));
        assert!(error_obj.matches_query("error:E1"));
        assert!(error_obj.matches_query("error.code:E1"));

        let service_obj = parse_line(
            2,
            r#"{"level":"info","service":{"name":"api"},"message":"x"}"#,
        );
        assert_eq!(service_obj.target.as_deref(), Some("api"));
        assert!(service_obj.matches_query("service:api"));
        assert!(service_obj.matches_query("target:api"));

        let err_obj = parse_line(3, r#"{"level":"error","err":{"code":"E1"},"msg":"m"}"#);
        assert!(err_obj.matches_query("err:E1"));

        let error_no_msg = parse_line(4, r#"{"level":"error","error":{"code":"E1"}}"#);
        assert_eq!(error_no_msg.message, r#"{"code":"E1"}"#);
        assert!(
            error_no_msg
                .fields
                .iter()
                .any(|(k, v)| k == "error.code" && v == "E1")
        );

        let no_dot_boundary = parse_line(5, r#"{"level":"info","error_code":"E1"}"#);
        assert!(!no_dot_boundary.matches_query("error:E1"));

        let event_obj = parse_line(6, r#"{"level":"info","event":{"action":"login"}}"#);
        assert_eq!(event_obj.message, r#"{"action":"login"}"#);
        assert!(
            event_obj
                .fields
                .iter()
                .any(|(k, v)| k == "event.action" && v == "login")
        );
        assert!(event_obj.matches_query("event:login"));
        assert!(event_obj.matches_query("event.action:login"));
    }
}
