//! Reusable text field.
//!
//! The field owns only presentation. It reports the character index under the
//! pointer through `on_activate` (left click), `on_drag` (selection drag) and
//! `on_context` (right click), while the owning view stores the editable
//! [`TextCursor`](crate::client::widgets::text_edit::TextCursor) and applies the
//! editing commands. A finger that pans after a long press extends the
//! selection through `on_drag` too: the field turns the gesture's move samples
//! into the same drag the view already handles for the mouse. Taps never toggle
//! the IME: a field that is already focused must not close the keyboard when it
//! is tapped again.
//!
//! Multi-line fields let the text system wrap the value to the field width
//! while hard line breaks (`\n`) start new paragraphs, so manual breaks
//! (Shift+Enter on desktop, IME Enter on Android) and automatic wrapping stay
//! visible, selectable and hit-testable.
//!
//! The builder lives in `field`, the custom multi-line element in `element` and
//! the wrapped-line layout, cursor mapping and caret helpers in `layout`.

mod element;
mod field;
mod layout;
mod scroll;

pub use field::{ContentTypes, TextField};
pub use scroll::TextScroll;
