//! Editable text state shared by the custom text fields.
//!
//! A [`TextCursor`] stores the caret and the selection anchor as character
//! indices (not bytes), so it survives multi-byte input. The helpers below
//! implement the editing commands the views route into: insertion, deletion,
//! selection and caret movement. Rendering and platform input live elsewhere.

use std::ops::Range;

/// Caret position and selection anchor, both counted in `chars()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextCursor {
    /// Caret position.
    pub cursor: usize,
    /// The other end of the selection. Equal to `cursor` when there is none.
    pub anchor: usize,
}

impl TextCursor {
    /// A collapsed caret at the end of `text`.
    pub fn at_end(text: &str) -> Self {
        let end = text.chars().count();
        Self {
            cursor: end,
            anchor: end,
        }
    }

    /// A collapsed caret at `index`.
    pub fn collapsed(index: usize) -> Self {
        Self {
            cursor: index,
            anchor: index,
        }
    }

    /// Keeps both ends inside `text` after the value changed externally.
    pub fn clamp(&mut self, text: &str) {
        let len = text.chars().count();
        self.cursor = self.cursor.min(len);
        self.anchor = self.anchor.min(len);
    }

    pub fn has_selection(&self) -> bool {
        self.cursor != self.anchor
    }

    /// Ordered selection range (start before end).
    pub fn range(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }
}

/// Upper bounds applied while typing. Either limit may be absent.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextLimit {
    pub max_bytes: Option<usize>,
    pub max_chars: Option<usize>,
}

impl TextLimit {
    pub fn bytes(max: usize) -> Self {
        Self {
            max_bytes: Some(max),
            max_chars: None,
        }
    }

    pub fn chars(max: usize) -> Self {
        Self {
            max_bytes: None,
            max_chars: Some(max),
        }
    }

    fn allows(&self, text: &str, ch: char) -> bool {
        if self
            .max_chars
            .is_some_and(|max| text.chars().count() >= max)
        {
            return false;
        }
        if self
            .max_bytes
            .is_some_and(|max| text.len() + ch.len_utf8() > max)
        {
            return false;
        }
        true
    }
}

/// Accepts any printable character.
pub fn any_char(ch: char) -> bool {
    !ch.is_control()
}

/// Message text: printable characters plus manual line breaks.
pub fn multiline_char(ch: char) -> bool {
    ch == '\n' || !ch.is_control()
}

/// Hostnames, IPv4/IPv6 literals and ports.
pub fn address_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | ':' | '-' | '_' | '[' | ']')
}

/// Usernames: ASCII letters, digits and the separators the protocol allows.
pub fn username_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')
}

/// Theme colors: hex digits with an optional leading `#`.
pub fn hex_char(ch: char) -> bool {
    ch.is_ascii_hexdigit() || ch == '#'
}

/// Byte offset of a character index; `text.len()` when past the end.
pub fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Whether `ch` belongs to a word for long-press selection. Unicode letters and
/// digits count (this includes Cyrillic and other non-Latin scripts), and the
/// underscore joins them as in identifiers.
fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Character range selected by a long press at `index`.
///
/// A press inside a word selects the whole word; a press on whitespace or
/// punctuation returns a collapsed range at the press point so the caller can
/// place the caret there instead. `index` may be at `text.chars().count()`, in
/// which case the word ending at the text is considered.
pub fn word_range(text: &str, index: usize) -> Range<usize> {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    if len == 0 {
        return 0..0;
    }
    let index = index.min(len);
    let probe = if index < len { index } else { index - 1 };
    if !is_word_char(chars[probe]) {
        return index..index;
    }
    let mut start = probe;
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = probe + 1;
    while end < len && is_word_char(chars[end]) {
        end += 1;
    }
    start..end
}

/// The selected slice, if any.
pub fn selected_text<'a>(text: &'a str, cursor: &TextCursor) -> Option<&'a str> {
    let range = cursor.range();
    if range.is_empty() {
        return None;
    }
    Some(&text[byte_index(text, range.start)..byte_index(text, range.end)])
}

/// Removes the selection. Returns whether anything was deleted.
pub fn delete_selection(text: &mut String, cursor: &mut TextCursor) -> bool {
    let range = cursor.range();
    if range.is_empty() {
        return false;
    }
    let start = byte_index(text, range.start);
    let end = byte_index(text, range.end);
    text.replace_range(start..end, "");
    *cursor = TextCursor::collapsed(range.start);
    true
}

/// Inserts `input` at the caret, replacing the selection. Characters rejected
/// by `accept` (or by the limit) are skipped.
pub fn insert(
    text: &mut String,
    cursor: &mut TextCursor,
    input: &str,
    accept: impl Fn(char) -> bool,
    limit: TextLimit,
) {
    delete_selection(text, cursor);
    for ch in input.chars() {
        if !accept(ch) || !limit.allows(text, ch) {
            continue;
        }
        let at = byte_index(text, cursor.cursor);
        text.insert(at, ch);
        cursor.cursor += 1;
        cursor.anchor = cursor.cursor;
    }
}

/// Deletes the selection or the character before the caret.
pub fn backspace(text: &mut String, cursor: &mut TextCursor) {
    if delete_selection(text, cursor) || cursor.cursor == 0 {
        return;
    }
    let end = byte_index(text, cursor.cursor);
    let start = byte_index(text, cursor.cursor - 1);
    text.replace_range(start..end, "");
    cursor.cursor -= 1;
    cursor.anchor = cursor.cursor;
}

/// Deletes the selection or the character after the caret.
pub fn delete_forward(text: &mut String, cursor: &mut TextCursor) {
    if delete_selection(text, cursor) {
        return;
    }
    let len = text.chars().count();
    if cursor.cursor >= len {
        return;
    }
    let start = byte_index(text, cursor.cursor);
    let end = byte_index(text, cursor.cursor + 1);
    text.replace_range(start..end, "");
}

/// Moves the caret by one character. With `extend` the anchor stays put.
pub fn move_horizontal(text: &str, cursor: &mut TextCursor, delta: isize, extend: bool) {
    let len = text.chars().count();
    if !extend && cursor.has_selection() {
        let range = cursor.range();
        let edge = if delta < 0 { range.start } else { range.end };
        *cursor = TextCursor::collapsed(edge);
        return;
    }
    let current = cursor.cursor.min(len);
    let next = if delta < 0 {
        current.saturating_sub(1)
    } else {
        (current + 1).min(len)
    };
    cursor.cursor = next;
    if !extend {
        cursor.anchor = next;
    }
}

/// Moves the caret by one word. With `extend` the anchor stays put.
pub fn move_word(text: &str, cursor: &mut TextCursor, direction: isize, extend: bool) {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    if !extend && cursor.has_selection() {
        let range = cursor.range();
        let edge = if direction < 0 {
            range.start
        } else {
            range.end
        };
        *cursor = TextCursor::collapsed(edge);
        return;
    }
    let mut index = cursor.cursor.min(len);
    if direction < 0 {
        while index > 0 && chars[index - 1].is_whitespace() {
            index -= 1;
        }
        while index > 0 && !chars[index - 1].is_whitespace() {
            index -= 1;
        }
    } else {
        while index < len && chars[index].is_whitespace() {
            index += 1;
        }
        while index < len && !chars[index].is_whitespace() {
            index += 1;
        }
    }
    cursor.cursor = index;
    if !extend {
        cursor.anchor = index;
    }
}

/// Deletes the word before (`direction < 0`) or after the caret.
pub fn delete_word(text: &mut String, cursor: &mut TextCursor, direction: isize) {
    if delete_selection(text, cursor) {
        return;
    }
    let original = cursor.cursor;
    let mut probe = TextCursor::collapsed(original);
    move_word(text, &mut probe, direction, false);
    cursor.anchor = original;
    cursor.cursor = probe.cursor;
    delete_selection(text, cursor);
}

/// Moves the caret to the start of the line.
pub fn move_home(cursor: &mut TextCursor, extend: bool) {
    cursor.cursor = 0;
    if !extend {
        cursor.anchor = 0;
    }
}

/// Moves the caret to the end of the line.
pub fn move_end(text: &str, cursor: &mut TextCursor, extend: bool) {
    let end = text.chars().count();
    cursor.cursor = end;
    if !extend {
        cursor.anchor = end;
    }
}

/// Selects the whole value.
pub fn select_all(text: &str, cursor: &mut TextCursor) {
    cursor.anchor = 0;
    cursor.cursor = text.chars().count();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor_at(cursor: usize) -> TextCursor {
        TextCursor::collapsed(cursor)
    }

    #[test]
    fn insertion_respects_the_caret_and_replaces_selection() {
        let mut text = "abcd".to_string();
        let mut cursor = cursor_at(2);
        insert(&mut text, &mut cursor, "XY", |_| true, TextLimit::default());
        assert_eq!(text, "abXYcd");
        assert_eq!(cursor, cursor_at(4));

        cursor.anchor = 1;
        cursor.cursor = 4;
        insert(&mut text, &mut cursor, "z", |_| true, TextLimit::default());
        assert_eq!(text, "azcd");
        assert_eq!(cursor, cursor_at(2));
    }

    #[test]
    fn insertion_filters_and_limits() {
        let mut text = String::new();
        let mut cursor = TextCursor::default();
        insert(
            &mut text,
            &mut cursor,
            "a1:b",
            |c| c != '1',
            TextLimit::chars(2),
        );
        assert_eq!(text, "a:");
        assert_eq!(cursor, cursor_at(2));
    }

    #[test]
    fn multiline_accepts_newlines_but_plain_text_does_not() {
        let mut text = String::new();
        let mut cursor = TextCursor::default();
        insert(
            &mut text,
            &mut cursor,
            "a\nb",
            multiline_char,
            TextLimit::default(),
        );
        assert_eq!(text, "a\nb");
        assert_eq!(cursor, cursor_at(3));

        let mut text = String::new();
        let mut cursor = TextCursor::default();
        insert(
            &mut text,
            &mut cursor,
            "a\nb",
            any_char,
            TextLimit::default(),
        );
        assert_eq!(text, "ab");
        assert_eq!(cursor, cursor_at(2));
    }

    #[test]
    fn backspace_removes_previous_character_and_selection() {
        let mut text = "aйb".to_string();
        let mut cursor = cursor_at(2);
        backspace(&mut text, &mut cursor);
        assert_eq!(text, "ab");
        assert_eq!(cursor, cursor_at(1));

        let mut text = "abcdef".to_string();
        let mut cursor = TextCursor {
            cursor: 4,
            anchor: 2,
        };
        backspace(&mut text, &mut cursor);
        assert_eq!(text, "abef");
        assert_eq!(cursor, cursor_at(2));
    }

    #[test]
    fn movement_collapses_selection_then_steps() {
        let mut cursor = TextCursor {
            cursor: 4,
            anchor: 2,
        };
        move_horizontal("abcdef", &mut cursor, -1, false);
        assert_eq!(cursor, cursor_at(2));
        move_horizontal("abcdef", &mut cursor, 1, false);
        assert_eq!(cursor, cursor_at(3));

        let mut cursor = TextCursor {
            cursor: 4,
            anchor: 2,
        };
        move_horizontal("abcdef", &mut cursor, 1, true);
        assert_eq!(
            cursor,
            TextCursor {
                cursor: 5,
                anchor: 2
            }
        );
    }

    #[test]
    fn word_movement_skips_separators() {
        let mut cursor = cursor_at(11);
        move_word("hello big world", &mut cursor, -1, false);
        assert_eq!(cursor, cursor_at(10));
        move_word("hello big world", &mut cursor, -1, false);
        assert_eq!(cursor, cursor_at(6));
        move_word("hello big world", &mut cursor, 1, false);
        assert_eq!(cursor, cursor_at(9));
    }

    #[test]
    fn selected_text_handles_multibyte_characters() {
        let cursor = TextCursor {
            cursor: 4,
            anchor: 1,
        };
        assert_eq!(selected_text("aйbcdef", &cursor), Some("йbc"));
    }

    #[test]
    fn long_press_selects_the_word_under_the_pointer() {
        let text = "hello big world";
        assert_eq!(word_range(text, 0), 0..5);
        assert_eq!(word_range(text, 4), 0..5);
        assert_eq!(word_range(text, 7), 6..9);
        assert_eq!(word_range(text, 14), 10..15);
        // A press after the last character still selects that word.
        assert_eq!(word_range(text, text.chars().count()), 10..15);
    }

    #[test]
    fn long_press_on_whitespace_or_punctuation_places_the_caret() {
        let text = "hello, world";
        assert_eq!(word_range(text, 5), 5..5);
        assert_eq!(word_range(text, 6), 6..6);
        assert_eq!(word_range("", 0), 0..0);
    }

    #[test]
    fn long_press_words_include_cyrillic_and_other_scripts() {
        let text = "привет, мир!";
        assert_eq!(word_range(text, 2), 0..6);
        assert_eq!(word_range(text, 7), 7..7);
        assert_eq!(word_range(text, 9), 8..11);
        // Multi-byte punctuation between letters of different scripts.
        let text = "a🚀b";
        assert_eq!(word_range(text, 0), 0..1);
        assert_eq!(word_range(text, 1), 1..1);
        assert_eq!(word_range(text, 2), 2..3);
    }
}
