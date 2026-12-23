use std::ops::Range;

use gpui::UTF16Selection;

/// UTF-8 text input buffer with cursor, selection, clipboard paste sanitization,
/// and UTF-16 <-> UTF-8 range conversion for GPUI's `EntityInputHandler` (IME).
#[derive(Debug, Default, Clone)]
pub struct SearchInputBuffer {
    text: String,
    selected_range: Range<usize>,
    marked_range: Option<Range<usize>>,
}

impl SearchInputBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn selected_range(&self) -> Range<usize> {
        self.selected_range.clone()
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked_range.clone()
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        let end = self.text.len();
        self.selected_range = end..end;
        self.marked_range = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.selected_range = 0..0;
        self.marked_range = None;
    }

    pub fn select_all(&mut self) {
        self.marked_range = None;
        self.selected_range = 0..self.text.len();
    }

    pub fn move_left(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if !extend_selection && !self.selected_range.is_empty() {
            let pos = self.selected_range.start;
            self.selected_range = pos..pos;
            return;
        }
        let cursor = self.selected_range.end;
        let prev = prev_char_boundary(&self.text, cursor);
        if extend_selection {
            let anchor = self.selected_range.start;
            self.selected_range = anchor.min(prev)..anchor.max(prev);
        } else {
            self.selected_range = prev..prev;
        }
    }

    pub fn move_right(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if !extend_selection && !self.selected_range.is_empty() {
            let pos = self.selected_range.end;
            self.selected_range = pos..pos;
            return;
        }
        let cursor = self.selected_range.end;
        let next = next_char_boundary(&self.text, cursor);
        if extend_selection {
            let anchor = self.selected_range.start;
            self.selected_range = anchor.min(next)..anchor.max(next);
        } else {
            self.selected_range = next..next;
        }
    }

    pub fn move_home(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if extend_selection {
            self.selected_range = 0..self.selected_range.end;
        } else {
            self.selected_range = 0..0;
        }
    }

    pub fn move_end(&mut self, extend_selection: bool) {
        self.marked_range = None;
        let end = self.text.len();
        if extend_selection {
            self.selected_range = self.selected_range.start..end;
        } else {
            self.selected_range = end..end;
        }
    }

    pub fn backspace(&mut self) -> bool {
        self.marked_range = None;
        if !self.selected_range.is_empty() {
            let start = self.selected_range.start;
            self.text.replace_range(self.selected_range.clone(), "");
            self.selected_range = start..start;
            return true;
        }
        let cursor = self.selected_range.start;
        if cursor == 0 {
            return false;
        }
        let prev = prev_char_boundary(&self.text, cursor);
        self.text.replace_range(prev..cursor, "");
        self.selected_range = prev..prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        self.marked_range = None;
        if !self.selected_range.is_empty() {
            let start = self.selected_range.start;
            self.text.replace_range(self.selected_range.clone(), "");
            self.selected_range = start..start;
            return true;
        }
        let cursor = self.selected_range.end;
        if cursor >= self.text.len() {
            return false;
        }
        let next = next_char_boundary(&self.text, cursor);
        self.text.replace_range(cursor..next, "");
        self.selected_range = cursor..cursor;
        true
    }

    /// Insert pasted text, collapsing newlines (`\r\n`, `\n`, `\r`) into spaces.
    pub fn paste_text(&mut self, raw: &str) {
        let sanitized = sanitize_single_line(raw);
        self.replace_utf16_range(None, &sanitized);
    }

    pub fn unmark(&mut self) {
        self.marked_range = None;
    }

    pub fn replace_utf16_range(&mut self, range_utf16: Option<Range<usize>>, new_text: &str) {
        let sanitized = sanitize_single_line(new_text);
        let range = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.text.replace_range(range.clone(), &sanitized);
        let new_cursor = range.start + sanitized.len();
        self.selected_range = new_cursor..new_cursor;
        self.marked_range = None;
    }

    pub fn replace_and_mark_utf16_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_utf16: Option<Range<usize>>,
    ) {
        let sanitized = sanitize_single_line(new_text);
        let range = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());

        self.text.replace_range(range.clone(), &sanitized);
        if sanitized.is_empty() {
            self.marked_range = None;
        } else {
            self.marked_range = Some(range.start..range.start + sanitized.len());
        }

        self.selected_range = match new_selected_utf16 {
            Some(rel_utf16) => {
                let rel_start = offset_from_utf16(&sanitized, rel_utf16.start);
                let rel_end = offset_from_utf16(&sanitized, rel_utf16.end);
                (range.start + rel_start)..(range.start + rel_end)
            }
            None => {
                let end = range.start + sanitized.len();
                end..end
            }
        };
    }

    pub fn utf16_selection(&self) -> UTF16Selection {
        UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: false,
        }
    }

    pub fn marked_utf16_range(&self) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    pub fn text_for_utf16_range(&self, range_utf16: Range<usize>) -> (String, Range<usize>) {
        let utf8_range = self.range_from_utf16(&range_utf16);
        let adjusted = self.range_to_utf16(&utf8_range);
        (self.text[utf8_range].to_string(), adjusted)
    }

    pub fn text_length_utf16(&self) -> usize {
        offset_to_utf16(&self.text, self.text.len())
    }

    pub fn set_selected_utf16_range(&mut self, range_utf16: Range<usize>) {
        self.selected_range = self.range_from_utf16(&range_utf16);
    }

    /// Split display text into `(before, highlighted_or_marked, after)` for rendering
    /// a visible cursor / IME composition segment.
    pub fn display_parts(&self) -> (String, Option<(String, bool)>, String) {
        if let Some(marked) = &self.marked_range
            && marked.start <= marked.end
            && marked.end <= self.text.len()
        {
            return (
                self.text[..marked.start].to_string(),
                Some((self.text[marked.clone()].to_string(), true)),
                self.text[marked.end..].to_string(),
            );
        }
        if !self.selected_range.is_empty() && self.selected_range.end <= self.text.len() {
            return (
                self.text[..self.selected_range.start].to_string(),
                Some((self.text[self.selected_range.clone()].to_string(), false)),
                self.text[self.selected_range.end..].to_string(),
            );
        }
        let cursor = self.selected_range.end.min(self.text.len());
        (
            self.text[..cursor].to_string(),
            None,
            self.text[cursor..].to_string(),
        )
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        let start = offset_from_utf16(&self.text, range_utf16.start);
        let end = offset_from_utf16(&self.text, range_utf16.end);
        start.min(end)..start.max(end)
    }

    fn range_to_utf16(&self, range_utf8: &Range<usize>) -> Range<usize> {
        let start = offset_to_utf16(&self.text, range_utf8.start);
        let end = offset_to_utf16(&self.text, range_utf8.end);
        start..end
    }
}

fn sanitize_single_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_cr = false;
    for ch in raw.chars() {
        match ch {
            '\r' => {
                out.push(' ');
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    out.push(' ');
                }
                prev_cr = false;
            }
            other => {
                out.push(other);
                prev_cr = false;
            }
        }
    }
    out
}

fn prev_char_boundary(s: &str, idx: usize) -> usize {
    let idx = idx.min(s.len());
    s[..idx]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn next_char_boundary(s: &str, idx: usize) -> usize {
    let idx = idx.min(s.len());
    if idx >= s.len() {
        return s.len();
    }
    s[idx..]
        .chars()
        .next()
        .map(|c| idx + c.len_utf8())
        .unwrap_or(s.len())
}

fn offset_to_utf16(s: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(s.len());
    s[..clamped].chars().map(char::len_utf16).sum()
}

fn offset_from_utf16(s: &str, utf16_offset: usize) -> usize {
    let mut utf16_count = 0;
    for (byte_idx, ch) in s.char_indices() {
        if utf16_count >= utf16_offset {
            return byte_idx;
        }
        utf16_count += ch.len_utf16();
    }
    s.len()
}

#[cfg(test)]
mod tests {
    use super::SearchInputBuffer;

    #[test]
    fn supports_middle_editing_cursor_movement_and_paste_sanitization() {
        let mut buf = SearchInputBuffer::new();
        buf.replace_utf16_range(None, "service:out");
        assert_eq!(buf.text(), "service:out");

        // Move left 3 chars ("out") and insert "check"
        buf.move_left(false);
        buf.move_left(false);
        buf.move_left(false);
        buf.replace_utf16_range(None, "check");
        assert_eq!(buf.text(), "service:checkout");

        // Delete next char ('o') then re-insert it
        assert!(buf.delete());
        assert_eq!(buf.text(), "service:checkut");
        buf.replace_utf16_range(None, "o");
        assert_eq!(buf.text(), "service:checkout");

        // Paste multiline text at end -> newlines become spaces
        buf.move_end(false);
        buf.paste_text(" status:504\r\nregion:ap");
        assert_eq!(buf.text(), "service:checkout status:504 region:ap");
    }

    #[test]
    fn supports_japanese_ime_composition_and_commit() {
        let mut buf = SearchInputBuffer::new();
        buf.replace_utf16_range(None, "msg:");

        // Start IME composition
        buf.replace_and_mark_utf16_range(None, "にほんご", None);
        assert_eq!(buf.text(), "msg:にほんご");
        assert_eq!(buf.marked_utf16_range(), Some(4..8));

        // Commit IME composition to kanji
        buf.replace_utf16_range(None, "日本語");
        assert_eq!(buf.text(), "msg:日本語");
        assert_eq!(buf.marked_utf16_range(), None);
        assert_eq!(buf.utf16_selection().range, 7..7);
    }
}
