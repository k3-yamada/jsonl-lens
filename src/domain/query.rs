use crate::domain::{FieldMatch, LogEntry};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedQuery {
    tokens: Vec<QueryToken>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueryToken {
    negated: bool,
    matcher: QueryMatcher,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueryMatcher {
    FullText(String),
    Field {
        key: String,
        value: String,
        /// Full lowercased text for unquoted `key:value` tokens, used only when
        /// `matches_field_query` returns `FieldMatch::KeyAbsent` so values like
        /// `localhost:8080` match message text without slowing or loosening
        /// existing field filters (#53).
        fallback_full_text: Option<String>,
    },
}

impl ParsedQuery {
    pub fn parse(raw: &str) -> Self {
        let mut tokens = Vec::new();
        for piece in tokenize_query(raw) {
            if let Some(token) = parse_token(&piece) {
                tokens.push(token);
            }
        }
        Self { tokens }
    }

    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn matches(&self, entry: &LogEntry) -> bool {
        self.tokens.iter().all(|token| {
            let matched = match &token.matcher {
                QueryMatcher::FullText(needle) => entry.matches_full_text(needle),
                QueryMatcher::Field {
                    key,
                    value,
                    fallback_full_text,
                } => match entry.matches_field_query(key, value) {
                    FieldMatch::Matched => true,
                    FieldMatch::KeyPresent => false,
                    FieldMatch::KeyAbsent => fallback_full_text
                        .as_deref()
                        .is_some_and(|raw| entry.matches_full_text(raw)),
                },
            };
            if token.negated { !matched } else { matched }
        })
    }

    /// Check whether a non-negated field filter matching the exact key and value
    /// is already present in this parsed query.
    pub fn contains_positive_field_filter(&self, key: &str, value: &str) -> bool {
        let target_key = key.to_ascii_lowercase();
        let target_value = value.to_ascii_lowercase();
        self.tokens.iter().any(|token| {
            !token.negated
                && matches!(
                    &token.matcher,
                    QueryMatcher::Field { key: k, value: v, .. }
                        if k == &target_key && v == &target_value
                )
        })
    }
}

/// Format a `key:value` click-filter token, quoting and escaping `key` and/or
/// `value` when needed so `ParsedQuery::parse` round-trips cleanly.
pub fn format_field_filter_token(key: &str, value: &str) -> String {
    let key_needs_quotes = key.is_empty()
        || key.starts_with('-')
        || key.bytes().all(|b| b.is_ascii_digit())
        || key
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\\'));
    let formatted_key = if key_needs_quotes {
        quote_escaped(key)
    } else {
        key.to_string()
    };

    let value_needs_quotes = value.is_empty()
        || value.starts_with(':')
        || value.starts_with("//")
        || value
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\\'));
    let formatted_value = if value_needs_quotes {
        quote_escaped(value)
    } else {
        value.to_string()
    };

    format!("{formatted_key}:{formatted_value}")
}

fn quote_escaped(s: &str) -> String {
    let mut escaped = String::with_capacity(s.len() + 2);
    escaped.push('"');
    for ch in s.chars() {
        match ch {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            other => escaped.push(other),
        }
    }
    escaped.push('"');
    escaped
}

/// Close a trailing unclosed double quote so appended click-filter tokens are
/// parsed as separate conditions rather than absorbed into a quoted value.
/// Dangling empty quotes (e.g. `msg:"`) are stripped instead of closed to `""`
/// so they remain ignored as incomplete.
pub fn close_unclosed_quote(input: &str) -> String {
    let mut in_quotes = false;
    let mut escaped = false;
    let mut saw_char_in_quote = false;

    for ch in input.chars() {
        if in_quotes {
            if escaped {
                escaped = false;
                saw_char_in_quote = true;
            } else {
                match ch {
                    '\\' => {
                        escaped = true;
                        saw_char_in_quote = true;
                    }
                    '"' => {
                        in_quotes = false;
                        saw_char_in_quote = false;
                    }
                    _ => {
                        saw_char_in_quote = true;
                    }
                }
            }
        } else if ch == '"' {
            in_quotes = true;
            saw_char_in_quote = false;
        }
    }

    if !in_quotes {
        return input.trim().to_string();
    }

    let trimmed_start = input.trim_start();
    if !saw_char_in_quote {
        return trimmed_start
            .strip_suffix('"')
            .unwrap_or(trimmed_start)
            .trim_end()
            .to_string();
    }

    let mut result = String::with_capacity(trimmed_start.len() + 2);
    result.push_str(trimmed_start);
    if escaped {
        result.push('\\');
    }
    result.push('"');
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PieceAtom {
    Char(char, bool),
    EmptyQuote,
}

#[derive(Debug)]
struct RawPiece {
    /// Raw atoms before unquoting, tracking whether each character was inside quotes.
    atoms: Vec<PieceAtom>,
}

fn tokenize_query(input: &str) -> Vec<RawPiece> {
    let mut pieces = Vec::new();
    let mut current: Vec<PieceAtom> = Vec::new();
    let mut in_quotes = false;
    let mut saw_char_in_quote = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '\\' => {
                    saw_char_in_quote = true;
                    if let Some(next) = chars.next() {
                        current.push(PieceAtom::Char(next, true));
                    } else {
                        current.push(PieceAtom::Char('\\', true));
                    }
                }
                '"' => {
                    if !saw_char_in_quote {
                        current.push(PieceAtom::EmptyQuote);
                    }
                    in_quotes = false;
                    saw_char_in_quote = false;
                }
                other => {
                    saw_char_in_quote = true;
                    current.push(PieceAtom::Char(other, true));
                }
            }
        } else {
            match ch {
                '"' => {
                    in_quotes = true;
                    saw_char_in_quote = false;
                }
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        pieces.push(RawPiece {
                            atoms: std::mem::take(&mut current),
                        });
                    }
                }
                other => {
                    current.push(PieceAtom::Char(other, false));
                }
            }
        }
    }

    if !current.is_empty() {
        pieces.push(RawPiece { atoms: current });
    }

    pieces
}

fn extract_chars(slice: &[PieceAtom]) -> String {
    slice
        .iter()
        .filter_map(|atom| match *atom {
            PieceAtom::Char(c, _) => Some(c),
            PieceAtom::EmptyQuote => None,
        })
        .collect()
}

/// Whether an unquoted token that contains `:` is ordinary text rather than a
/// `key:value` filter, so that pasting such text finds it (#49):
/// - `core::fmt` (the value starts with another `:`)
/// - `http://x/y` (the value starts with `//`)
/// - `10:30`, `12:34:56` (the key is only digits)
///
/// Quoting any of the deciding characters keeps the field meaning, e.g.
/// `"200":5` or `url:"//cdn/x"`. `key=value` is always a field filter.
fn is_plain_text_with_separator(slice: &[PieceAtom], sep_idx: usize) -> bool {
    if !matches!(slice[sep_idx], PieceAtom::Char(':', false)) {
        return false;
    }
    let unquoted = |atom: Option<&PieceAtom>, wanted: char| matches!(atom, Some(PieceAtom::Char(c, false)) if *c == wanted);
    let value = &slice[sep_idx + 1..];
    if unquoted(value.first(), ':') {
        return true;
    }
    if unquoted(value.first(), '/') && unquoted(value.get(1), '/') {
        return true;
    }
    slice[..sep_idx]
        .iter()
        .all(|atom| matches!(atom, PieceAtom::Char(c, false) if c.is_ascii_digit()))
}

fn parse_token(piece: &RawPiece) -> Option<QueryToken> {
    let mut slice = piece.atoms.as_slice();
    if slice.is_empty() {
        return None;
    }

    // Leading unquoted `-` negates the token if followed by non-empty content.
    let negated = if slice.len() > 1 && matches!(slice[0], PieceAtom::Char('-', false)) {
        slice = &slice[1..];
        true
    } else {
        false
    };

    // Find the earliest unquoted `:` or `=`.
    let sep_idx = slice
        .iter()
        .position(|atom| matches!(atom, PieceAtom::Char(':' | '=', false)));

    if let Some(idx) = sep_idx
        && idx > 0
        && !is_plain_text_with_separator(slice, idx)
    {
        let key = extract_chars(&slice[..idx]);
        let value = extract_chars(&slice[idx + 1..]);
        let has_explicit_empty_value = slice[idx + 1..]
            .iter()
            .any(|atom| matches!(atom, PieceAtom::EmptyQuote));

        // Ignore incomplete bare `key:`, `key=`, `-key:`, or `key:"` while typing.
        if value.is_empty() && !has_explicit_empty_value {
            return None;
        }

        let all_unquoted = slice
            .iter()
            .all(|atom| matches!(atom, PieceAtom::Char(_, false)));
        let fallback_full_text = (matches!(slice[idx], PieceAtom::Char(':', false))
            && all_unquoted)
            .then(|| extract_chars(slice).to_ascii_lowercase());

        return Some(QueryToken {
            negated,
            matcher: QueryMatcher::Field {
                key: key.to_ascii_lowercase(),
                value: value.to_ascii_lowercase(),
                fallback_full_text,
            },
        });
    }

    let full = extract_chars(slice);
    if full.is_empty() {
        return None;
    }
    Some(QueryToken {
        negated,
        matcher: QueryMatcher::FullText(full.to_ascii_lowercase()),
    })
}

#[cfg(test)]
mod tests {
    use super::{ParsedQuery, close_unclosed_quote, format_field_filter_token};
    use crate::domain::parser::parse_line;

    #[test]
    fn parses_quoted_values_and_earliest_separator() {
        let hit = parse_line(
            1,
            r#"{"level":"ERROR","reason":"out of stock","url":"http://x/y","note":"say \"hi\""}"#,
        );
        let unrelated = parse_line(
            2,
            r#"{"level":"ERROR","reason":"out","x":"of","y":"stock","url":"https://other"}"#,
        );

        let token = format_field_filter_token("reason", "out of stock");
        assert_eq!(token, r#"reason:"out of stock""#);
        let q = ParsedQuery::parse(&token);
        assert!(q.matches(&hit));
        assert!(!q.matches(&unrelated));

        let url_q = ParsedQuery::parse("url=http://x/y");
        assert!(url_q.matches(&hit));
        assert!(!url_q.matches(&unrelated));

        let note_token = format_field_filter_token("note", r#"say "hi""#);
        let note_q = ParsedQuery::parse(&note_token);
        assert!(note_q.matches(&hit));
        assert!(!note_q.matches(&unrelated));

        let neg_q = ParsedQuery::parse(r#"-reason:"out of stock""#);
        assert!(!neg_q.matches(&hit));
        assert!(neg_q.matches(&unrelated));

        let full_phrase = ParsedQuery::parse(r#""out of stock""#);
        assert!(full_phrase.matches(&hit));
        assert!(!full_phrase.matches(&unrelated));
    }

    #[test]
    fn quotes_keys_with_special_characters_and_round_trips() {
        let entry = parse_line(
            1,
            r#"{"k8s:app":"web","user name":"alice","-flag":"on","a=b":"val"}"#,
        );

        for (key, val) in [
            ("k8s:app", "web"),
            ("user name", "alice"),
            ("a=b", "val"),
            ("-flag", "on"),
        ] {
            let token = format_field_filter_token(key, val);
            let parsed = ParsedQuery::parse(&token);
            assert!(
                parsed.matches(&entry),
                "expected token `{token}` to match entry"
            );
            assert!(parsed.contains_positive_field_filter(key, val));
        }

        assert_eq!(
            format_field_filter_token("k8s:app", "web"),
            r#""k8s:app":web"#
        );
        assert_eq!(
            format_field_filter_token("user name", "alice"),
            r#""user name":alice"#
        );
        assert_eq!(format_field_filter_token("a=b", "val"), r#""a=b":val"#);
        assert_eq!(format_field_filter_token("-flag", "on"), r#""-flag":on"#);
    }

    #[test]
    fn ignores_incomplete_field_queries_and_matches_explicit_empty_quotes() {
        for raw in ["service:", "service=", "-service:", r#"service:""#] {
            assert!(
                ParsedQuery::parse(raw).is_empty(),
                "expected `{raw}` to be ignored as incomplete"
            );
        }

        let empty_entry = parse_line(1, r#"{"level":"INFO","empty":"","msg":"ok"}"#);
        let nonempty_entry = parse_line(2, r#"{"level":"INFO","empty":"x","msg":"ok"}"#);

        let token = format_field_filter_token("empty", "");
        assert_eq!(token, r#"empty:"""#);
        let q = ParsedQuery::parse(&token);
        assert!(!q.is_empty());
        assert!(q.matches(&empty_entry));
        assert!(!q.matches(&nonempty_entry));
    }

    #[test]
    fn contains_positive_field_filter_compares_parsed_tokens() {
        assert!(!ParsedQuery::parse("status:504").contains_positive_field_filter("status", "50"));
        assert!(!ParsedQuery::parse("-region:ap").contains_positive_field_filter("region", "ap"));
        assert!(!ParsedQuery::parse("order_id:12").contains_positive_field_filter("id", "12"));

        assert!(ParsedQuery::parse("status=504").contains_positive_field_filter("status", "504"));
        assert!(
            ParsedQuery::parse(r#"reason:"out of stock""#)
                .contains_positive_field_filter("reason", "out of stock")
        );
        assert!(
            ParsedQuery::parse(r#""k8s:app":web"#).contains_positive_field_filter("k8s:app", "web")
        );
    }

    #[test]
    fn closes_unclosed_quotes_without_turning_empty_quote_into_literal_empty() {
        assert_eq!(close_unclosed_quote(r#"msg:"A"#), r#"msg:"A""#);
        assert_eq!(close_unclosed_quote(r#"msg:"A\"#), r#"msg:"A\\""#);
        assert_eq!(close_unclosed_quote(r#"msg:""#), "msg:");
        assert_eq!(close_unclosed_quote(r#"""#), "");
        assert_eq!(close_unclosed_quote(r#"msg:"A""#), r#"msg:"A""#);
        assert_eq!(close_unclosed_quote(r#"msg:"A" ""#), r#"msg:"A""#);
    }

    #[test]
    fn full_text_search_matches_unescaped_quotes_in_values_and_top_level_strings() {
        let with_quotes = parse_line(1, r#"{"level":"info","msg":"say \"hi\""}"#);
        let without_quotes = parse_line(2, r#"{"level":"info","msg":"say hi"}"#);
        let top_level_str = parse_line(3, r#""say \"hi\"""#);

        let q = ParsedQuery::parse(r#""say \"hi\"""#);
        assert!(q.matches(&with_quotes));
        assert!(!q.matches(&without_quotes));
        assert!(q.matches(&top_level_str));

        let neg = ParsedQuery::parse(r#"-"say \"hi\"""#);
        assert!(!neg.matches(&with_quotes));
        assert!(neg.matches(&without_quotes));
    }

    #[test]
    fn colon_text_that_is_not_a_field_filter_is_searched_as_plain_text() {
        let rust_path = parse_line(
            1,
            r#"{"level":"ERROR","msg":"core::fmt failed in std::io::Error"}"#,
        );
        let clock = parse_line(2, r#"{"level":"INFO","msg":"at 10:30 ok, done 12:34:56"}"#);
        let url = parse_line(
            3,
            r#"{"level":"INFO","msg":"see http://x/y","url":"http://x/y"}"#,
        );

        // Unquoted text containing `:` is found as written (#49).
        assert!(rust_path.matches_query("core::fmt"));
        assert!(rust_path.matches_query("std::io::Error"));
        assert!(!clock.matches_query("core::fmt"));
        assert!(clock.matches_query("10:30"));
        assert!(clock.matches_query("12:34:56"));
        assert!(!rust_path.matches_query("10:30"));
        assert!(url.matches_query("http://x/y"));
        assert!(!clock.matches_query("http://x/y"));

        // Negation still applies to the whole text.
        assert!(!rust_path.matches_query("-core::fmt"));
        assert!(clock.matches_query("-core::fmt"));

        // Field filters keep working, including `=` and values that contain `:`.
        assert!(rust_path.matches_query("level:error"));
        assert!(!clock.matches_query("level:error"));
        assert!(url.matches_query("url=http://x/y"));
        assert!(url.matches_query("url:http://x/y"));
        assert!(!clock.matches_query("url=http://x/y"));
        assert!(clock.matches_query("msg:10:30"));
    }

    #[test]
    fn click_filter_tokens_round_trip_for_digit_keys_and_colon_values() {
        let entry = parse_line(
            1,
            r#"{"level":"INFO","msg":"m","200":5,"scope":"::global","cdn":"//cdn.example/x"}"#,
        );
        let other = parse_line(
            2,
            r#"{"level":"INFO","msg":"200:5 ::global //cdn.example/x","200":6,"scope":"local","cdn":"none"}"#,
        );
        for (key, value) in [
            ("200", "5"),
            ("scope", "::global"),
            ("cdn", "//cdn.example/x"),
        ] {
            let token = format_field_filter_token(key, value);
            let query = ParsedQuery::parse(&token);
            assert!(query.contains_positive_field_filter(key, value), "{token}");
            assert!(query.matches(&entry), "{token}");
            assert!(!query.matches(&other), "{token}");
        }
        assert_eq!(format_field_filter_token("200", "5"), r#""200":5"#);
        assert_eq!(format_field_filter_token("status", "504"), "status:504");
    }

    #[test]
    fn unquoted_colon_falls_back_to_full_text_only_when_field_key_is_absent() {
        let host_in_msg = parse_line(
            1,
            r#"{"level":"ERROR","msg":"connect localhost:8080 refused"}"#,
        );
        let ipv4_in_msg = parse_line(2, r#"{"level":"INFO","msg":"listen 127.0.0.1:8080"}"#);
        let redis_in_msg = parse_line(3, r#"{"level":"WARN","msg":"dial redis:6379 timeout"}"#);
        let db_in_msg = parse_line(
            4,
            r#"{"level":"WARN","msg":"dial db.internal:5432 failed"}"#,
        );
        let caller_field = parse_line(
            5,
            r#"{"level":"ERROR","caller":"app/main.go:42","msg":"panic"}"#,
        );
        let unrelated = parse_line(6, r#"{"level":"INFO","msg":"healthy"}"#);
        let literal_field = parse_line(7, r#"{"level":"INFO","localhost":8080,"msg":"ok"}"#);
        let wrong_status = parse_line(8, r#"{"status":200,"msg":"saw status:504"}"#);
        let malformed_alias = parse_line(9, r#"level:error raw line"#);
        let service_in_msg = parse_line(10, r#"{"msg":"service:checkout"}"#);
        let ts_in_msg = parse_line(11, r#"{"msg":"ts:2026"}"#);
        let msg_in_other = parse_line(12, r#"{"msg":"bar","note":"msg:foo"}"#);

        // Unquoted host:port / file:line match message or field values when key is absent.
        for (query, hit) in [
            ("localhost:8080", &host_in_msg),
            ("127.0.0.1:8080", &ipv4_in_msg),
            ("redis:6379", &redis_in_msg),
            ("db.internal:5432", &db_in_msg),
            ("app/main.go:42", &caller_field),
        ] {
            assert!(hit.matches_query(query), "expected `{query}` to match");
            assert!(
                !unrelated.matches_query(query),
                "expected `{query}` not to match unrelated entry"
            );
        }

        // Negation applies to the fallback match too.
        assert!(!host_in_msg.matches_query("-localhost:8080"));
        assert!(unrelated.matches_query("-localhost:8080"));

        // Actual matching field still matches.
        assert!(literal_field.matches_query("localhost:8080"));

        // Present field key with a different value must NOT fall back to full-text.
        assert!(!wrong_status.matches_query("status:504"));
        assert!(wrong_status.matches_query("-status:504"));

        // Built-in normalized aliases must NOT fall back to full-text.
        assert!(!malformed_alias.matches_query("level:error"));
        assert!(!service_in_msg.matches_query("service:checkout"));
        assert!(!ts_in_msg.matches_query("ts:2026"));
        assert!(!msg_in_other.matches_query("msg:foo"));

        // Explicit `=` and quoted key/value stay strict field-only filters.
        assert!(!host_in_msg.matches_query("localhost=8080"));
        assert!(!host_in_msg.matches_query(r#""localhost":8080"#));
        assert!(!host_in_msg.matches_query(r#"localhost:"8080""#));
    }
}
