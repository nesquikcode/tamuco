//! Wrapped line layout of the text field: cursor index mapping, line ranges,
//! per-line rendering and the caret.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Bounds, ElementId, IntoElement, Pixels, Point, Rgba, SharedString,
    TextLayout, Window, div, prelude::*, px,
};

/// Maps a wrapped-layout byte index back to the character index the owning
/// view stores in its [`TextCursor`](crate::client::widgets::text_edit::TextCursor).
pub(super) fn wrapped_cursor_index(
    layout: &TextLayout,
    value: &str,
    position: Point<Pixels>,
) -> usize {
    let byte = match layout.index_for_position(position) {
        Ok(byte) | Err(byte) => byte,
    };
    byte_to_char(value, byte)
}

pub(super) fn char_to_byte(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(value.len())
}

fn byte_to_char(value: &str, byte: usize) -> usize {
    let mut byte = byte.min(value.len());
    while byte > 0 && !value.is_char_boundary(byte) {
        byte -= 1;
    }
    value[..byte].chars().count()
}

/// The value sliced into `(start, end)` character ranges, excluding the `\n`
/// separators. A trailing newline produces a final empty line.
pub(super) fn line_ranges(chars: &[char]) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, ch) in chars.iter().enumerate() {
        if *ch == '\n' {
            lines.push((start, index));
            start = index + 1;
        }
    }
    lines.push((start, chars.len()));
    lines
}

/// Renders one visual line with its share of the selection and the caret.
/// `caret_at` carries the caret position and its element id only when the
/// field is focused, so unfocused fields build no caret ids.
#[allow(clippy::too_many_arguments)]
pub(super) fn text_line(
    caret_color: Rgba,
    font_size: f32,
    masked: bool,
    text_color: Rgba,
    selection_color: Rgba,
    chars: &[char],
    line: (usize, usize),
    range: Range<usize>,
    caret_at: Option<(usize, ElementId)>,
) -> gpui::Div {
    let (start, end) = line;
    let sel_start = range.start.clamp(start, end);
    let sel_end = range.end.clamp(start, end);

    let mut row = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .h(px(font_size + 4.0))
        .min_w(px(0.0))
        .whitespace_nowrap();

    if sel_start > start {
        row = row.child(plain_segment(masked, &chars[start..sel_start], text_color));
    }
    if let Some((at, id)) = caret_at.as_ref()
        && *at == sel_start
    {
        row = row.child(caret(caret_color, font_size, id.clone()));
    }
    if sel_end > sel_start {
        row = row.child(
            plain_segment(masked, &chars[sel_start..sel_end], text_color)
                .rounded(px(2.0))
                .bg(selection_color),
        );
    }
    if sel_end > sel_start
        && let Some((at, id)) = caret_at.as_ref()
        && *at == sel_end
    {
        row = row.child(caret(caret_color, font_size, id.clone()));
    }
    if end > sel_end {
        row = row.child(plain_segment(masked, &chars[sel_end..end], text_color));
    }

    row
}

fn plain_segment(masked: bool, text: &[char], color: Rgba) -> gpui::Div {
    let shown: SharedString = if masked {
        "*".repeat(text.len()).into()
    } else {
        text.iter().collect::<String>().into()
    };
    div().whitespace_nowrap().text_color(color).child(shown)
}

pub(super) fn caret_id(prefix: &SharedString, line: usize) -> ElementId {
    ElementId::Name(format!("{prefix}-{line}").into())
}

/// Approximates the character index under `position` using the measured advance
/// of each glyph. Always returns an index inside the value.
pub(super) fn cursor_index(
    window: &mut Window,
    value: &str,
    masked: bool,
    font_size: f32,
    multiline: bool,
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
) -> usize {
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() || bounds.size.width <= px(0.0) {
        return 0;
    }

    let (start, end) = if multiline {
        let lines = line_ranges(&chars);
        let line_height = font_size + 4.0;
        let y = (f32::from(position.y) - f32::from(bounds.top())).max(0.0);
        let line_ix = ((y / line_height).floor() as usize).min(lines.len() - 1);
        lines[line_ix]
    } else {
        (0, chars.len())
    };

    let pointer = f32::from(position.x) - f32::from(bounds.left());
    if pointer <= 0.0 {
        return start;
    }

    let style = window.text_style();
    let font_id = window.text_system().resolve_font(&style.font());
    let system = window.text_system();
    let mut width = 0.0;
    for (index, ch) in chars[start..end].iter().enumerate() {
        let shown = if masked { '*' } else { *ch };
        let advance = system
            .advance(font_id, px(font_size), shown)
            .map(|size| f32::from(size.width))
            .unwrap_or(font_size * 0.6);
        if pointer < width + advance / 2.0 {
            return start + index;
        }
        width += advance;
        if pointer < width {
            return start + index + 1;
        }
    }
    end
}

pub(super) fn caret(color: Rgba, font_size: f32, id: ElementId) -> gpui::AnyElement {
    let caret = div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(font_size + 4.0))
        .ml(px(1.0))
        .bg(color);

    // Blinking schedules a repaint 12 times a second for as long as a field
    // is focused, which redraws the entire view (including the message list)
    // even when nothing else changed. That is far too expensive on Android, so
    // the caret there stays solid and frames are only produced on input.
    if cfg!(target_os = "android") {
        return caret.into_any_element();
    }

    caret
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1060))
                .repeat()
                .with_max_fps(12.0),
            |caret, delta| caret.opacity(if delta < 0.5 { 1.0 } else { 0.0 }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_to_byte_handles_multi_byte_text() {
        let value = "привет";
        assert_eq!(char_to_byte(value, 0), 0);
        assert_eq!(char_to_byte(value, 2), 4);
        assert_eq!(char_to_byte(value, value.chars().count()), value.len());
        // Past the end clamps to the byte length instead of panicking.
        assert_eq!(char_to_byte(value, 99), value.len());
    }

    #[test]
    fn byte_to_char_clamps_to_a_char_boundary() {
        let value = "абв";
        assert_eq!(byte_to_char(value, 0), 0);
        assert_eq!(byte_to_char(value, 2), 1);
        // The middle of a two-byte character rounds down to its start.
        assert_eq!(byte_to_char(value, 3), 1);
        assert_eq!(byte_to_char(value, value.len()), 3);
        assert_eq!(byte_to_char(value, 100), 3);
    }

    #[test]
    fn line_ranges_splits_on_newlines_and_keeps_the_trailing_empty_line() {
        let chars: Vec<char> = "ab\ncd".chars().collect();
        assert_eq!(line_ranges(&chars), vec![(0, 2), (3, 5)]);

        let chars: Vec<char> = "ab\n".chars().collect();
        assert_eq!(line_ranges(&chars), vec![(0, 2), (3, 3)]);

        let chars: Vec<char> = String::new().chars().collect();
        assert_eq!(line_ranges(&chars), vec![(0, 0)]);
    }
}
