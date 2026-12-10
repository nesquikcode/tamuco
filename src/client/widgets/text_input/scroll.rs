//! Vertical scroll state for a multi-line field that can outgrow its box.
//!
//! [`TextField`](super::TextField) is rebuilt on every frame, so the offset
//! cannot live in the builder. The owning view keeps this handle and passes a
//! clone through `TextField::scroll`; the field reports the wheel and touch
//! deltas back into it and reads the clamped offset during paint.

use std::cell::Cell;
use std::rc::Rc;

/// Scroll state shared between the owning view and the per-frame field.
///
/// The element owns the geometry: every prepaint publishes the largest valid
/// offset for the current layout, which lets [`TextScroll::scroll_by`] clamp
/// without knowing the text metrics. While the state is *pinned* the content
/// follows its bottom as new lines are typed, so the caret stays visible.
#[derive(Debug)]
pub struct TextScroll {
    /// Pixels of content hidden above the viewport.
    offset: Cell<f32>,
    /// Largest valid offset for the last painted layout.
    max_offset: Cell<f32>,
    /// Byte length of the value that was painted last; an edit re-pins the
    /// content to its bottom.
    text_len: Cell<usize>,
    /// True while the bottom of the content stays visible as it grows.
    pinned: Cell<bool>,
}

impl TextScroll {
    /// Creates a handle that starts at the top and follows the bottom.
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            offset: Cell::new(0.0),
            max_offset: Cell::new(0.0),
            text_len: Cell::new(usize::MAX),
            pinned: Cell::new(true),
        })
    }

    /// Current offset in pixels.
    pub fn offset(&self) -> f32 {
        self.offset.get()
    }

    /// Whether the content is taller than the visible box.
    pub fn can_scroll(&self) -> bool {
        self.max_offset.get() > 0.5
    }

    /// Scrolls by `delta` pixels. Positive values reveal content further down.
    pub fn scroll_by(&self, delta: f32) {
        if !delta.is_finite() || delta == 0.0 {
            return;
        }
        let max_offset = self.max_offset.get();
        let offset = (self.offset.get() + delta).clamp(0.0, max_offset);
        self.offset.set(offset);
        // Reaching the bottom again re-enables following so the next typed
        // line stays visible.
        self.pinned.set(offset >= max_offset - 0.5);
    }

    /// Drops the offset and follows the bottom again; used when the draft is
    /// replaced or cleared.
    pub fn reset(&self) {
        self.offset.set(0.0);
        self.pinned.set(true);
    }

    /// Whether the content follows its bottom while it grows.
    pub(super) fn pinned(&self) -> bool {
        self.pinned.get()
    }

    /// Starts following the bottom again without moving the visible frame.
    pub(super) fn pin(&self) {
        self.pinned.set(true);
    }

    pub(super) fn set_offset(&self, offset: f32) {
        self.offset.set(offset);
    }

    pub(super) fn set_max_offset(&self, max_offset: f32) {
        self.max_offset.set(max_offset.max(0.0));
    }

    /// Marks the painted value length. Returns `true` when the value changed
    /// since the last prepaint, in which case the caller pins the bottom.
    pub(super) fn note_value_len(&self, len: usize) -> bool {
        if self.text_len.get() == len {
            return false;
        }
        self.text_len.set(len);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_clamps_to_the_published_range() {
        let scroll = TextScroll::new();
        scroll.set_max_offset(120.0);

        scroll.scroll_by(50.0);
        assert_eq!(scroll.offset(), 50.0);
        // Past the top or the bottom the offset sticks to the edge.
        scroll.scroll_by(500.0);
        assert_eq!(scroll.offset(), 120.0);
        scroll.scroll_by(-500.0);
        assert_eq!(scroll.offset(), 0.0);
        // Invalid deltas never corrupt the offset.
        scroll.scroll_by(f32::NAN);
        assert_eq!(scroll.offset(), 0.0);
    }

    #[test]
    fn reaching_the_bottom_follows_new_content_again() {
        let scroll = TextScroll::new();
        scroll.set_max_offset(100.0);
        assert!(scroll.pinned());

        // Leaving the bottom stops following until the user scrolls back.
        scroll.scroll_by(40.0);
        assert!(!scroll.pinned());
        scroll.scroll_by(80.0);
        assert!(scroll.pinned());
    }

    #[test]
    fn an_edit_and_a_reset_pin_the_bottom() {
        let scroll = TextScroll::new();
        assert!(scroll.note_value_len(0));
        assert!(!scroll.note_value_len(0));
        assert!(scroll.note_value_len(12));

        scroll.set_max_offset(64.0);
        scroll.scroll_by(32.0);
        assert!(!scroll.pinned());
        scroll.reset();
        assert!(scroll.pinned());
        assert_eq!(scroll.offset(), 0.0);
    }
}
