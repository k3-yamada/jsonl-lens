//! Length limits for text drawn in the detail pane.
//!
//! Shaping text costs time proportional to its length on every frame, so a
//! single huge value would make each key press slow (#47). The pane shows a
//! bounded prefix instead; copying always uses the complete text.

/// Longest message or formatted payload drawn in the detail pane.
pub const DETAIL_TEXT_MAX_CHARS: usize = 20_000;
/// Longest structured field key or value drawn in the detail pane.
pub const FIELD_TEXT_MAX_CHARS: usize = 2_000;
/// Most structured fields listed in the detail pane.
pub const DETAIL_FIELDS_MAX: usize = 500;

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
    format!("\n\u{2026} (showing the first {shown_chars} of {total_chars} characters)")
}

/// Note appended to a formatted payload that was cut for display. Formatting
/// adds line breaks and indentation, so the shown text is not a prefix of the
/// raw line; the note therefore states the size of the raw line itself.
pub fn payload_truncation_note(raw_line_chars: usize) -> String {
    format!(
        "\n\u{2026} (cut for display; the raw line has {raw_line_chars} characters)\nUse Copy Raw or Copy JSON for the complete line."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
