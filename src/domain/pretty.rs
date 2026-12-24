//! Pretty-printing of a JSON line without re-serializing it.

const INDENT: &str = "  ";

/// Re-indent `raw` JSON using its original tokens verbatim, so number spelling
/// (`12345678901234567890123`, `1.10`), key order, duplicate keys and string
/// escapes are all preserved exactly (#48). The layout matches
/// `serde_json::to_string_pretty`.
///
/// `max_chars` stops the output once it holds at least that many characters, so
/// the cost stays bounded for huge lines; the returned flag tells whether the
/// output was cut short. `raw` must be valid JSON.
pub fn pretty_print_raw_json(raw: &str, max_chars: Option<usize>) -> (String, bool) {
    let limit = max_chars.unwrap_or(usize::MAX);
    let mut out = String::with_capacity(raw.len().min(limit).saturating_add(raw.len() / 4));
    let mut emitted = 0usize;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if emitted >= limit {
            return (out, true);
        }
        if in_string {
            out.push(ch);
            emitted += 1;
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                out.push(ch);
                emitted += 1;
            }
            '{' | '[' => {
                while chars.peek().is_some_and(|c| c.is_whitespace()) {
                    chars.next();
                }
                let close = if ch == '{' { '}' } else { ']' };
                out.push(ch);
                if chars.peek() == Some(&close) {
                    chars.next();
                    out.push(close);
                    emitted += 2;
                } else {
                    depth += 1;
                    emitted += 1 + push_newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                emitted += push_newline(&mut out, depth) + 1;
                out.push(ch);
            }
            ',' => {
                out.push(ch);
                emitted += 1 + push_newline(&mut out, depth);
            }
            ':' => {
                out.push_str(": ");
                emitted += 2;
            }
            c if c.is_whitespace() => {}
            other => {
                out.push(other);
                emitted += 1;
            }
        }
    }
    (out, false)
}

fn push_newline(out: &mut String, depth: usize) -> usize {
    out.push('\n');
    for _ in 0..depth {
        out.push_str(INDENT);
    }
    1 + depth * INDENT.len()
}

#[cfg(test)]
mod tests {
    use super::pretty_print_raw_json;

    fn pretty(raw: &str) -> String {
        let (text, truncated) = pretty_print_raw_json(raw, None);
        assert!(!truncated);
        text
    }

    #[test]
    fn matches_serde_layout_for_nested_documents() {
        let raw = r#"{"a":1,"b":{"c":[1,2,{"d":null}],"e":"x"},"f":[],"g":{},"h":[ ],"i":{ }}"#;
        let expected = "{\n  \"a\": 1,\n  \"b\": {\n    \"c\": [\n      1,\n      2,\n      {\n        \"d\": null\n      }\n    ],\n    \"e\": \"x\"\n  },\n  \"f\": [],\n  \"g\": {},\n  \"h\": [],\n  \"i\": {}\n}";
        assert_eq!(pretty(raw), expected);

        // Same layout as serde_json for a document it can represent exactly.
        let value: serde_json::Value =
            serde_json::from_str(r#"{"a":[1,{"b":true}],"c":"x"}"#).unwrap();
        assert_eq!(
            pretty(r#"{"a":[1,{"b":true}],"c":"x"}"#),
            serde_json::to_string_pretty(&value).unwrap()
        );
    }

    #[test]
    fn preserves_number_spelling_key_order_and_duplicate_keys() {
        let raw = r#"{"z":12345678901234567890123,"a":1.10,"n":0.12345678901234567890,"e":1E5,"dup":1,"dup":2}"#;
        assert_eq!(
            pretty(raw),
            "{\n  \"z\": 12345678901234567890123,\n  \"a\": 1.10,\n  \"n\": 0.12345678901234567890,\n  \"e\": 1E5,\n  \"dup\": 1,\n  \"dup\": 2\n}"
        );
    }

    #[test]
    fn leaves_string_contents_untouched() {
        let raw = r#"{"msg":"a, b: {c} [d] \"q\" \\ \u65e5 tab\t","k:ey":"  spaced  "}"#;
        assert_eq!(
            pretty(raw),
            "{\n  \"msg\": \"a, b: {c} [d] \\\"q\\\" \\\\ \\u65e5 tab\\t\",\n  \"k:ey\": \"  spaced  \"\n}"
        );
    }

    #[test]
    fn handles_existing_whitespace_and_top_level_scalars() {
        assert_eq!(
            pretty("{ \"a\" :\t1 ,\n \"b\" : [ 1 , 2 ] }"),
            "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2\n  ]\n}"
        );
        assert_eq!(pretty("42"), "42");
        assert_eq!(pretty("\"text\""), "\"text\"");
        assert_eq!(pretty("[]"), "[]");
    }

    #[test]
    fn stops_early_when_capped() {
        let raw = format!(r#"{{"msg":"{}","tail":1}}"#, "x".repeat(10_000));
        let (text, truncated) = pretty_print_raw_json(&raw, Some(200));
        assert!(truncated);
        assert!(text.chars().count() >= 200 && text.chars().count() < 210);
        assert!(text.starts_with("{\n  \"msg\": \"xxx"));

        let (full, truncated) = pretty_print_raw_json(r#"{"a":1}"#, Some(200));
        assert!(!truncated);
        assert_eq!(full, "{\n  \"a\": 1\n}");
    }
}
