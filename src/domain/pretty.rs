//! Pretty-printing of a JSON line without re-serializing it.

const INDENT: &str = "  ";

/// Re-indent `raw` JSON using its original tokens, so number spelling
/// (`12345678901234567890123`, `1.10`), key order and duplicate keys are
/// preserved exactly (#48). The layout matches `serde_json::to_string_pretty`.
///
/// The only token change is inside strings: a `\uXXXX` escape of a printable
/// character is shown as that character (as `serde_json` does), so text from
/// producers that escape non-ASCII output stays readable. The result is still
/// valid JSON with the same value.
///
/// `max_chars` stops the output once it holds at least that many characters, so
/// the cost stays bounded for huge lines; the returned flag tells whether the
/// output was cut short. `raw` must be valid JSON.
pub fn pretty_print_raw_json(raw: &str, max_chars: Option<usize>) -> (String, bool) {
    let limit = max_chars.unwrap_or(usize::MAX);
    // Sized from what will actually be produced: a capped view of a huge line
    // must not reserve memory proportional to the whole line on every frame.
    let expected = raw.len().min(limit);
    let mut out = String::with_capacity(expected.saturating_add(expected / 4));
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
            if !escaped
                && ch == '\\'
                && let Some((decoded, rest)) = decode_printable_unicode_escape(chars.clone())
            {
                chars = rest;
                out.push(decoded);
                emitted += 1;
                continue;
            }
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

type JsonChars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// `chars` is positioned right after a backslash inside a string. If a
/// `uXXXX` escape (or a surrogate pair of two) follows and encodes a printable
/// character that needs no escaping, return it with the iterator advanced past
/// the escape. Control characters, `"` and `\` stay escaped.
fn decode_printable_unicode_escape(mut chars: JsonChars<'_>) -> Option<(char, JsonChars<'_>)> {
    fn hex4(chars: &mut JsonChars<'_>) -> Option<u32> {
        if chars.next()? != 'u' {
            return None;
        }
        let mut unit = 0u32;
        for _ in 0..4 {
            unit = unit * 16 + chars.next()?.to_digit(16)?;
        }
        Some(unit)
    }

    let first = hex4(&mut chars)?;
    let code_point = if (0xD800..0xDC00).contains(&first) {
        if chars.next()? != '\\' {
            return None;
        }
        let second = hex4(&mut chars)?;
        if !(0xDC00..0xE000).contains(&second) {
            return None;
        }
        0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
    } else {
        first
    };
    let decoded = char::from_u32(code_point)?;
    if decoded.is_control() || decoded == '"' || decoded == '\\' {
        return None;
    }
    Some((decoded, chars))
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
        let raw = r#"{"msg":"a, b: {c} [d] \"q\" \\ tab\t","k:ey":"  spaced  "}"#;
        assert_eq!(
            pretty(raw),
            "{\n  \"msg\": \"a, b: {c} [d] \\\"q\\\" \\\\ tab\\t\",\n  \"k:ey\": \"  spaced  \"\n}"
        );
    }

    #[test]
    fn shows_escaped_printable_characters_readably_and_keeps_the_value() {
        // Producers such as Python's default `json.dumps` escape all non-ASCII text.
        let raw = r#"{"message":"\u65e5\u672c\u8a9e \ud83d\ude00 caf\u00e9","key\u540d":1}"#;
        let shown = pretty(raw);
        assert_eq!(
            shown,
            "{\n  \"message\": \"\u{65e5}\u{672c}\u{8a9e} \u{1f600} caf\u{e9}\",\n  \"key\u{540d}\": 1\n}"
        );

        // Escapes that are needed for valid JSON, or are not a real escape, stay as written.
        let kept = r#"{"a":"\u0000 \u001b \u0022 \u005c \ud83d alone","b":"\\u65e5","c":"\u12"}"#;
        assert_eq!(
            pretty(kept),
            "{\n  \"a\": \"\\u0000 \\u001b \\u0022 \\u005c \\ud83d alone\",\n  \"b\": \"\\\\u65e5\",\n  \"c\": \"\\u12\"\n}"
        );

        // Both spellings are the same JSON value.
        for doc in [raw, r#"{"a":"\u0000 \u001b \u0022 \u005c","b":"\\u65e5"}"#] {
            let before: serde_json::Value = serde_json::from_str(doc).unwrap();
            let after: serde_json::Value = serde_json::from_str(&pretty(doc)).unwrap();
            assert_eq!(before, after);
        }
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
