//! Text shaping helpers and length limits for the log list and detail pane.
//!
//! Shaping text costs time proportional to its length on every frame, so huge
//! values would make scrolling and key presses slow (#43, #47). Both panes show
//! bounded text instead; copying always uses the complete entry.

use gpui::{Pixels, px};

/// Longest text drawn in one list cell. Rows are a single line, so anything
/// longer is clipped anyway; the cap keeps text shaping cheap for huge values.
pub const ROW_PREVIEW_MAX_CHARS: usize = 400;
/// Longest message or formatted payload drawn in the detail pane.
pub const DETAIL_TEXT_MAX_CHARS: usize = 20_000;
/// Longest structured field key or value drawn in the detail pane.
pub const FIELD_TEXT_MAX_CHARS: usize = 2_000;
/// Most structured fields listed in the detail pane.
pub const DETAIL_FIELDS_MAX: usize = 500;

const ELLIPSIS: char = '\u{2026}';

/// Reduce `text` to one short line for a list row: the first non-blank line,
/// capped at `max_chars` characters. A trailing ellipsis marks omitted text.
/// The full text stays available in the detail pane.
///
/// Only the shown part is scanned, so a huge value without any line break
/// costs the same as a short one on every frame.
pub fn single_line_preview(text: &str, max_chars: usize) -> String {
    let text = text.trim_start();
    let mut out = String::with_capacity(text.len().min(max_chars * 3) + 3);
    let mut rest = text.chars();
    let mut shown = 0usize;
    let omitted = loop {
        match rest.next() {
            None => break false,
            // `\r` alone also ends the line; text after the break counts as omitted
            // only if it is not blank.
            Some('\n' | '\r') => break !rest.as_str().trim_start().is_empty(),
            Some(_) if shown == max_chars => break true,
            Some(ch) => {
                out.push(ch);
                shown += 1;
            }
        }
    };
    out.truncate(out.trim_end().len());
    if omitted {
        out.push(ELLIPSIS);
    }
    out
}

/// Width of the line-number column, wide enough for `#` plus every digit of the
/// largest line number so the number never wraps into neighbouring rows.
pub fn line_number_column_width(max_line_number: usize) -> Pixels {
    const MIN_WIDTH: f32 = 38.0;
    const GLYPH_WIDTH: f32 = 7.5;
    let digits = max_line_number.max(1).ilog10() as usize + 1;
    px((GLYPH_WIDTH * (digits + 1) as f32 + 6.0).max(MIN_WIDTH))
}

/// Return `text` unchanged when it fits in `max_chars` characters, otherwise its
/// first `max_chars` characters followed by a note with the full length.
pub fn truncate_for_display(text: &str, max_chars: usize) -> String {
    // Every character is at least one byte, so short inputs skip the count.
    if text.len() <= max_chars {
        return text.to_string();
    }
    let Some((cut, _)) = text.char_indices().nth(max_chars) else {
        return text.to_string();
    };
    let total = max_chars + text[cut..].chars().count();
    format!("{}{}", &text[..cut], truncation_note(max_chars, total))
}

/// Note appended to text that was cut for display.
pub fn truncation_note(shown_chars: usize, total_chars: usize) -> String {
    format!("\n{ELLIPSIS} (showing the first {shown_chars} of {total_chars} characters)")
}

/// Note appended to a formatted payload that was cut for display. Formatting
/// adds line breaks and indentation, so the shown text is not a prefix of the
/// raw line; the note therefore states the size of the raw line itself.
pub fn payload_truncation_note(raw_line_chars: usize) -> String {
    format!(
        "\n{ELLIPSIS} (cut for display; the raw line has {raw_line_chars} characters)\nUse Copy Raw or Copy JSON for the complete line."
    )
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
        // A lone carriage return ends the line as well.
        assert_eq!(single_line_preview("first\rsecond", 400), "first\u{2026}");
        assert_eq!(single_line_preview("only line \r\n \n", 400), "only line");
    }

    #[test]
    fn preview_caps_long_text_on_a_char_boundary() {
        let long = "\u{3042}".repeat(1_000);
        let preview = single_line_preview(&long, 400);
        assert_eq!(preview.chars().count(), 401);
        assert!(preview.ends_with('\u{2026}'));
        assert!(!preview.contains('\n'));

        // Exactly at the limit: nothing omitted, no ellipsis.
        assert_eq!(single_line_preview("abcde", 5), "abcde");
        assert_eq!(single_line_preview("abcdef", 5), "abcde\u{2026}");
    }

    #[test]
    fn line_number_column_grows_with_the_digit_count() {
        assert_eq!(line_number_column_width(0), px(38.0));
        assert_eq!(line_number_column_width(999), px(38.0));
        assert!(line_number_column_width(120_000) > px(50.0));
        assert!(line_number_column_width(1_004_534) > line_number_column_width(120_000));
    }

    #[test]
    fn short_text_is_returned_unchanged() {
        assert_eq!(truncate_for_display("", 10), "");
        assert_eq!(truncate_for_display("hello", 5), "hello");
        // 4 characters but 12 bytes: still within the 5 character limit.
        assert_eq!(
            truncate_for_display("\u{65e5}\u{672c}\u{8a9e}\u{3067}", 5),
            "\u{65e5}\u{672c}\u{8a9e}\u{3067}"
        );
    }

    #[test]
    fn long_text_is_cut_on_a_char_boundary_with_a_note() {
        let text = "\u{3042}".repeat(30);
        let shown = truncate_for_display(&text, 10);
        assert!(shown.starts_with(&"\u{3042}".repeat(10)));
        assert!(shown.ends_with("(showing the first 10 of 30 characters)"));
        assert_eq!(shown.matches('\u{3042}').count(), 10);

        assert!(payload_truncation_note(18_000).contains("the raw line has 18000 characters"));

        let ascii = truncate_for_display(&"x".repeat(25_000), DETAIL_TEXT_MAX_CHARS);
        assert!(ascii.ends_with("(showing the first 20000 of 25000 characters)"));
    }
}
