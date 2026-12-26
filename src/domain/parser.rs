use std::borrow::Cow;
use std::collections::HashMap;

use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::domain::{LogEntry, LogLevel};

const MAX_NEST_DEPTH: usize = 6;
const UTF8_BOM_BYTES: &[u8] = b"\xEF\xBB\xBF";
/// A number needs at least this many digits before `f64` can lose any of them.
const LOSSY_NUMBER_MIN_DIGITS: usize = 16;

/// Parse raw bytes as JSONL/NDJSON, stripping a leading UTF-8 BOM and converting
/// invalid UTF-8 sequences line-by-line with lossy replacement instead of failing
/// the entire stream.
pub fn parse_jsonl_bytes(bytes: &[u8]) -> Vec<LogEntry> {
    parse_jsonl_bytes_from_line(bytes, 1).0
}

/// Parse raw bytes starting at `start_line` (1-indexed), returning the parsed
/// entries and the next 1-indexed line number for subsequent incremental reads.
pub fn parse_jsonl_bytes_from_line(bytes: &[u8], start_line: usize) -> (Vec<LogEntry>, usize) {
    let bytes = if start_line == 1 {
        bytes.strip_prefix(UTF8_BOM_BYTES).unwrap_or(bytes)
    } else {
        bytes
    };
    let mut line_no = start_line;
    let mut entries = Vec::new();
    for raw_slice in bytes.split(|&b| b == b'\n') {
        let raw_slice = raw_slice.strip_suffix(b"\r").unwrap_or(raw_slice);
        let current_line = line_no;
        line_no += 1;
        let cow = String::from_utf8_lossy(raw_slice);
        if cow.trim().is_empty() {
            continue;
        }
        let has_invalid_utf8 = matches!(cow, Cow::Owned(_));
        entries.push(parse_line_with_flags(current_line, &cow, has_invalid_utf8));
    }
    // `split` on a trailing `\n` yields an extra empty trailing slice; don't advance past it.
    let next_line = if bytes.ends_with(b"\n") {
        line_no.saturating_sub(1)
    } else {
        line_no
    };
    (entries, next_line)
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
        Ok(Value::Object(map)) => parse_object_entry(line_number, trimmed, &map, has_invalid_utf8),
        Ok(other) => LogEntry {
            line_number,
            timestamp: None,
            timestamp_key: None,
            level: LogLevel::Unknown,
            level_raw: None,
            target: None,
            target_key: None,
            message: if value_contains_f64(&other) && contains_long_digit_run(trimmed) {
                trimmed.into()
            } else {
                format_compact_value(&other).into_boxed_str()
            },
            message_key: None,
            fields: Box::new([]),
            raw_json: trimmed.into(),
            is_valid_json: true,
            has_invalid_utf8,
        },
        Err(_) => LogEntry {
            line_number,
            timestamp: None,
            timestamp_key: None,
            level: LogLevel::Unknown,
            level_raw: None,
            target: Some("raw".into()),
            target_key: None,
            message: trimmed.into(),
            message_key: None,
            fields: Box::new([]),
            raw_json: trimmed.into(),
            is_valid_json: false,
            has_invalid_utf8,
        },
    }
}

fn parse_object_entry(
    line_number: usize,
    trimmed: &str,
    map: &Map<String, Value>,
    has_invalid_utf8: bool,
) -> LogEntry {
    let mut flattened: Vec<(Cow<'_, str>, &Value)> = Vec::with_capacity(map.len());
    flatten_object(map, "", 0, &mut flattened);

    // Numbers outside `u64`/`i64` or with more digits than `f64` holds would be
    // shown in a different spelling. Only lines with a long digit run can contain
    // one, so the exact spellings are collected just for those lines (#48, #53).
    // Only numbers that `serde_json` had to store as `f64` can differ from the
    // raw text, so lines without one (string IDs, `u64` timestamps) skip the
    // extra pass even when they contain long digit runs.
    let has_f64_number = flattened.iter().any(|(_, value)| value_contains_f64(value));
    let exact_numbers = (has_f64_number && contains_long_digit_run(trimmed)).then(|| {
        let mut exact = HashMap::new();
        collect_exact_number_texts(trimmed, "", 0, &mut exact);
        exact
    });
    let display_value = |key: &str, value: &Value| -> String {
        if let Some(exact) = exact_numbers.as_ref()
            && let Some(raw_text) = exact.get(key)
        {
            match value {
                Value::Number(number) => {
                    let parsed_text = number.to_string();
                    if !decimal_text_eq(raw_text, &parsed_text) {
                        return (*raw_text).to_string();
                    }
                    return parsed_text;
                }
                Value::Array(_) | Value::Object(_)
                    if value_contains_f64(value) && contains_long_digit_run(raw_text) =>
                {
                    return (*raw_text).to_string();
                }
                _ => {}
            }
        }
        format_compact_value(value)
    };

    let mut consumed: [Option<usize>; 4] = [None; 4];

    let (timestamp_key, timestamp) = match take_first_entry(
        &flattened,
        &["timestamp", "time", "ts", "@timestamp", "datetime", "date"],
        is_present,
    ) {
        Some((idx, key, val)) => {
            consumed[0] = Some(idx);
            (
                Some(intern_meta_key(key)),
                Some(display_value(key, val).into_boxed_str()),
            )
        }
        None => (None, None),
    };

    let (level, level_raw) = match take_first_entry(
        &flattened,
        &["level", "severity", "lvl", "log.level"],
        is_usable_level,
    ) {
        Some((idx, key, val)) => {
            consumed[1] = Some(idx);
            (
                LogLevel::from_value(val),
                Some((
                    intern_meta_key(key),
                    display_value(key, val).into_boxed_str(),
                )),
            )
        }
        None => (LogLevel::Unknown, None),
    };

    let (target_key, target) = match take_first_entry(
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
        is_present,
    ) {
        Some((idx, key, val)) => {
            consumed[2] = Some(idx);
            (
                Some(intern_meta_key(key)),
                Some(display_value(key, val).into_boxed_str()),
            )
        }
        None => (
            None,
            map.get("service")
                .filter(|v| is_present(v))
                .map(|v| display_value("service", v).into_boxed_str()),
        ),
    };

    let (message_key, message) = match take_first_entry(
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
        is_present,
    ) {
        Some((idx, key, val)) => {
            consumed[3] = Some(idx);
            (
                Some(intern_meta_key(key)),
                display_value(key, val).into_boxed_str(),
            )
        }
        None => {
            // A `null` fallback is skipped like a `null` candidate above.
            let fallback = ["event", "error", "err"]
                .into_iter()
                .filter_map(|key| map.get(key).map(|v| (key, v)))
                .find(|(_, v)| is_present(v))
                .map(|(key, v)| display_value(key, v).into_boxed_str())
                .unwrap_or_else(|| trimmed.into());
            (None, fallback)
        }
    };

    let mut fields: Vec<(Box<str>, Box<str>)> =
        Vec::with_capacity(flattened.len().saturating_sub(4));
    for (idx, (k, v)) in flattened.iter().enumerate() {
        if consumed.contains(&Some(idx)) {
            continue;
        }
        let display_key: Box<str> = if let Some(unprefixed) = k.strip_prefix("fields.")
            && !unprefixed.is_empty()
            && !map.keys().any(|tk| tk.eq_ignore_ascii_case(unprefixed))
        {
            unprefixed.into()
        } else {
            k.as_ref().into()
        };
        fields.push((display_key, display_value(k, v).into_boxed_str()));
    }
    fields.sort_by(|a, b| a.0.cmp(&b.0));

    LogEntry {
        line_number,
        timestamp,
        timestamp_key,
        level,
        level_raw,
        target,
        target_key,
        message,
        message_key,
        fields: fields.into_boxed_slice(),
        raw_json: trimmed.into(),
        is_valid_json: true,
        has_invalid_utf8,
    }
}

fn flatten_object<'a>(
    map: &'a Map<String, Value>,
    prefix: &str,
    depth: usize,
    out: &mut Vec<(Cow<'a, str>, &'a Value)>,
) {
    for (k, v) in map {
        let full_key: Cow<'a, str> = if prefix.is_empty() {
            Cow::Borrowed(k.as_str())
        } else {
            Cow::Owned(format!("{prefix}.{k}"))
        };
        match v {
            Value::Object(child) if depth < MAX_NEST_DEPTH && !child.is_empty() => {
                flatten_object(child, &full_key, depth + 1, out);
            }
            other => {
                out.push((full_key, other));
            }
        }
    }
}

/// A candidate whose value is `null` carries no information, so the next
/// candidate key is tried instead (e.g. `"level":null,"severity":"error"`).
fn is_present(value: &Value) -> bool {
    !value.is_null()
}

/// A level additionally needs some text: `"level":""` falls through as well.
fn is_usable_level(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        _ => true,
    }
}

/// Find the first candidate key (in priority order) that is present with a
/// value accepted by `accept`.
fn take_first_entry<'a>(
    flattened: &'a [(Cow<'a, str>, &'a Value)],
    candidates: &[&str],
    accept: fn(&Value) -> bool,
) -> Option<(usize, &'a str, &'a Value)> {
    for &candidate in candidates {
        if let Some((idx, (actual_key, value))) = flattened
            .iter()
            .enumerate()
            .find(|(_, (k, v))| k.eq_ignore_ascii_case(candidate) && accept(v))
        {
            return Some((idx, actual_key.as_ref(), *value));
        }
    }
    None
}

fn intern_meta_key(key: &str) -> Cow<'static, str> {
    match key {
        "timestamp" => Cow::Borrowed("timestamp"),
        "time" => Cow::Borrowed("time"),
        "ts" => Cow::Borrowed("ts"),
        "@timestamp" => Cow::Borrowed("@timestamp"),
        "datetime" => Cow::Borrowed("datetime"),
        "date" => Cow::Borrowed("date"),
        "level" => Cow::Borrowed("level"),
        "severity" => Cow::Borrowed("severity"),
        "lvl" => Cow::Borrowed("lvl"),
        "log.level" => Cow::Borrowed("log.level"),
        "target" => Cow::Borrowed("target"),
        "service" => Cow::Borrowed("service"),
        "service.name" => Cow::Borrowed("service.name"),
        "logger" => Cow::Borrowed("logger"),
        "module" => Cow::Borrowed("module"),
        "component" => Cow::Borrowed("component"),
        "name" => Cow::Borrowed("name"),
        "message" => Cow::Borrowed("message"),
        "msg" => Cow::Borrowed("msg"),
        "fields.message" => Cow::Borrowed("fields.message"),
        "event" => Cow::Borrowed("event"),
        "error" => Cow::Borrowed("error"),
        "error.message" => Cow::Borrowed("error.message"),
        "error.msg" => Cow::Borrowed("error.msg"),
        "err" => Cow::Borrowed("err"),
        "err.message" => Cow::Borrowed("err.message"),
        "err.msg" => Cow::Borrowed("err.msg"),
        other => Cow::Owned(other.to_string()),
    }
}

/// Whether `line` contains a run of digits (optionally with `.`) long enough
/// that a number in it could lose digits when stored as `f64`.
fn contains_long_digit_run(line: &str) -> bool {
    let mut digits = 0usize;
    for &b in line.as_bytes() {
        if b.is_ascii_digit() {
            digits += 1;
            if digits >= LOSSY_NUMBER_MIN_DIGITS {
                return true;
            }
        } else if b != b'.' {
            digits = 0;
        }
    }
    false
}

fn value_contains_f64(value: &Value) -> bool {
    match value {
        Value::Number(n) => n.is_f64(),
        Value::Array(items) => items.iter().any(value_contains_f64),
        Value::Object(map) => map.values().any(value_contains_f64),
        _ => false,
    }
}

/// Collect the original spelling of every number, array, or depth-capped object
/// in `raw` (a JSON object), keyed by the same flattened key that
/// `flatten_object` produces.
fn collect_exact_number_texts<'a>(
    raw: &'a str,
    prefix: &str,
    depth: usize,
    out: &mut HashMap<String, &'a str>,
) {
    let Ok(map) = serde_json::from_str::<HashMap<String, &'a RawValue>>(raw) else {
        return;
    };
    for (key, raw_value) in map {
        let text = raw_value.get();
        let full_key = if prefix.is_empty() {
            key
        } else {
            format!("{prefix}.{key}")
        };
        match text.as_bytes().first() {
            Some(b'{') if depth < MAX_NEST_DEPTH => {
                if depth == 0 && matches!(full_key.as_str(), "service" | "event" | "error" | "err")
                {
                    out.insert(full_key.clone(), text);
                }
                collect_exact_number_texts(text, &full_key, depth + 1, out);
            }
            Some(b'[' | b'{') => {
                out.insert(full_key, text);
            }
            Some(b) if b.is_ascii_digit() || *b == b'-' => {
                out.insert(full_key, text);
            }
            _ => {}
        }
    }
}

/// Compare two JSON number spellings by decimal value (`1.10` == `1.1`,
/// `1e2` == `100`), without going through `f64`.
fn decimal_text_eq(a: &str, b: &str) -> bool {
    match (normalize_decimal(a), normalize_decimal(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// Normalize a JSON number into `(negative, significant digits, power of ten)`
/// with no leading or trailing zeros, so equal values compare equal.
fn normalize_decimal(text: &str) -> Option<(bool, String, i64)> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(pos) => (&unsigned[..pos], unsigned[pos + 1..].parse::<i64>().ok()?),
        None => (unsigned, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part
        .bytes()
        .chain(frac_part.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut digits = format!("{int_part}{frac_part}");
    let mut power = exponent.checked_sub(i64::try_from(frac_part.len()).ok()?)?;
    let trailing_zeros = digits.len() - digits.trim_end_matches('0').len();
    digits.truncate(digits.len() - trailing_zeros);
    power = power.checked_add(i64::try_from(trailing_zeros).ok()?)?;
    let digits = digits.trim_start_matches('0').to_string();
    if digits.is_empty() {
        return Some((false, String::new(), 0));
    }
    Some((negative, digits, power))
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
    fn numbers_that_f64_cannot_hold_keep_their_original_spelling() {
        let entry = parse_line(
            1,
            r#"{"id":12345678901234567890123,"n":0.12345678901234567890,"a":1.10,"neg":-98765432109876543210,"ctx":{"trace":340282366920938463463374607431768211455},"small":42,"msg":"x"}"#,
        );
        let field = |key: &str| {
            entry
                .fields
                .iter()
                .find(|(k, _)| k.as_ref() == key)
                .map(|(_, v)| v.to_string())
        };
        assert_eq!(field("id").as_deref(), Some("12345678901234567890123"));
        assert_eq!(field("n").as_deref(), Some("0.12345678901234567890"));
        assert_eq!(field("neg").as_deref(), Some("-98765432109876543210"));
        assert_eq!(
            field("ctx.trace").as_deref(),
            Some("340282366920938463463374607431768211455")
        );
        // Values that `f64` holds exactly keep the usual normalized spelling.
        assert_eq!(field("a").as_deref(), Some("1.1"));
        assert_eq!(field("small").as_deref(), Some("42"));
        assert!(entry.matches_query("id:12345678901234567890123"));

        // The formatted payload is the raw line re-indented, digit for digit.
        let pretty = entry.format_pretty_json();
        assert!(pretty.contains("\"id\": 12345678901234567890123,"));
        assert!(pretty.contains("\"a\": 1.10,"));
    }

    #[test]
    fn preserves_exact_numbers_in_arrays_metadata_and_top_level_values() {
        let with_big_array = parse_line(
            1,
            r#"{"ids":[12345678901234567890123,0.12345678901234567890],"msg":"x"}"#,
        );
        let ids = with_big_array
            .fields
            .iter()
            .find(|(k, _)| k.as_ref() == "ids")
            .map(|(_, v)| v.as_ref());
        assert_eq!(
            ids,
            Some("[12345678901234567890123,0.12345678901234567890]")
        );
        assert!(with_big_array.matches_query("ids:12345678901234567890123"));

        // Normal integer arrays stay compactly serialized without needing raw text.
        let normal_array = parse_line(
            2,
            r#"{"ids":[1,2,3],"big":12345678901234567890123,"msg":"x"}"#,
        );
        let normal_ids = normal_array
            .fields
            .iter()
            .find(|(k, _)| k.as_ref() == "ids")
            .map(|(_, v)| v.as_ref());
        assert_eq!(normal_ids, Some("[1,2,3]"));

        // Consumed metadata numbers keep exact spelling too.
        let meta_nums = parse_line(
            3,
            r#"{"message":12345678901234567890123,"timestamp":12345678901234567890123}"#,
        );
        assert_eq!(meta_nums.message.as_ref(), "12345678901234567890123");
        assert_eq!(
            meta_nums.timestamp.as_deref(),
            Some("12345678901234567890123")
        );

        // Top-level non-object JSON arrays with oversized numbers keep raw spelling.
        let top_level = parse_line(4, r#"[12345678901234567890123]"#);
        assert_eq!(top_level.message.as_ref(), "[12345678901234567890123]");

        // Object fallbacks (e.g. `error` object without `message`) keep exact numbers.
        let fallback_obj = parse_line(
            5,
            r#"{"level":"error","error":{"id":12345678901234567890123}}"#,
        );
        assert_eq!(
            fallback_obj.message.as_ref(),
            r#"{"id":12345678901234567890123}"#
        );

        // Top-level scalar oversized number keeps raw spelling.
        let top_level_scalar = parse_line(6, "12345678901234567890123");
        assert_eq!(top_level_scalar.message.as_ref(), "12345678901234567890123");
    }

    #[test]
    fn long_digit_runs_inside_strings_do_not_change_field_values() {
        let entry = parse_line(
            1,
            r#"{"order":"1234567890123456789012","count":1766376070102,"ratio":0.5,"msg":"x"}"#,
        );
        let fields: Vec<(&str, &str)> = entry
            .fields
            .iter()
            .map(|(k, v)| (k.as_ref(), v.as_ref()))
            .collect();
        assert_eq!(
            fields,
            vec![
                ("count", "1766376070102"),
                ("order", "1234567890123456789012"),
                ("ratio", "0.5")
            ]
        );
    }

    #[test]
    fn exact_number_pass_runs_only_for_lines_with_an_f64_number() {
        use super::contains_long_digit_run;
        // Long digit runs in strings or in `u64` values need no second pass, and
        // their values are shown exactly as before.
        let ids = r#"{"trace":"12345678901234567890","snowflake":1234567890123456789,"msg":"x"}"#;
        assert!(contains_long_digit_run(ids));
        let entry = parse_line(1, ids);
        let fields: Vec<(&str, &str)> = entry
            .fields
            .iter()
            .map(|(k, v)| (k.as_ref(), v.as_ref()))
            .collect();
        assert_eq!(
            fields,
            vec![
                ("snowflake", "1234567890123456789"),
                ("trace", "12345678901234567890")
            ]
        );
    }

    #[test]
    fn decimal_spellings_compare_by_value() {
        use super::{contains_long_digit_run, decimal_text_eq};
        assert!(decimal_text_eq("1.10", "1.1"));
        assert!(decimal_text_eq("1e2", "100"));
        assert!(decimal_text_eq("1E+2", "100.0"));
        assert!(decimal_text_eq("-0.0", "0"));
        assert!(decimal_text_eq("12.5e-1", "1.25"));
        assert!(!decimal_text_eq(
            "12345678901234567890123",
            "1.2345678901234568e22"
        ));
        assert!(!decimal_text_eq(
            "0.12345678901234567890",
            "0.12345678901234568"
        ));
        assert!(!decimal_text_eq("-1", "1"));

        assert!(contains_long_digit_run(r#"{"id":1234567890123456}"#));
        assert!(contains_long_digit_run(r#"{"n":0.123456789012345678}"#));
        assert!(!contains_long_digit_run(
            r#"{"ts":"2026-12-22T04:01:10.102Z","n":123456789012345}"#
        ));
    }

    #[test]
    fn parses_tracing_pino_zap_and_slog_default_outputs() {
        // tracing-subscriber 0.3 fmt().json()
        let tracing_entry = parse_line(
            1,
            r#"{"timestamp":"2026-12-22T22:29:53.916579Z","level":"INFO","fields":{"message":"server started","port":8080},"target":"bench"}"#,
        );
        assert_eq!(tracing_entry.message.as_ref(), "server started");
        assert_eq!(tracing_entry.level, LogLevel::Info);
        assert_eq!(tracing_entry.target.as_deref(), Some("bench"));
        assert!(tracing_entry.matches_query("port:8080"));
        assert!(tracing_entry.matches_query("fields.port:8080"));
        assert!(
            tracing_entry
                .fields
                .iter()
                .any(|(k, v)| k.as_ref() == "port" && v.as_ref() == "8080")
        );

        // pino default output
        let pino_entry = parse_line(
            2,
            r#"{"level":30,"time":1766376070102,"pid":42,"hostname":"web-1","msg":"request completed"}"#,
        );
        assert_eq!(pino_entry.level, LogLevel::Info);
        assert_eq!(pino_entry.message.as_ref(), "request completed");
        assert_eq!(pino_entry.timestamp.as_deref(), Some("1766376070102"));
        assert!(pino_entry.matches_query("hostname:web-1"));

        // zap default JSON output
        let zap_entry = parse_line(
            3,
            r#"{"level":"error","ts":1766376070.102,"caller":"app/main.go:42","msg":"db connect failed","err":{"code":"E1"}}"#,
        );
        assert_eq!(zap_entry.level, LogLevel::Error);
        assert_eq!(zap_entry.message.as_ref(), "db connect failed");
        assert!(zap_entry.matches_query("err.code:E1"));

        // Go log/slog default JSON output
        let slog_entry = parse_line(
            4,
            r#"{"time":"2026-12-22T04:01:10.102Z","level":"WARN","msg":"slow query","log":{"level":"error"},"duration_ms":350}"#,
        );
        assert_eq!(slog_entry.level, LogLevel::Warn);
        assert_eq!(slog_entry.message.as_ref(), "slow query");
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
                .any(|(k, v)| k.as_ref() == "logger" && v.as_ref() == "db.pool")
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
        assert_eq!(entries[0].message.as_ref(), "first");

        assert!(entries[1].has_invalid_utf8);
        assert_eq!(entries[2].message.as_ref(), "third");
        assert!(!entries[2].has_invalid_utf8);
    }

    #[test]
    fn extracts_nested_error_and_service_and_matches_parent_key_prefixes() {
        let error_obj = parse_line(
            1,
            r#"{"level":"error","error":{"message":"boom","code":"E1"}}"#,
        );
        assert_eq!(error_obj.message.as_ref(), "boom");
        assert!(
            error_obj
                .fields
                .iter()
                .any(|(k, v)| k.as_ref() == "error.code" && v.as_ref() == "E1")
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
        assert_eq!(error_no_msg.message.as_ref(), r#"{"code":"E1"}"#);
        assert!(
            error_no_msg
                .fields
                .iter()
                .any(|(k, v)| k.as_ref() == "error.code" && v.as_ref() == "E1")
        );

        let no_dot_boundary = parse_line(5, r#"{"level":"info","error_code":"E1"}"#);
        assert!(!no_dot_boundary.matches_query("error:E1"));

        let event_obj = parse_line(6, r#"{"level":"info","event":{"action":"login"}}"#);
        assert_eq!(event_obj.message.as_ref(), r#"{"action":"login"}"#);
        assert!(
            event_obj
                .fields
                .iter()
                .any(|(k, v)| k.as_ref() == "event.action" && v.as_ref() == "login")
        );
        assert!(event_obj.matches_query("event:login"));
        assert!(event_obj.matches_query("event.action:login"));
    }

    #[test]
    fn null_and_empty_candidates_fall_through_to_the_next_key() {
        let null_level = parse_line(1, r#"{"level":null,"severity":"error","msg":"m"}"#);
        assert_eq!(null_level.level, LogLevel::Error);
        assert!(null_level.matches_query("severity:error"));
        // The skipped key stays visible as an ordinary field.
        assert!(
            null_level
                .fields
                .iter()
                .any(|(k, v)| k.as_ref() == "level" && v.as_ref() == "null")
        );

        let empty_level = parse_line(2, r#"{"level":"","lvl":"warn","msg":"m"}"#);
        assert_eq!(empty_level.level, LogLevel::Warn);

        let null_message = parse_line(3, r#"{"level":"info","message":null,"msg":"real text"}"#);
        assert_eq!(null_message.message.as_ref(), "real text");

        let null_time_and_target = parse_line(
            4,
            r#"{"timestamp":null,"time":"2026-12-22T04:01:10Z","service":null,"logger":"db","msg":"m"}"#,
        );
        assert_eq!(
            null_time_and_target.timestamp.as_deref(),
            Some("2026-12-22T04:01:10Z")
        );
        assert_eq!(null_time_and_target.target.as_deref(), Some("db"));

        // The object-valued fallbacks skip `null` too (review of #52).
        let null_service = parse_line(7, r#"{"service":null,"msg":"hello"}"#);
        assert_eq!(null_service.target, None);
        let null_event = parse_line(8, r#"{"event":null,"error":{"code":"E1"}}"#);
        assert_eq!(null_event.message.as_ref(), r#"{"code":"E1"}"#);
        let null_error_only = r#"{"error":null,"level":"info"}"#;
        assert_eq!(
            parse_line(9, null_error_only).message.as_ref(),
            null_error_only
        );

        // Nothing usable anywhere: same result as a missing level.
        let all_null = parse_line(5, r#"{"level":null,"severity":null,"msg":"m"}"#);
        assert_eq!(all_null.level, LogLevel::Unknown);
        // An empty message is still a message.
        let empty_message = parse_line(6, r#"{"level":"info","message":"","msg":"other"}"#);
        assert_eq!(empty_message.message.as_ref(), "");
    }
}
