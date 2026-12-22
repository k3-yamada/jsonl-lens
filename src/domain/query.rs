use crate::domain::LogEntry;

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
    Field { key: String, value: String },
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
                QueryMatcher::FullText(needle) => entry.search_haystack.contains(needle),
                QueryMatcher::Field { key, value } => entry.matches_field_query(key, value),
            };
            if token.negated { !matched } else { matched }
        })
    }
}

/// Format a `key:value` click-filter token, quoting and escaping `value`
/// whenever it is empty or contains whitespace, quotes, or backslashes.
pub fn format_field_filter_token(key: &str, value: &str) -> String {
    let needs_quotes = value.is_empty()
        || value
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\\');
    if needs_quotes {
        let mut escaped = String::with_capacity(value.len() + 2);
        escaped.push('"');
        for ch in value.chars() {
            match ch {
                '"' => escaped.push_str("\\\""),
                '\\' => escaped.push_str("\\\\"),
                other => escaped.push(other),
            }
        }
        escaped.push('"');
        format!("{key}:{escaped}")
    } else {
        format!("{key}:{value}")
    }
}

#[derive(Debug)]
struct RawPiece {
    /// Raw characters before unquoting, along with whether each character was inside quotes.
    chars: Vec<(char, bool)>,
}

fn tokenize_query(input: &str) -> Vec<RawPiece> {
    let mut pieces = Vec::new();
    let mut current: Vec<(char, bool)> = Vec::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push((next, true));
                    } else {
                        current.push(('\\', true));
                    }
                }
                '"' => {
                    in_quotes = false;
                }
                other => {
                    current.push((other, true));
                }
            }
        } else {
            match ch {
                '"' => {
                    in_quotes = true;
                }
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        pieces.push(RawPiece {
                            chars: std::mem::take(&mut current),
                        });
                    }
                }
                other => {
                    current.push((other, false));
                }
            }
        }
    }

    if !current.is_empty() {
        pieces.push(RawPiece { chars: current });
    }

    pieces
}

fn parse_token(piece: &RawPiece) -> Option<QueryToken> {
    let mut slice = piece.chars.as_slice();
    if slice.is_empty() {
        return None;
    }

    // Leading unquoted `-` negates the token if followed by non-empty content.
    let negated = if slice.len() > 1 && slice[0] == ('-', false) {
        slice = &slice[1..];
        true
    } else {
        false
    };

    // Find the earliest unquoted `:` or `=`.
    let sep_idx = slice
        .iter()
        .position(|&(ch, quoted)| !quoted && (ch == ':' || ch == '='));

    if let Some(idx) = sep_idx
        && idx > 0
    {
        let key: String = slice[..idx].iter().map(|(c, _)| *c).collect();
        let value: String = slice[idx + 1..].iter().map(|(c, _)| *c).collect();
        let key_lower = key.to_ascii_lowercase();
        let value_lower = value.to_ascii_lowercase();

        // Distinguish `key:""` (quoted empty value) from bare trailing `foo:`
        let had_quoted_value = slice[idx + 1..].iter().any(|(_, q)| *q);
        if !value_lower.is_empty() || had_quoted_value || idx + 1 == slice.len() {
            return Some(QueryToken {
                negated,
                matcher: QueryMatcher::Field {
                    key: key_lower,
                    value: value_lower,
                },
            });
        }
    }

    let full: String = slice.iter().map(|(c, _)| *c).collect();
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
    use super::{ParsedQuery, format_field_filter_token};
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
}
