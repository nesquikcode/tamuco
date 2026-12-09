//! Message text formatting: protocol ranges turned into canonical styled
//! spans, and back.
//!
//! The protocol carries [`TextFormatting`] runs whose `from`/`to` are byte
//! offsets into the message text. Overlapping runs compose (bold inside
//! italic), so rendering needs a flat, non-overlapping list of spans with the
//! combined attributes. This module is pure: it never touches the text system
//! or the window, which keeps the range rules unit-testable.

use std::ops::Range;

use crate::protocol::chat::{RGBAColor, SizedTo, TextFormatting};

/// Smallest and largest `Size` value the client accepts, in pixels. Larger
/// values would blow up a bubble; smaller ones are unreadable.
pub const MIN_TEXT_SIZE: u32 = 8;
pub const MAX_TEXT_SIZE: u32 = 72;

/// Straight RGBA bytes, as the protocol carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    /// Packs the colour into the `0xRRGGBBAA` word gpui's `rgba` helper takes.
    pub fn to_packed(self) -> u32 {
        u32::from(self.r) << 24
            | u32::from(self.g) << 16
            | u32::from(self.b) << 8
            | u32::from(self.a)
    }
}

impl From<&RGBAColor> for Rgba8 {
    fn from(color: &RGBAColor) -> Self {
        Self {
            r: color.r,
            g: color.g,
            b: color.b,
            a: color.a,
        }
    }
}

/// Visual attributes of one span.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attributes {
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    /// Requested font size in pixels, already clamped. Parsed and round-tripped
    /// but not painted yet; see the note on `TextRun` in the chat message
    /// renderer.
    pub size: Option<u16>,
    pub color: Option<Rgba8>,
}

impl Attributes {
    /// Layers `other` on top of these attributes: flags accumulate, a size or
    /// colour from a later run wins.
    fn compose(&mut self, other: &Attributes) {
        self.bold |= other.bold;
        self.italic |= other.italic;
        self.mono |= other.mono;
        if other.size.is_some() {
            self.size = other.size;
        }
        if other.color.is_some() {
            self.color = other.color;
        }
    }
}

/// One non-overlapping range of text with its combined attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub attrs: Attributes,
}

/// Parses `formatting` into canonical spans of `text`.
///
/// Every range is clamped to the text, snapped inwards to char boundaries and
/// dropped when it ends up empty or reversed. Overlapping runs compose, and
/// adjacent spans with equal attributes are merged.
pub fn parse(formatting: &[TextFormatting], text: &str) -> Vec<Span> {
    let layers = formatting
        .iter()
        .filter_map(|formatting| {
            let (from, to, attrs) = match formatting {
                TextFormatting::Size {
                    from,
                    to,
                    text_size,
                } => (
                    from,
                    to,
                    Attributes {
                        size: Some(clamp_text_size(*text_size)),
                        ..Attributes::default()
                    },
                ),
                TextFormatting::Bold {
                    from,
                    to,
                    bold_level,
                } => (
                    from,
                    to,
                    Attributes {
                        bold: *bold_level > 0,
                        ..Attributes::default()
                    },
                ),
                TextFormatting::Italic { from, to } => (
                    from,
                    to,
                    Attributes {
                        italic: true,
                        ..Attributes::default()
                    },
                ),
                TextFormatting::Mono { from, to } => (
                    from,
                    to,
                    Attributes {
                        mono: true,
                        ..Attributes::default()
                    },
                ),
                TextFormatting::Color { from, to, color } => (
                    from,
                    to,
                    Attributes {
                        color: Some(Rgba8::from(color)),
                        ..Attributes::default()
                    },
                ),
                // The protocol only ever appends variants, and an older client
                // must ignore the ones it does not understand yet.
                #[allow(unreachable_patterns)]
                _ => return None,
            };
            Some((clamped_range(from, to, text)?, attrs))
        })
        .collect::<Vec<_>>();

    let mut boundaries = layers
        .iter()
        .flat_map(|(range, _)| [range.start, range.end])
        .collect::<Vec<_>>();
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut spans = Vec::with_capacity(boundaries.len());
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start == end {
            continue;
        }
        let mut attrs = Attributes::default();
        for (range, layer) in &layers {
            if range.start <= start && end <= range.end {
                attrs.compose(layer);
            }
        }
        if attrs == Attributes::default() {
            continue;
        }
        push_span(
            &mut spans,
            Span {
                range: start..end,
                attrs,
            },
        );
    }
    spans
}

/// Parses `formatting` for the `text[slice]` that is actually rendered.
///
/// Chat rows trim their text before layout while the protocol ranges describe
/// the untrimmed message, so spans are clipped to the slice and rebased onto
/// it.
pub fn parse_slice(formatting: &[TextFormatting], text: &str, slice: Range<usize>) -> Vec<Span> {
    let mut spans = Vec::new();
    for span in parse(formatting, text) {
        let start = span.range.start.max(slice.start);
        let end = span.range.end.min(slice.end);
        if start >= end {
            continue;
        }
        push_span(
            &mut spans,
            Span {
                range: start - slice.start..end - slice.start,
                attrs: span.attrs,
            },
        );
    }
    spans
}

/// Converts canonical spans back into protocol runs, for the composer.
pub fn to_protocol(spans: &[Span]) -> Vec<TextFormatting> {
    let mut formatting = Vec::new();
    for span in spans {
        let from = SizedTo {
            value: span.range.start as u32,
        };
        let to = SizedTo {
            value: span.range.end as u32,
        };
        if let Some(text_size) = span.attrs.size {
            formatting.push(TextFormatting::Size {
                from: from.clone(),
                to: to.clone(),
                text_size: u32::from(text_size),
            });
        }
        if span.attrs.bold {
            formatting.push(TextFormatting::Bold {
                from: from.clone(),
                to: to.clone(),
                bold_level: 1,
            });
        }
        if span.attrs.italic {
            formatting.push(TextFormatting::Italic {
                from: from.clone(),
                to: to.clone(),
            });
        }
        if span.attrs.mono {
            formatting.push(TextFormatting::Mono {
                from: from.clone(),
                to: to.clone(),
            });
        }
        if let Some(color) = span.attrs.color {
            formatting.push(TextFormatting::Color {
                from: from.clone(),
                to: to.clone(),
                color: RGBAColor {
                    r: color.r,
                    g: color.g,
                    b: color.b,
                    a: color.a,
                },
            });
        }
    }
    formatting
}

/// One attribute the composer can toggle over a byte range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Bold,
    Italic,
    Mono,
    /// Removes every attribute from the range.
    Clear,
    Color(Rgba8),
}

impl Toggle {
    fn is_set(self, attrs: &Attributes) -> bool {
        match self {
            Toggle::Bold => attrs.bold,
            Toggle::Italic => attrs.italic,
            Toggle::Mono => attrs.mono,
            Toggle::Clear => false,
            Toggle::Color(color) => attrs.color == Some(color),
        }
    }

    fn apply(self, attrs: &mut Attributes, on: bool) {
        match self {
            Toggle::Bold => attrs.bold = on,
            Toggle::Italic => attrs.italic = on,
            Toggle::Mono => attrs.mono = on,
            Toggle::Clear => *attrs = Attributes::default(),
            Toggle::Color(color) => attrs.color = on.then_some(color),
        }
    }
}

/// Adds the toggled attribute to `range`, or removes it when every byte in the
/// range already has it. `Toggle::Clear` always removes.
pub fn toggle(spans: &[Span], range: Range<usize>, toggle: Toggle) -> Vec<Span> {
    if toggle == Toggle::Clear {
        return clear(spans, range);
    }
    if range.start >= range.end {
        return spans.to_vec();
    }
    let remove = covers(spans, &range, |attrs| toggle.is_set(attrs));
    rewrite(spans, range, |attrs| toggle.apply(attrs, !remove))
}

/// Removes every attribute from `range`, splitting the spans it crosses.
pub fn clear(spans: &[Span], range: Range<usize>) -> Vec<Span> {
    rewrite(spans, range, |attrs| *attrs = Attributes::default())
}

/// The colour shared by every byte of a non-empty range, if there is one.
pub fn color_of(spans: &[Span], range: Range<usize>) -> Option<Rgba8> {
    if range.start >= range.end {
        return None;
    }
    let mut color = None;
    let mut position = range.start;
    for span in spans {
        if span.range.end <= position {
            continue;
        }
        if span.range.start >= range.end {
            break;
        }
        if span.range.start > position {
            return None;
        }
        let span_color = span.attrs.color?;
        match color {
            Some(current) if current != span_color => return None,
            Some(_) => {}
            None => color = Some(span_color),
        }
        position = span.range.end.min(range.end);
        if position >= range.end {
            return color;
        }
    }
    None
}

/// Keeps the formatting aligned with `old_text` after it became `new_text`.
///
/// The changed middle is found from the common prefix and suffix on UTF-8 char
/// boundaries. An insertion extends the span it lands inside and the span ending
/// exactly at the insertion point (typing at the end keeps the current format),
/// while insertion at a span's start pushes it right. A replacement or deletion
/// clips spans crossing the edit and shifts the text after it.
pub fn transform_after_edit(spans: &[Span], old_text: &str, new_text: &str) -> Vec<Span> {
    if old_text == new_text {
        return spans.to_vec();
    }

    let prefix = common_prefix(old_text, new_text);
    let max_suffix = old_text.len().min(new_text.len()) - prefix;
    let suffix = common_suffix(&old_text[prefix..], &new_text[prefix..], max_suffix);
    let old_mid_start = prefix;
    let old_mid_end = old_text.len() - suffix;
    let new_mid_start = prefix;
    let new_mid_end = new_text.len() - suffix;

    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        let start = span.range.start.min(old_text.len());
        let end = span.range.end.min(old_text.len());
        if start >= end {
            continue;
        }

        let mapped = if old_mid_start == old_mid_end {
            // Pure insertion: shift spans after the caret and grow the span the
            // caret sits in or at the end of.
            let point = old_mid_start;
            let inserted = new_mid_end - new_mid_start;
            if point <= start {
                (start + inserted, end + inserted)
            } else if point <= end {
                (start, end + inserted)
            } else {
                (start, end)
            }
        } else {
            let delta = new_mid_end as isize - old_mid_end as isize;
            let map_start = if start <= old_mid_start {
                start
            } else if start >= old_mid_end {
                (start as isize + delta) as usize
            } else {
                new_mid_start
            };
            let map_end = if end <= old_mid_start {
                end
            } else if end >= old_mid_end {
                (end as isize + delta) as usize
            } else {
                new_mid_end
            };
            (map_start, map_end)
        };

        if mapped.0 < mapped.1 {
            push_span(
                &mut out,
                Span {
                    range: mapped.0..mapped.1,
                    attrs: span.attrs,
                },
            );
        }
    }
    out
}

/// Clips spans to `slice` and rebases them onto its start.
pub fn clip_to(spans: &[Span], slice: Range<usize>) -> Vec<Span> {
    let mut out = Vec::new();
    for span in spans {
        let start = span.range.start.max(slice.start);
        let end = span.range.end.min(slice.end);
        if start >= end {
            continue;
        }
        push_span(
            &mut out,
            Span {
                range: start - slice.start..end - slice.start,
                attrs: span.attrs,
            },
        );
    }
    out
}

/// Clips spans to `text.trim()` and rebases them, ready for `to_protocol`.
pub fn trimmed(spans: &[Span], text: &str) -> Vec<Span> {
    let start = text.len() - text.trim_start().len();
    let end = start + text.trim().len();
    clip_to(spans, start..end)
}

/// Whether every byte of `range` is covered by a span matching `predicate`.
fn covers(
    spans: &[Span],
    range: &Range<usize>,
    mut predicate: impl FnMut(&Attributes) -> bool,
) -> bool {
    if range.start >= range.end {
        return false;
    }
    let mut position = range.start;
    for span in spans {
        if span.range.end <= position {
            continue;
        }
        if span.range.start >= range.end {
            break;
        }
        if span.range.start > position {
            return false;
        }
        if !predicate(&span.attrs) {
            return false;
        }
        position = span.range.end.min(range.end);
        if position >= range.end {
            return true;
        }
    }
    false
}

/// Rewrites the uniform segments that overlap `range`, then merges the result.
fn rewrite(
    spans: &[Span],
    range: Range<usize>,
    mut edit: impl FnMut(&mut Attributes),
) -> Vec<Span> {
    if range.start >= range.end {
        return spans.to_vec();
    }
    let mut boundaries = vec![range.start, range.end];
    for span in spans {
        boundaries.push(span.range.start);
        boundaries.push(span.range.end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut out = Vec::with_capacity(boundaries.len());
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        let mut attrs = spans
            .iter()
            .find(|span| span.range.start <= start && end <= span.range.end)
            .map(|span| span.attrs)
            .unwrap_or_default();
        if range.start <= start && end <= range.end {
            edit(&mut attrs);
        }
        if attrs != Attributes::default() {
            push_span(
                &mut out,
                Span {
                    range: start..end,
                    attrs,
                },
            );
        }
    }
    out
}

fn common_prefix(a: &str, b: &str) -> usize {
    let mut len = 0;
    for (left, right) in a.chars().zip(b.chars()) {
        if left != right {
            break;
        }
        len += left.len_utf8();
    }
    len
}

fn common_suffix(a: &str, b: &str, max: usize) -> usize {
    let mut len = 0;
    for (left, right) in a.chars().rev().zip(b.chars().rev()) {
        if left != right || len + left.len_utf8() > max {
            break;
        }
        len += left.len_utf8();
    }
    len
}

/// Clamps a protocol span onto `text`, snapping every cut to a char boundary.
///
/// A range that only covers part of a multi-byte character is narrowed to the
/// characters it fully covers; one that covers none disappears.
fn clamped_range(from: &SizedTo, to: &SizedTo, text: &str) -> Option<Range<usize>> {
    let mut start = (from.value as usize).min(text.len());
    let mut end = (to.value as usize).min(text.len());
    if start >= end {
        return None;
    }
    while start < end && !text.is_char_boundary(start) {
        start += 1;
    }
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }
    (start < end).then_some(start..end)
}

fn clamp_text_size(size: u32) -> u16 {
    size.clamp(MIN_TEXT_SIZE, MAX_TEXT_SIZE) as u16
}

/// Appends `span`, merging it into the previous span when the attributes and
/// ranges are adjacent.
fn push_span(spans: &mut Vec<Span>, span: Span) {
    if let Some(last) = spans.last_mut()
        && last.attrs == span.attrs
        && last.range.end == span.range.start
    {
        last.range.end = span.range.end;
        return;
    }
    spans.push(span);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sized(value: u32) -> SizedTo {
        SizedTo { value }
    }

    fn bold(from: u32, to: u32) -> TextFormatting {
        TextFormatting::Bold {
            from: sized(from),
            to: sized(to),
            bold_level: 1,
        }
    }

    fn italic(from: u32, to: u32) -> TextFormatting {
        TextFormatting::Italic {
            from: sized(from),
            to: sized(to),
        }
    }

    fn mono(from: u32, to: u32) -> TextFormatting {
        TextFormatting::Mono {
            from: sized(from),
            to: sized(to),
        }
    }

    fn color(from: u32, to: u32) -> TextFormatting {
        TextFormatting::Color {
            from: sized(from),
            to: sized(to),
            color: RGBAColor {
                r: 0x12,
                g: 0x34,
                b: 0x56,
                a: 0xff,
            },
        }
    }

    fn size(from: u32, to: u32, text_size: u32) -> TextFormatting {
        TextFormatting::Size {
            from: sized(from),
            to: sized(to),
            text_size,
        }
    }

    #[test]
    fn overlapping_spans_compose() {
        let text = "0123456789abc";
        let spans = parse(&[bold(0, 10), italic(5, 15)], text);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].range, 0..5);
        assert!(spans[0].attrs.bold && !spans[0].attrs.italic);
        assert_eq!(spans[1].range, 5..10);
        assert!(spans[1].attrs.bold && spans[1].attrs.italic);
        assert_eq!(spans[2].range, 10..13);
        assert!(!spans[2].attrs.bold && spans[2].attrs.italic);
    }

    #[test]
    fn unsorted_spans_are_canonical() {
        let spans = parse(&[italic(5, 15), bold(0, 10), mono(0, 15)], "0123456789abc");
        assert_eq!(
            spans
                .iter()
                .map(|span| span.range.clone())
                .collect::<Vec<_>>(),
            [0..5, 5..10, 10..13]
        );
        assert!(spans.iter().all(|span| span.attrs.mono));
        // Adjacent spans with identical attributes merge into one.
        let merged = parse(&[bold(0, 5), bold(5, 10)], "0123456789");
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].range, 0..10);
    }

    #[test]
    fn out_of_range_and_mid_char_ranges_are_clamped() {
        let text = "привет";
        // Byte 1 is inside 'п' (0..2), so the start snaps forward to 2 and the
        // end snaps back to 2: nothing is left.
        assert!(parse(&[bold(1, 2)], text).is_empty());
        // A range far past the text clamps to its end.
        let spans = parse(&[bold(4, 10_000)], text);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 4..text.len());
        assert!(text.is_char_boundary(spans[0].range.start));
        assert!(text.is_char_boundary(spans[0].range.end));
        // Reversed ranges disappear instead of panicking.
        assert!(parse(&[bold(8, 2)], text).is_empty());
    }

    #[test]
    fn emoji_ranges_stay_on_char_boundaries() {
        let text = "привет 👋 мир";
        let emoji = text.find('👋').expect("emoji missing");
        let spans = parse(
            &[color(emoji as u32, (emoji + '👋'.len_utf8()) as u32)],
            text,
        );
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, emoji..emoji + '👋'.len_utf8());
        assert_eq!(&text[spans[0].range.clone()], "👋");
        assert_eq!(
            spans[0].attrs.color,
            Some(Rgba8::from(&RGBAColor {
                r: 0x12,
                g: 0x34,
                b: 0x56,
                a: 0xff,
            }))
        );
    }

    #[test]
    fn empty_formatting_has_no_spans() {
        assert!(parse(&[], "hello").is_empty());
        assert!(parse(&[], "").is_empty());
        assert!(parse(&[bold(0, 0)], "hello").is_empty());
    }

    #[test]
    fn round_trip_keeps_the_spans() {
        let text = "0123456789";
        let formatting = [
            bold(0, 5),
            italic(5, 10),
            mono(0, 10),
            color(2, 8),
            size(0, 3, 64),
        ];
        let spans = parse(&formatting, text);
        let reparsed = parse(&to_protocol(&spans), text);
        assert_eq!(spans, reparsed);
        // The round trip is stable, not order dependent.
        let reordered = [
            size(0, 3, 64),
            color(2, 8),
            mono(0, 10),
            italic(5, 10),
            bold(0, 5),
        ];
        assert_eq!(parse(&reordered, text), spans);
    }

    #[test]
    fn size_is_clamped() {
        let spans = parse(&[size(0, 5, 500)], "0123456789");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].attrs.size, Some(MAX_TEXT_SIZE as u16));
        let spans = parse(&[size(0, 5, 1)], "0123456789");
        assert_eq!(spans[0].attrs.size, Some(MIN_TEXT_SIZE as u16));
        let formatting = to_protocol(&parse(&[size(0, 5, 500)], "0123456789"));
        assert_eq!(formatting.len(), 1);
        match &formatting[0] {
            TextFormatting::Size { text_size, .. } => assert_eq!(*text_size, MAX_TEXT_SIZE),
            other => panic!("unexpected formatting: {other:?}"),
        }
    }

    #[test]
    fn parse_slice_rebases_trimmed_text() {
        let text = "  привет  ";
        let slice = 2..text.len() - 2;
        let spans = parse_slice(&[bold(4, 8)], text, slice.clone());
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, 2..6);
        assert_eq!(&text[slice.clone()][spans[0].range.clone()], "ри");
        // A span clipped by the slice edge keeps only the visible part.
        let spans = parse_slice(&[bold(0, 6)], text, slice);
        assert_eq!(spans[0].range, 0..4);
    }

    fn ranges(spans: &[Span]) -> Vec<Range<usize>> {
        spans.iter().map(|span| span.range.clone()).collect()
    }

    #[test]
    fn toggle_adds_then_removes_a_fully_formatted_range() {
        let on = toggle(&[], 1..4, Toggle::Bold);
        assert_eq!(ranges(&on), [1..4]);
        assert!(on[0].attrs.bold);
        assert!(toggle(&on, 1..4, Toggle::Bold).is_empty());

        // A partially formatted range gains the attribute everywhere.
        let partial = toggle(&on, 1..5, Toggle::Bold);
        assert_eq!(ranges(&partial), [1..5]);
        assert!(partial[0].attrs.bold);
    }

    #[test]
    fn toggle_colour_replaces_and_removes() {
        let red = Rgba8 {
            r: 0xff,
            g: 0x00,
            b: 0x00,
            a: 0xff,
        };
        let green = Rgba8 {
            r: 0x00,
            g: 0xff,
            b: 0x00,
            a: 0xff,
        };
        let mut spans = toggle(&[], 0..3, Toggle::Color(red));
        assert_eq!(colors(&spans), [(0..3, red)]);
        spans = toggle(&spans, 1..2, Toggle::Color(green));
        assert_eq!(colors(&spans), [(0..1, red), (1..2, green), (2..3, red)]);
        // Toggling the same colour off clears it instead of restoring a
        // previous layer; the neighbours stay separated by the plain gap.
        spans = toggle(&spans, 1..2, Toggle::Color(green));
        assert_eq!(colors(&spans), [(0..1, red), (2..3, red)]);
        // Clear drops every attribute in the range.
        assert!(clear(&spans, 0..3).is_empty());
    }

    fn colors(spans: &[Span]) -> Vec<(Range<usize>, Rgba8)> {
        spans
            .iter()
            .map(|span| (span.range.clone(), span.attrs.color.expect("coloured span")))
            .collect()
    }

    #[test]
    fn color_of_requires_a_uniform_selection() {
        let red = Rgba8 {
            r: 0xff,
            g: 0x00,
            b: 0x00,
            a: 0xff,
        };
        let green = Rgba8 {
            r: 0x00,
            g: 0xff,
            b: 0x00,
            a: 0xff,
        };
        let spans = toggle(
            &toggle(&[], 0..2, Toggle::Color(red)),
            2..4,
            Toggle::Color(green),
        );
        assert_eq!(color_of(&spans, 0..2), Some(red));
        assert_eq!(color_of(&spans, 2..4), Some(green));
        assert_eq!(color_of(&spans, 1..3), None);
        assert_eq!(color_of(&spans, 4..5), None);
        assert_eq!(color_of(&[], 0..1), None);
    }

    #[test]
    fn insert_inside_and_at_span_edges() {
        let text = "abcdef";
        let spans = parse(&[bold(2, 4)], text);
        // Inside: the span grows over the inserted byte.
        let inside = transform_after_edit(&spans, text, "abcXdef");
        assert_eq!(ranges(&inside), [2..5]);
        // Start: the inserted byte is not formatted, the span shifts right.
        let at_start = transform_after_edit(&spans, text, "abXcdef");
        assert_eq!(ranges(&at_start), [3..5]);
        // End: typing at the end keeps the format.
        let at_end = transform_after_edit(&spans, text, "abcdXef");
        assert_eq!(ranges(&at_end), [2..5]);
    }

    #[test]
    fn delete_across_a_span_keeps_the_leftovers() {
        let text = "abcdef";
        // Delete "de" from inside the bold "bcde".
        let spans = parse(&[bold(1, 5)], text);
        let after = transform_after_edit(&spans, text, "abcf");
        assert_eq!(ranges(&after), [1..3]);
        assert_eq!(&"abcf"[after[0].range.clone()], "bc");
        // Deleting all text drops every span.
        assert!(transform_after_edit(&spans, text, "").is_empty());
    }

    #[test]
    fn paste_over_a_selection_keeps_the_span() {
        let text = "abcdef";
        let spans = parse(&[bold(0, 6)], text);
        let after = transform_after_edit(&spans, text, "abXYef");
        assert_eq!(ranges(&after), [0..6]);
        assert!(after[0].attrs.bold);
    }

    #[test]
    fn newline_insertion_moves_the_spans() {
        let text = "abc";
        let spans = parse(&[bold(0, 3)], text);
        assert_eq!(ranges(&transform_after_edit(&spans, text, "abc\n")), [0..4]);
        assert_eq!(ranges(&transform_after_edit(&spans, text, "\nabc")), [1..4]);
    }

    #[test]
    fn multibyte_edits_stay_on_char_boundaries() {
        let text = "привет";
        let spans = parse(&[bold(4, 8)], text); // "ив"
        let inserted = transform_after_edit(&spans, text, "прXивет");
        assert_eq!(ranges(&inserted), [5..9]);
        assert!(
            inserted
                .iter()
                .all(|span| "прXивет".is_char_boundary(span.range.start)
                    && "прXивет".is_char_boundary(span.range.end))
        );

        let replaced = transform_after_edit(&spans, text, "пряет");
        assert_eq!(ranges(&replaced), [4..6]);
        assert_eq!(&"пряет"[replaced[0].range.clone()], "я");
    }

    #[test]
    fn edits_before_and_after_shift_or_keep_spans() {
        let text = "abcdef";
        let spans = parse(&[bold(3, 5)], text);
        assert_eq!(
            ranges(&transform_after_edit(&spans, text, "Xabcdef")),
            [4..6]
        );
        let spans = parse(&[bold(1, 3)], text);
        assert_eq!(
            ranges(&transform_after_edit(&spans, text, "abcdefX")),
            [1..3]
        );
    }

    #[test]
    fn equal_text_is_a_noop() {
        let spans = parse(&[bold(1, 3)], "abcdef");
        assert_eq!(transform_after_edit(&spans, "abcdef", "abcdef"), spans);
    }

    #[test]
    fn trimmed_rebases_spans_onto_trimmed_text() {
        let text = "  hello  ";
        let spans = parse(&[bold(2, 7), italic(0, 2)], text);
        let trimmed_spans = trimmed(&spans, text);
        assert_eq!(ranges(&trimmed_spans), [0..5]);
        assert!(trimmed_spans[0].attrs.bold);
        // Whitespace-only text yields no formatting.
        assert!(trimmed(&parse(&[bold(0, 2)], "  "), "  ").is_empty());
    }
}
