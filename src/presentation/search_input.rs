use std::ops::Range;

use gpui::UTF16Selection;

/// UTF-8 text input buffer with distinct anchor/cursor selection, clipboard paste
/// sanitization, and UTF-16 <-> UTF-8 range conversion for GPUI's `EntityInputHandler` (IME).
#[derive(Debug, Default, Clone)]
pub struct SearchInputBuffer {
    text: String,
    anchor: usize,
    cursor: usize,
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
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    pub fn is_selection_reversed(&self) -> bool {
        self.cursor < self.anchor
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked_range.clone()
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        let end = self.text.len();
        self.anchor = end;
        self.cursor = end;
        self.marked_range = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.anchor = 0;
        self.cursor = 0;
        self.marked_range = None;
    }

    pub fn select_all(&mut self) {
        self.marked_range = None;
        self.anchor = 0;
        self.cursor = self.text.len();
    }

    pub fn move_left(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if !extend_selection && self.anchor != self.cursor {
            let pos = self.anchor.min(self.cursor);
            self.anchor = pos;
            self.cursor = pos;
            return;
        }
        let prev = prev_char_boundary(&self.text, self.cursor);
        self.cursor = prev;
        if !extend_selection {
            self.anchor = prev;
        }
    }

    pub fn move_right(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if !extend_selection && self.anchor != self.cursor {
            let pos = self.anchor.max(self.cursor);
            self.anchor = pos;
            self.cursor = pos;
            return;
        }
        let next = next_char_boundary(&self.text, self.cursor);
        self.cursor = next;
        if !extend_selection {
            self.anchor = next;
        }
    }

    pub fn move_home(&mut self, extend_selection: bool) {
        self.marked_range = None;
        self.cursor = 0;
        if !extend_selection {
            self.anchor = 0;
        }
    }

    pub fn move_end(&mut self, extend_selection: bool) {
        self.marked_range = None;
        let end = self.text.len();
        self.cursor = end;
        if !extend_selection {
            self.anchor = end;
        }
    }

    pub fn backspace(&mut self) -> bool {
        self.marked_range = None;
        let selected = self.selected_range();
        if !selected.is_empty() {
            let start = selected.start;
            self.text.replace_range(selected, "");
            self.anchor = start;
            self.cursor = start;
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let prev = prev_char_boundary(&self.text, self.cursor);
        self.text.replace_range(prev..self.cursor, "");
        self.anchor = prev;
        self.cursor = prev;
        true
    }

    pub fn delete(&mut self) -> bool {
        self.marked_range = None;
        let selected = self.selected_range();
        if !selected.is_empty() {
            let start = selected.start;
            self.text.replace_range(selected, "");
            self.anchor = start;
            self.cursor = start;
            return true;
        }
        if self.cursor >= self.text.len() {
            return false;
        }
        let next = next_char_boundary(&self.text, self.cursor);
        self.text.replace_range(self.cursor..next, "");
        self.anchor = self.cursor;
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
            .unwrap_or_else(|| self.selected_range());

        self.text.replace_range(range.clone(), &sanitized);
        let new_cursor = range.start + sanitized.len();
        self.anchor = new_cursor;
        self.cursor = new_cursor;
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
            .unwrap_or_else(|| self.selected_range());

        self.text.replace_range(range.clone(), &sanitized);
        if sanitized.is_empty() {
            self.marked_range = None;
        } else {
            self.marked_range = Some(range.start..range.start + sanitized.len());
        }

        match new_selected_utf16 {
            Some(rel_utf16) => {
                let rel_start = offset_from_utf16(&sanitized, rel_utf16.start);
                let rel_end = offset_from_utf16(&sanitized, rel_utf16.end);
                self.anchor = range.start + rel_start;
                self.cursor = range.start + rel_end;
            }
            None => {
                let end = range.start + sanitized.len();
                self.anchor = end;
                self.cursor = end;
            }
        }
    }

    pub fn utf16_selection(&self) -> UTF16Selection {
        UTF16Selection {
            range: self.range_to_utf16(&self.selected_range()),
            reversed: self.is_selection_reversed(),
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
        let r = self.range_from_utf16(&range_utf16);
        self.anchor = r.start;
        self.cursor = r.end;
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
        let selected = self.selected_range();
        if !selected.is_empty() && selected.end <= self.text.len() {
            return (
                self.text[..selected.start].to_string(),
                Some((self.text[selected.clone()].to_string(), false)),
                self.text[selected.end..].to_string(),
            );
        }
        let cursor = self.cursor.min(self.text.len());
        (
            self.text[..cursor].to_string(),
            None,
            self.text[cursor..].to_string(),
        )
    }

    /// Like `display_parts`, but drops text from the left of the cursor when the
    /// input is wider than `max_width_units`, so the cursor (or the selection /
    /// IME composition) always stays visible in a fixed-width box (#49).
    /// A leading ellipsis marks the hidden text. Width is counted in half-width
    /// units: ASCII is 1, everything else 2.
    pub fn display_parts_within(
        &self,
        max_width_units: usize,
    ) -> (String, Option<(String, bool)>, String) {
        let (before, mid, after) = self.display_parts();
        let mid_width = mid.as_ref().map_or(0, |(text, _)| display_width(text));
        // One unit is reserved for the cursor bar or the ellipsis.
        let budget = max_width_units.saturating_sub(mid_width + 1);
        if display_width(&before) <= budget {
            return (before, mid, after);
        }

        let mut kept_width = 0usize;
        let mut start = before.len();
        for (idx, ch) in before.char_indices().rev() {
            let width = char_display_width(ch);
            if kept_width + width > budget.saturating_sub(1) {
                break;
            }
            kept_width += width;
            start = idx;
        }
        let mut visible = String::with_capacity(before.len() - start + 3);
        visible.push('\u{2026}');
        visible.push_str(&before[start..]);
        (visible, mid, after)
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

fn char_display_width(ch: char) -> usize {
    if ch.is_ascii() { 1 } else { 2 }
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_display_width).sum()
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
    let ch = s[idx..].chars().next().unwrap();
    idx + ch.len_utf8()
}

fn offset_to_utf16(s: &str, utf8_offset: usize) -> usize {
    let clamped = utf8_offset.min(s.len());
    s[..clamped].encode_utf16().count()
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
        buf.paste_text("order_id:123\r\nstatus:504\n");
        assert_eq!(buf.text(), "order_id:123 status:504 ");

        buf.move_home(false);
        buf.move_right(false);
        buf.move_right(false);
        buf.replace_utf16_range(None, "X");
        assert_eq!(buf.text(), "orXder_id:123 status:504 ");

        buf.move_left(false);
        assert!(buf.delete());
        assert_eq!(buf.text(), "order_id:123 status:504 ");

        buf.select_all();
        assert!(buf.backspace());
        assert_eq!(buf.text(), "");
    }

    #[test]
    fn supports_japanese_ime_composition_and_commit() {
        let mut buf = SearchInputBuffer::new();
        buf.replace_utf16_range(None, "msg:");

        // Start IME composition with preedit "えらー"
        buf.replace_and_mark_utf16_range(None, "えらー", None);
        assert_eq!(buf.text(), "msg:えらー");
        assert!(buf.marked_range().is_some());
        assert_eq!(buf.utf16_selection().range, 7..7);

        // Commit IME composition as "エラー"
        buf.replace_utf16_range(None, "エラー");
        assert_eq!(buf.text(), "msg:エラー");
        assert!(buf.marked_range().is_none());

        // Move left across multi-byte Japanese characters safely
        buf.move_left(false);
        buf.replace_utf16_range(None, "!");
        assert_eq!(buf.text(), "msg:エラ!ー");
    }

    #[test]
    fn shift_arrow_and_shift_home_preserve_anchor_and_reversed_direction() {
        let mut buf = SearchInputBuffer::new();
        buf.set_text("abcdef");

        // Shift+Left 3 times from the end selects the last 3 characters ("def")
        buf.move_left(true);
        assert_eq!(buf.selected_range(), 5..6);
        assert!(buf.utf16_selection().reversed);

        buf.move_left(true);
        assert_eq!(buf.selected_range(), 4..6);
        assert!(buf.utf16_selection().reversed);

        buf.move_left(true);
        assert_eq!(buf.selected_range(), 3..6);
        assert_eq!(&buf.text()[buf.selected_range()], "def");
        assert!(buf.utf16_selection().reversed);

        // Shift+Home then Shift+Right shrinks selection from the start by 1 character
        buf.set_text("abcdef");
        buf.move_home(true);
        assert_eq!(buf.selected_range(), 0..6);
        assert!(buf.utf16_selection().reversed);

        buf.move_right(true);
        assert_eq!(buf.selected_range(), 1..6);
        assert_eq!(&buf.text()[buf.selected_range()], "bcdef");
        assert!(buf.utf16_selection().reversed);
    }

    #[test]
    fn long_input_keeps_the_cursor_visible_in_a_fixed_width_box() {
        let mut buf = SearchInputBuffer::new();

        // Short input is shown unchanged.
        buf.set_text("level:error");
        assert_eq!(
            buf.display_parts_within(50),
            ("level:error".to_string(), None, String::new())
        );

        // Cursor at the end of a long query: the tail is shown after an ellipsis.
        let long = "service:api level:error message:short timestamp:2026 region:tokyo -debug END";
        buf.set_text(long);
        let (before, mid, after) = buf.display_parts_within(50);
        assert!(mid.is_none() && after.is_empty());
        assert!(before.starts_with('\u{2026}'));
        assert!(before.ends_with("-debug END"));
        assert!(before.chars().count() <= 49);
        assert!(long.ends_with(before.trim_start_matches('\u{2026}')));

        // Cursor moved back into the middle: text right before the cursor is shown.
        for _ in 0.." -debug END".len() {
            buf.move_left(false);
        }
        let (before, _, after) = buf.display_parts_within(50);
        assert!(before.ends_with("region:tokyo"));
        assert_eq!(after, " -debug END");

        // Cursor at the start: nothing is hidden on the left.
        buf.move_home(false);
        let (before, _, after) = buf.display_parts_within(50);
        assert_eq!(before, "");
        assert_eq!(after, long);

        // Full-width characters count double, and are cut on char boundaries.
        buf.set_text("\u{3042}".repeat(60));
        let (before, _, _) = buf.display_parts_within(50);
        assert!(before.starts_with('\u{2026}'));
        assert_eq!(before.chars().count(), 1 + 24);

        // A selection reaching the cursor stays visible together with its left context.
        buf.set_text(long);
        buf.move_left(true);
        buf.move_left(true);
        buf.move_left(true);
        let (before, mid, _) = buf.display_parts_within(50);
        assert_eq!(mid, Some(("END".to_string(), false)));
        assert!(before.ends_with("-debug "));
    }
}
