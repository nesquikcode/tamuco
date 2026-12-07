//! Custom multi-line element: renders the value through the text system and
//! paints its selection and caret with the same wrapped layout.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    Pixels, Point, Rgba, SharedString, StyledText, TextLayout, Window, fill, point, px, size,
};

use crate::client::widgets::text_edit::TextCursor;

use super::layout::char_to_byte;

/// Multi-line body rendered through the text system: soft wraps and hard line
/// breaks come from the same layout that the caret, selection and pointer
/// hit-testing use.
pub(super) struct WrappedTextField {
    pub(super) text: StyledText,
    pub(super) value: SharedString,
    pub(super) cursor: TextCursor,
    pub(super) focused: bool,
    pub(super) selection_color: Rgba,
    pub(super) caret_color: Rgba,
    /// Kept in sync during prepaint so the field's pointer handlers can map a
    /// click to a character with the exact layout that was painted.
    pub(super) layout_out: Rc<RefCell<Option<TextLayout>>>,
}

impl Element for WrappedTextField {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text
            .prepaint(id, inspector_id, bounds, request_layout, window, cx);
        *self.layout_out.borrow_mut() = Some(self.text.layout().clone());
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.text.layout().clone();
        paint_selection(
            &layout,
            &self.value,
            self.cursor.range(),
            self.selection_color,
            window,
        );
        self.text.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
        if self.focused {
            paint_caret(
                &layout,
                &self.value,
                self.cursor.cursor,
                self.caret_color,
                window,
            );
        }
    }
}

impl IntoElement for WrappedTextField {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Paints the selection highlight underneath the glyphs. Selection endpoints
/// are character indices; a selection that crosses a soft wrap or a hard line
/// break fills the rest of the row and the start of the following rows.
fn paint_selection(
    layout: &TextLayout,
    value: &str,
    range: Range<usize>,
    color: Rgba,
    window: &mut Window,
) {
    if range.start >= range.end {
        return;
    }
    let (Some(start), Some(end)) = (
        layout.position_for_index(char_to_byte(value, range.start)),
        layout.position_for_index(char_to_byte(value, range.end)),
    ) else {
        return;
    };

    let bounds = layout.bounds();
    let line_height = layout.line_height();
    if (f32::from(end.y) - f32::from(start.y)).abs() < 0.5 {
        paint_rect(window, start, end.x - start.x, line_height, color);
        return;
    }
    if f32::from(end.y) < f32::from(start.y) {
        return;
    }

    paint_rect(window, start, bounds.right() - start.x, line_height, color);
    let mut y = start.y + line_height;
    while f32::from(y) + 0.5 < f32::from(end.y) {
        paint_rect(
            window,
            point(bounds.left(), y),
            bounds.size.width,
            line_height,
            color,
        );
        y += line_height;
    }
    paint_rect(
        window,
        point(bounds.left(), end.y),
        end.x - bounds.left(),
        line_height,
        color,
    );
}

fn paint_caret(layout: &TextLayout, value: &str, cursor: usize, color: Rgba, window: &mut Window) {
    let Some(position) = layout.position_for_index(char_to_byte(value, cursor)) else {
        return;
    };
    paint_rect(window, position, px(1.0), layout.line_height(), color);
}

fn paint_rect(
    window: &mut Window,
    origin: Point<Pixels>,
    width: Pixels,
    height: Pixels,
    color: Rgba,
) {
    if width <= px(0.0) || height <= px(0.0) {
        return;
    }
    window.paint_quad(fill(Bounds::new(origin, size(width, height)), color));
}
