//! Text shown in the fixed-height rows of the log list.

use gpui::{Pixels, px};

/// Longest text drawn in one list cell. Rows are a single line, so anything
/// longer is clipped anyway; the cap keeps text shaping cheap for huge values.
pub(super) const ROW_PREVIEW_MAX_CHARS: usize = 400;

const ELLIPSIS: char = '\u{2026}';

/// Reduce `text` to one short line for a list row: the first non-blank line,
/// capped at `max_chars` characters. A trailing ellipsis marks omitted text.
/// The full text stays available in the detail pane.
pub(super) fn single_line_preview(text: &str, max_chars: usize) -> String {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or("");
    let has_more_lines = lines.next().is_some();

    let mut out = String::with_capacity(first.len().min(max_chars * 3) + 3);
    let mut chars = first.chars();
    out.extend(chars.by_ref().take(max_chars));
    if has_more_lines || chars.next().is_some() {
        out.push(ELLIPSIS);
    }
    out
}

/// Width of the line-number column, wide enough for `#` plus every digit of the
/// largest line number so the number never wraps into neighbouring rows.
pub(super) fn line_number_column_width(max_line_number: usize) -> Pixels {
    const MIN_WIDTH: f32 = 38.0;
    const GLYPH_WIDTH: f32 = 7.5;
    let digits = max_line_number.max(1).ilog10() as usize + 1;
    px((GLYPH_WIDTH * (digits + 1) as f32 + 6.0).max(MIN_WIDTH))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_keeps_short_single_line_text_unchanged() {
        assert_eq!(single_line_preview("Order created", 400), "Order created");
        assert_eq!(single_line_preview("", 400), "");
        assert_eq!(
            single_line_preview("\u{65e5}\u{672c}\u{8a9e}", 3),
            "\u{65e5}\u{672c}\u{8a9e}"
        );
    }

    #[test]
    fn preview_shows_only_the_first_line_of_multi_line_text() {
        let stack = "panic at main.rs\n  at frame one\n  at frame two";
        assert_eq!(single_line_preview(stack, 400), "panic at main.rs\u{2026}");
        // Leading blank lines are skipped; CRLF is handled like LF.
        assert_eq!(
            single_line_preview("\n\r\n  first\r\nsecond", 400),
            "first\u{2026}"
        );
        // A trailing newline alone does not count as omitted text.
        assert_eq!(single_line_preview("only line\n", 400), "only line");
    }

    #[test]
    fn preview_caps_long_text_on_a_char_boundary() {
        let long = "\u{3042}".repeat(1_000);
        let preview = single_line_preview(&long, 400);
        assert_eq!(preview.chars().count(), 401);
        assert!(preview.ends_with('\u{2026}'));
        assert!(!preview.contains('\n'));
    }

    #[test]
    fn line_number_column_grows_with_the_digit_count() {
        assert_eq!(line_number_column_width(0), px(38.0));
        assert_eq!(line_number_column_width(999), px(38.0));
        assert!(line_number_column_width(120_000) > px(50.0));
        assert!(line_number_column_width(1_004_534) > line_number_column_width(120_000));
    }
}
