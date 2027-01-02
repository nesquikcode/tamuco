//! Inputs and status controls: [`SettingRow`], [`Chip`], [`SegmentedControl`],
//! [`Switch`], [`Checkbox`], [`Slider`], [`Spinner`] and [`ProgressBar`].
//!
//! The interactive controls share one state ladder: rest on `surface_alt` (or
//! `accent` when selected), hover on `hover` / `accent_hover`, pressed on
//! `selected` / `accent_pressed`, and `on_accent` ink on accent fills.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, DispatchPhase, Div, ElementId, IntoElement, MouseButton,
    Rgba, SharedString, Stateful, Window, canvas, div, fill, point, prelude::*, px, relative, size,
};

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::theme::{Theme, mix};

use super::{KitStyle, LabelAlign, TRANSPARENT};

type ClickHandler = Rc<dyn Fn(&gpui::ClickEvent, &mut Window, &mut App)>;
type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;
type ChangeHandler = Rc<dyn Fn(f32, &mut Window, &mut App)>;
/// Called once when a slider drag finishes (release, cancel or pointer loss),
/// so the caller can persist the final value instead of saving on every move.
type CommitHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Title + optional subtitle on the left, a control element on the right.
/// The standard row for a single settings control.
pub struct SettingRow {
    kit: KitStyle,
    title: SharedString,
    subtitle: Option<SharedString>,
    trailing: Option<AnyElement>,
}

impl SettingRow {
    /// Creates a setting row with `title`.
    pub fn new(theme: &Theme, title: impl Into<SharedString>) -> Self {
        Self::with_kit(KitStyle::from_theme(theme), title)
    }

    /// Creates a setting row from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(kit: KitStyle, title: impl Into<SharedString>) -> Self {
        Self {
            kit,
            title: title.into(),
            subtitle: None,
            trailing: None,
        }
    }

    /// Adds a muted explanation under the title.
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Places a control on the right side of the row.
    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }
}

impl IntoElement for SettingRow {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            kit,
            title,
            subtitle,
            trailing,
        } = self;

        let mut text = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(kit.font_size))
                    .text_color(kit.text_primary)
                    .child(title),
            );
        if let Some(subtitle) = subtitle {
            text = text.child(
                div()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child(subtitle),
            );
        }

        let mut row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(kit.spacing))
            .child(text);
        if let Some(trailing) = trailing {
            row = row.child(trailing);
        }
        row.into_any_element()
    }
}

/// Selectable pill with an optional color swatch dot. Used for theme presets
/// and accent palettes.
pub struct Chip {
    id: ElementId,
    kit: KitStyle,
    label: SharedString,
    selected: bool,
    swatch: Option<Rgba>,
    fixed_width: Option<f32>,
    on_click: Option<ClickHandler>,
}

impl Chip {
    /// Creates an unselected chip.
    pub fn new(id: impl Into<ElementId>, theme: &Theme, label: impl Into<SharedString>) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme), label)
    }

    /// Creates an unselected chip from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(
        id: impl Into<ElementId>,
        kit: KitStyle,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            kit,
            label: label.into(),
            selected: false,
            swatch: None,
            fixed_width: None,
            on_click: None,
        }
    }

    /// Marks the chip as selected.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Shows a small color dot before the label.
    pub fn swatch(mut self, color: Rgba) -> Self {
        self.swatch = Some(color);
        self
    }

    /// Gives the chip a fixed pixel width that does not depend on its label;
    /// the content stays left-aligned and a too-long label is truncated.
    pub fn width(mut self, width: f32) -> Self {
        self.fixed_width = Some(width);
        self
    }

    /// Registers the click handler.
    pub fn on_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl IntoElement for Chip {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            label,
            selected,
            swatch,
            fixed_width,
            on_click,
        } = self;

        let (bg, fg, border) = if selected {
            (kit.accent, kit.on_accent, kit.accent)
        } else {
            (kit.surface_alt, kit.text_secondary, kit.border)
        };
        let hover_bg = if selected {
            kit.accent_hover
        } else {
            kit.hover
        };
        let active_bg = if selected {
            kit.accent_pressed
        } else {
            kit.selected
        };

        let mut chip: Stateful<Div> = div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(kit.small_spacing))
            .px(px(kit.spacing))
            .h(px((kit.control_height * 0.86).round().max(24.0)))
            .flex_shrink_0()
            .rounded(px(kit.control_radius))
            .bg(bg)
            .border_1()
            .border_color(border)
            .text_size(px(kit.small_font_size))
            .text_color(fg);

        if let Some(width) = fixed_width {
            chip = chip.w(px(width)).overflow_hidden();
        }

        chip = chip
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .active(move |style| style.bg(active_bg));
        if let Some(handler) = on_click {
            chip = chip.on_click(move |event, window, cx| handler(event, window, cx));
        }

        if let Some(swatch) = swatch {
            chip = chip.child(
                div()
                    .size(px(12.0))
                    .flex_shrink_0()
                    .rounded(px(6.0))
                    .bg(swatch)
                    .border_1()
                    .border_color(mix(swatch, kit.text_primary, 0.25)),
            );
        }
        if fixed_width.is_some() {
            chip = chip.child(div().flex_1().min_w(px(0.0)).truncate().child(label));
        } else {
            chip = chip.child(label);
        }
        chip.into_any_element()
    }
}

/// One-of-N selector drawn as a segmented row. `T` is the option value.
pub struct SegmentedControl<T: Copy + PartialEq + 'static> {
    name: SharedString,
    kit: KitStyle,
    options: Vec<(T, SharedString)>,
    selected: T,
    label_align: LabelAlign,
    /// Opt-in: continuous option index of the sliding selection highlight.
    selection_position: Option<f32>,
    on_select: Option<Rc<dyn Fn(T, &mut Window, &mut App)>>,
}

impl<T: Copy + PartialEq + 'static> SegmentedControl<T> {
    /// Creates a segmented control with `selected` as the current value.
    pub fn new(name: impl Into<SharedString>, theme: &Theme, selected: T) -> Self {
        Self::with_kit(name, KitStyle::from_theme(theme), selected)
    }

    /// Creates a segmented control from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(name: impl Into<SharedString>, kit: KitStyle, selected: T) -> Self {
        Self {
            name: name.into(),
            kit,
            options: Vec::new(),
            selected,
            label_align: LabelAlign::Center,
            selection_position: None,
            on_select: None,
        }
    }

    /// Adds one option. Order matches display order.
    pub fn option(mut self, value: T, label: impl Into<SharedString>) -> Self {
        self.options.push((value, label.into()));
        self
    }

    /// Marks the selected value.
    pub fn selected(mut self, selected: T) -> Self {
        self.selected = selected;
        self
    }

    /// Label alignment inside each segment; `Start` left-aligns the labels
    /// with symmetric horizontal padding, `Center` is the kit default.
    pub fn label_align(mut self, align: LabelAlign) -> Self {
        self.label_align = align;
        self
    }

    /// Opt-in animated selection: draws the highlight as one pill that slides
    /// to a continuous option position (`0.0` = first option, `options - 1` =
    /// last), so a caller that tweens the position gets a glide instead of a
    /// jump. Without it the default instant per-segment highlight is kept.
    pub fn selection_position(mut self, position: f32) -> Self {
        self.selection_position = Some(position);
        self
    }

    /// Registers the selection callback; `value` is the clicked option.
    pub fn on_select<F>(mut self, handler: F) -> Self
    where
        F: Fn(T, &mut Window, &mut App) + 'static,
    {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl<T: Copy + PartialEq + 'static> IntoElement for SegmentedControl<T> {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            name,
            kit,
            options,
            selected,
            label_align,
            selection_position,
            on_select,
        } = self;

        let height = (kit.control_height - 6.0).max(20.0);
        let segment_radius = (kit.control_radius - 2.0).max(0.0);
        let mut row = div()
            .flex()
            .w_full()
            .p(px(2.0))
            .rounded(px(kit.control_radius))
            .bg(kit.surface_alt)
            .border_1()
            .border_color(kit.border);

        // Animated selection: one highlight pill behind the labels that can
        // sit at a fractional index between options. Segments have no gap so
        // the pill's fractional geometry matches the flex cells exactly.
        if let Some(position) = selection_position {
            let (left, width) = segment_indicator(position, options.len());
            let inner = div().relative().flex().w_full().h(px(height)).child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(relative(left))
                    .w(relative(width))
                    .rounded(px(segment_radius))
                    .bg(kit.accent),
            );
            let clamped = if options.is_empty() {
                0.0
            } else {
                position.clamp(0.0, options.len() as f32 - 1.0)
            };
            let mut cells = inner;
            for (index, (value, label)) in options.into_iter().enumerate() {
                let is_selected = value == selected;
                let weight = (1.0 - (clamped - index as f32).abs()).clamp(0.0, 1.0);
                let fg = mix(kit.text_secondary, kit.on_accent, weight);
                let mut segment = div()
                    .id(ElementId::named_usize(name.clone(), index))
                    .flex()
                    .flex_1()
                    .items_center()
                    .h(px(height))
                    .text_size(px(kit.small_font_size))
                    .text_color(fg)
                    .cursor_pointer();
                if !is_selected {
                    segment = segment
                        .hover(move |style| style.bg(kit.hover))
                        .active(move |style| style.bg(kit.selected));
                }
                segment = match label_align {
                    LabelAlign::Center => segment.justify_center().child(label),
                    LabelAlign::Start => segment
                        .justify_start()
                        .px(px(kit.small_spacing))
                        .child(div().flex_1().min_w(px(0.0)).truncate().child(label)),
                };
                if let Some(handler) = &on_select {
                    let handler = Rc::clone(handler);
                    segment = segment.on_click(move |_, window, cx| handler(value, window, cx));
                }
                cells = cells.child(segment);
            }
            row = row.child(cells);
            return row.into_any_element();
        }

        row = row.gap(px(2.0));
        for (index, (value, label)) in options.into_iter().enumerate() {
            let is_selected = value == selected;
            let (bg, fg, hover_bg, active_bg) = if is_selected {
                (
                    kit.accent,
                    kit.on_accent,
                    kit.accent_hover,
                    kit.accent_pressed,
                )
            } else {
                (TRANSPARENT, kit.text_secondary, kit.hover, kit.selected)
            };
            let mut segment = div()
                .id(ElementId::named_usize(name.clone(), index))
                .flex()
                .flex_1()
                .items_center()
                .h(px(height))
                .rounded(px(segment_radius))
                .bg(bg)
                .text_size(px(kit.small_font_size))
                .text_color(fg)
                .cursor_pointer()
                .hover(move |style| style.bg(hover_bg))
                .active(move |style| style.bg(active_bg));
            segment = match label_align {
                LabelAlign::Center => segment.justify_center().child(label),
                LabelAlign::Start => segment
                    .justify_start()
                    .px(px(kit.small_spacing))
                    .child(div().flex_1().min_w(px(0.0)).truncate().child(label)),
            };
            if let Some(handler) = &on_select {
                let handler = Rc::clone(handler);
                segment = segment.on_click(move |_, window, cx| handler(value, window, cx));
            }
            row = row.child(segment);
        }
        row.into_any_element()
    }
}

/// Horizontal geometry of the sliding selection pill: `(left_fraction,
/// width_fraction)` of the option row for a continuous option position.
/// `0.0` puts the pill on the first option, `option_count - 1` on the last;
/// out-of-range positions clamp so the pill never leaves the row.
fn segment_indicator(position: f32, option_count: usize) -> (f32, f32) {
    if option_count == 0 {
        return (0.0, 1.0);
    }
    let last = (option_count - 1) as f32;
    let position = position.clamp(0.0, last);
    let width = 1.0 / option_count as f32;
    (position * width, width)
}

/// Duration and curve for switch/checkbox on/off transitions.
const TOGGLE_SPEC: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(150), Easing::EaseOutCubic);
/// Toggles that have not been rendered for this long are dropped from the
/// animation map (closed panels, unmounted pages).
const TOGGLE_STALE_AFTER: Duration = Duration::from_secs(2);

const SWITCH_WIDTH: f32 = 38.0;
const SWITCH_HEIGHT: f32 = 22.0;
const SWITCH_PADDING: f32 = 2.0;
const SWITCH_KNOB: f32 = 18.0;

struct ToggleAnim {
    tween: Tween,
    seen: Instant,
}

thread_local! {
    /// On/off tweens of switches and checkboxes keyed by their element id.
    /// Kit widgets are rebuilt from scratch every frame, so the animation
    /// state outlives the builder here and is keyed by the stable id callers
    /// already pass in (`ElementId`).
    static TOGGLE_ANIMS: RefCell<HashMap<ElementId, ToggleAnim>> =
        RefCell::new(HashMap::new());
}

/// Advances the on/off tween of one toggle and returns its current fraction
/// (`0` off, `1` on). A toggle seen for the first time starts settled at its
/// state; a state change retargets from the value on screen.
fn toggle_fraction(id: &ElementId, checked: bool, now: Instant) -> f32 {
    let target = if checked { 1.0 } else { 0.0 };
    TOGGLE_ANIMS.with(|anims| {
        let mut anims = anims.borrow_mut();
        let anim = anims.entry(id.clone()).or_insert_with(|| ToggleAnim {
            tween: Tween::new(target),
            seen: now,
        });
        if (anim.tween.target() - target).abs() > f32::EPSILON {
            anim.tween.animate_to_with(target, now, TOGGLE_SPEC);
        }
        anim.seen = now;
        anim.tween.value(now).clamp(0.0, 1.0)
    })
}

/// True while any switch or checkbox tween is still running. The root view
/// calls this from `is_animating` so render keeps requesting frames; stale
/// entries of unmounted toggles are pruned on the way.
pub fn toggles_animating(now: Instant) -> bool {
    TOGGLE_ANIMS.with(|anims| {
        let mut anims = anims.borrow_mut();
        anims.retain(|_, anim| now.saturating_duration_since(anim.seen) < TOGGLE_STALE_AFTER);
        anims.values().any(|anim| anim.tween.is_animating(now))
    })
}

/// Horizontal offset of the switch knob inside its track at `fraction`
/// (`0` = off at the left edge, `1` = on at the right edge).
fn switch_knob_offset(fraction: f32) -> f32 {
    let travel = (SWITCH_WIDTH - 2.0 * SWITCH_PADDING - SWITCH_KNOB).max(0.0);
    fraction.clamp(0.0, 1.0) * travel
}

/// Boolean toggle switch (used by the chat info notification rows).
pub struct Switch {
    id: ElementId,
    kit: KitStyle,
    checked: bool,
    disabled: bool,
    on_toggle: Option<ToggleHandler>,
}

impl Switch {
    /// Creates a switch in the `checked` state.
    pub fn new(id: impl Into<ElementId>, theme: &Theme, checked: bool) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme), checked)
    }

    /// Creates a switch from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(id: impl Into<ElementId>, kit: KitStyle, checked: bool) -> Self {
        Self {
            id: id.into(),
            kit,
            checked,
            disabled: false,
            on_toggle: None,
        }
    }

    /// Disables toggling and paints muted.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Registers the toggle callback with the new boolean value.
    pub fn on_toggle<F>(mut self, handler: F) -> Self
    where
        F: Fn(bool, &mut Window, &mut App) + 'static,
    {
        self.on_toggle = Some(Rc::new(handler));
        self
    }
}

impl IntoElement for Switch {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            checked,
            disabled,
            on_toggle,
        } = self;

        let now = Instant::now();
        let fraction = toggle_fraction(&id, checked, now);
        let track_bg = if disabled {
            kit.surface_alt
        } else {
            mix(kit.border, kit.accent, fraction)
        };
        let knob_bg = if disabled {
            kit.text_muted
        } else {
            mix(kit.text_secondary, kit.on_accent, fraction)
        };
        let hover_bg = mix(kit.hover, kit.accent_hover, fraction);

        // The knob keeps its start slot and is moved with a relative `left`
        // offset, so the track layout does not change on animation frames.
        let mut track = div()
            .id(id)
            .flex()
            .items_center()
            .justify_start()
            .w(px(SWITCH_WIDTH))
            .h(px(SWITCH_HEIGHT))
            .p(px(SWITCH_PADDING))
            .flex_shrink_0()
            .rounded_full()
            .bg(track_bg)
            .child(
                div()
                    .size(px(SWITCH_KNOB))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(knob_bg)
                    .left(px(switch_knob_offset(fraction))),
            );
        if !disabled {
            track = track
                .cursor_pointer()
                .hover(move |style| style.bg(hover_bg));
            if let Some(handler) = on_toggle {
                let next = !checked;
                track = track.on_click(move |_, window, cx| handler(next, window, cx));
            }
        }
        track.into_any_element()
    }
}

/// Square checkbox with a filled dot when checked (used by the chat info
/// permission rows).
pub struct Checkbox {
    id: ElementId,
    kit: KitStyle,
    checked: bool,
    disabled: bool,
    on_toggle: Option<ToggleHandler>,
}

impl Checkbox {
    /// Creates a checkbox in the `checked` state.
    pub fn new(id: impl Into<ElementId>, theme: &Theme, checked: bool) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme), checked)
    }

    /// Creates a checkbox from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(id: impl Into<ElementId>, kit: KitStyle, checked: bool) -> Self {
        Self {
            id: id.into(),
            kit,
            checked,
            disabled: false,
            on_toggle: None,
        }
    }

    /// Disables toggling and paints muted.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Registers the toggle callback with the new boolean value.
    pub fn on_toggle<F>(mut self, handler: F) -> Self
    where
        F: Fn(bool, &mut Window, &mut App) + 'static,
    {
        self.on_toggle = Some(Rc::new(handler));
        self
    }
}

impl IntoElement for Checkbox {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            checked,
            disabled,
            on_toggle,
        } = self;

        let now = Instant::now();
        let fraction = toggle_fraction(&id, checked, now);
        let (bg, border) = if disabled {
            if checked {
                (kit.text_muted, kit.text_muted)
            } else {
                (kit.surface_alt, kit.border)
            }
        } else {
            (
                mix(kit.surface_alt, kit.accent, fraction),
                mix(kit.border, kit.accent, fraction),
            )
        };
        let hover_border = mix(kit.accent, kit.accent_hover, fraction);

        let mut box_el: Stateful<Div> = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .size(px(18.0))
            .flex_shrink_0()
            .rounded(px(4.0))
            .bg(bg)
            .border_1()
            .border_color(border);
        // The dot stays mounted while either end is visible: it fades with the
        // same fraction instead of popping in and out.
        if checked || fraction > 0.0 {
            box_el = box_el.child(
                div()
                    .size(px(8.0))
                    .rounded(px(2.0))
                    .bg(kit.on_accent)
                    .opacity(fraction),
            );
        }
        if !disabled {
            box_el = box_el
                .cursor_pointer()
                .hover(move |style| style.border_color(hover_border));
            if let Some(handler) = on_toggle {
                let next = !checked;
                box_el = box_el.on_click(move |_, window, cx| handler(next, window, cx));
            }
        }
        box_el.into_any_element()
    }
}

/// Helper that wraps a view method into a value callback
/// `(T, &mut Window, &mut App)`, which is what [`SegmentedControl::on_select`]
/// expects:
/// `segmented.on_select(change_handler(cx, |view, value, window, cx| ...))`.
pub fn change_handler<V, T, F>(
    cx: &mut Context<V>,
    handler: F,
) -> impl Fn(T, &mut Window, &mut App) + 'static
where
    V: 'static,
    T: 'static,
    F: Fn(&mut V, T, &mut Window, &mut Context<V>) + 'static,
{
    let view = cx.weak_entity();
    move |value, window, cx| {
        let _ = view.update(cx, |view, cx| handler(view, value, window, cx));
    }
}

/// Helper that wraps a view method into a [`Slider`] change callback:
/// `Slider::new(id, theme, fraction).on_change(slider_change(cx, |view, value, window, cx| ...))`.
pub fn slider_change<V, F>(
    cx: &mut Context<V>,
    handler: F,
) -> impl Fn(f32, &mut Window, &mut App) + 'static
where
    V: 'static,
    F: Fn(&mut V, f32, &mut Window, &mut Context<V>) + 'static,
{
    change_handler(cx, handler)
}

/// Helper that wraps a view method into a [`Slider`] commit callback:
/// `Slider::new(id, theme, fraction).on_commit(commit_handler(cx, |view, window, cx| ...))`.
/// The commit fires once when the drag ends, so persistence (a disk write)
/// happens on release instead of on every drag sample.
pub fn commit_handler<V, F>(
    cx: &mut Context<V>,
    handler: F,
) -> impl Fn(&mut Window, &mut App) + 'static
where
    V: 'static,
    F: Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
{
    let view = cx.weak_entity();
    move |window, cx| {
        let _ = view.update(cx, |view, cx| handler(view, window, cx));
    }
}

/// Drag state of one slider, kept across frames in a thread-local map keyed by
/// the slider's element id: the builder is recreated every frame, so the
/// pointer listeners registered during prepaint must read state that outlives
/// the frame.
///
/// The map holds a [`Weak`] reference: GPUI keeps the previous frame's
/// elements and mouse listeners alive until the next frame finishes, so the
/// strong references from the paint closure and listeners keep the state alive
/// for as long as the slider is mounted. When the slider unmounts, those
/// references die with the rendered frame and the entry can no longer be
/// upgraded, so a remount of the same id starts with a clean, non-dragging
/// state instead of inheriting a stale drag.
#[derive(Default)]
struct SliderDrag {
    rect: Cell<(f32, f32, f32, f32)>,
    dragging: Cell<bool>,
}

thread_local! {
    static SLIDER_DRAGS: RefCell<HashMap<ElementId, Weak<SliderDrag>>> =
        RefCell::new(HashMap::new());
}

fn slider_drag(id: &ElementId) -> Rc<SliderDrag> {
    SLIDER_DRAGS.with(|drags| {
        let mut drags = drags.borrow_mut();
        if let Some(existing) = drags.get(id).and_then(Weak::upgrade) {
            return existing;
        }
        // Drop entries of unmounted sliders while adding a fresh one, so the
        // map cannot grow with dead ids.
        drags.retain(|_, weak| weak.strong_count() > 0);
        let drag = Rc::new(SliderDrag::default());
        drags.insert(id.clone(), Rc::downgrade(&drag));
        drag
    })
}

fn slider_fraction(rect: (f32, f32, f32, f32), x: f32) -> f32 {
    let (left, _top, width, _height) = rect;
    if width <= 0.0 {
        0.0
    } else {
        ((x - left) / width).clamp(0.0, 1.0)
    }
}

/// Continuous slider with a track, fill and thumb. Drags with the mouse and
/// with a finger; the track is painted as plain quads (no path pass).
///
/// `fraction` is `0.0..=1.0`; the caller maps it to a metric. The optional
/// title and value label render above the track and are cached
/// `SharedString`s, so painting never formats a number per frame.
///
/// `on_change` fires on every press and drag sample (cheap live preview), and
/// `on_commit` fires once when the gesture ends — mouse release, release
/// outside the window, or a cancelled touch — so the caller can persist the
/// final value only once instead of on every move. The drag listeners are
/// registered when either callback is set, so a commit-only slider works.
pub struct Slider {
    id: ElementId,
    kit: KitStyle,
    fraction: f32,
    title: Option<SharedString>,
    value_label: Option<SharedString>,
    value_width: Option<f32>,
    disabled: bool,
    on_change: Option<ChangeHandler>,
    on_commit: Option<CommitHandler>,
}

impl Slider {
    /// Creates a slider positioned at `fraction` (`0.0..=1.0`).
    pub fn new(id: impl Into<ElementId>, theme: &Theme, fraction: f32) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme), fraction)
    }

    /// Creates a slider from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(id: impl Into<ElementId>, kit: KitStyle, fraction: f32) -> Self {
        Self {
            id: id.into(),
            kit,
            fraction: fraction.clamp(0.0, 1.0),
            title: None,
            value_label: None,
            value_width: None,
            disabled: false,
            on_change: None,
            on_commit: None,
        }
    }

    /// Shows a label on the left above the track.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Shows the current value on the right above the track.
    pub fn value_label(mut self, label: impl Into<SharedString>) -> Self {
        self.value_label = Some(label.into());
        self
    }

    /// Gives the value label a fixed pixel width (right-aligned inside it), so
    /// a value whose text grows or shrinks (for example `16 px` -> `100 px`)
    /// never shifts the header row.
    pub fn value_width(mut self, width: f32) -> Self {
        self.value_width = Some(width);
        self
    }

    /// Disables dragging and paints the track muted.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Registers the change callback with the new fraction.
    pub fn on_change<F>(mut self, handler: F) -> Self
    where
        F: Fn(f32, &mut Window, &mut App) + 'static,
    {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// Registers the callback that fires once when a drag finishes. Works on
    /// its own: drag listeners are installed for `on_commit` without
    /// `on_change`.
    pub fn on_commit<F>(mut self, handler: F) -> Self
    where
        F: Fn(&mut Window, &mut App) + 'static,
    {
        self.on_commit = Some(Rc::new(handler));
        self
    }

    /// Whether drag listeners are needed: either `on_change` (live updates) or
    /// `on_commit` (one callback on gesture end) is enough.
    fn wants_listeners(&self) -> bool {
        self.on_change.is_some() || self.on_commit.is_some()
    }
}

impl IntoElement for Slider {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let wants_listeners = self.wants_listeners();
        let Self {
            id,
            kit,
            fraction,
            title,
            value_label,
            value_width,
            disabled,
            on_change,
            on_commit,
        } = self;

        let drag = slider_drag(&id);
        let track = mix(kit.surface_alt, kit.border, 0.8);
        let fill_color = if disabled { kit.text_muted } else { kit.accent };
        let thumb_color = if disabled {
            kit.text_muted
        } else {
            kit.accent_hover
        };

        let mut column = div().flex().flex_col().gap(px(kit.small_spacing)).w_full();
        if title.is_some() || value_label.is_some() {
            let mut header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(kit.small_spacing));
            if let Some(title) = title {
                header = header.child(
                    div()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_secondary)
                        .child(title),
                );
            }
            if let Some(label) = value_label {
                let mut value = div()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_primary);
                if let Some(width) = value_width {
                    value = value
                        .w(px(width))
                        .flex_shrink_0()
                        .text_align(gpui::TextAlign::Right);
                }
                header = header.child(value.child(label));
            }
            column = column.child(header);
        }

        let paint_drag = Rc::clone(&drag);
        let paint_change = on_change.clone();
        let paint_commit = on_commit.clone();
        let paint_disabled = disabled;
        let canvas_el = canvas(
            |_, _, _| (),
            move |bounds, _, window, _cx| {
                let left = f32::from(bounds.left());
                let top = f32::from(bounds.top());
                let width = f32::from(bounds.size.width);
                let height = f32::from(bounds.size.height);
                paint_drag.rect.set((left, top, width, height));
                paint_slider(bounds, fraction, track, fill_color, thumb_color, window);
                if !paint_disabled && wants_listeners {
                    register_slider_drag(
                        window,
                        Rc::clone(&paint_drag),
                        paint_change,
                        paint_commit,
                    );
                }
            },
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full();

        let mut hit = div()
            .id(id)
            .relative()
            .w_full()
            .h(px(24.0))
            .child(canvas_el);
        if !disabled {
            let press_drag = Rc::clone(&drag);
            let press_change = on_change;
            hit = hit.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                move |event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    press_drag.dragging.set(true);
                    if let Some(change) = &press_change {
                        let fraction =
                            slider_fraction(press_drag.rect.get(), f32::from(event.position.x));
                        change(fraction, window, cx);
                    }
                },
            );
        }
        column = column.child(hit);
        column.into_any_element()
    }
}

/// Registers per-frame window listeners that keep updating a slider while the
/// pointer or a finger is dragged. The state lives in the thread-local map so
/// a re-render between the press and the next move keeps the drag alive.
///
/// Every way a drag can end commits the final value exactly once: mouse up,
/// a move with the button no longer pressed (release outside the window or
/// pointer loss), and a touch release or cancellation.
fn register_slider_drag(
    window: &mut Window,
    drag: Rc<SliderDrag>,
    change: Option<ChangeHandler>,
    commit: Option<CommitHandler>,
) {
    let move_drag = Rc::clone(&drag);
    let move_change = change.clone();
    let move_commit = commit.clone();
    window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || !move_drag.dragging.get() {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // Released outside the window or the pointer was lost: finish the
            // drag here instead of leaving it armed.
            move_drag.dragging.set(false);
            if let Some(commit) = &move_commit {
                commit(window, cx);
            }
            return;
        }
        if let Some(change) = &move_change {
            let fraction = slider_fraction(move_drag.rect.get(), f32::from(event.position.x));
            change(fraction, window, cx);
        }
    });

    let up_drag = Rc::clone(&drag);
    let up_commit = commit.clone();
    window.on_mouse_event(move |_: &gpui::MouseUpEvent, _, window, cx| {
        if up_drag.dragging.replace(false)
            && let Some(commit) = &up_commit
        {
            commit(window, cx);
        }
    });

    let touch_drag = drag;
    window.on_mouse_event(move |event: &gpui::TouchDragEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        // Every sample repeats the press start position, so a gesture that
        // began on the slider stays ours for its whole life.
        let (left, top, width, height) = touch_drag.rect.get();
        let start_x = f32::from(event.start_position.x);
        let start_y = f32::from(event.start_position.y);
        if start_x < left || start_x > left + width || start_y < top || start_y > top + height {
            return;
        }
        match event.phase {
            gpui::TouchPhase::Started => {
                // Claim the touch drag so the surrounding scroll view does
                // not swallow it.
                window.prevent_default();
                touch_drag.dragging.set(true);
                if let Some(change) = &change {
                    let fraction = slider_fraction(touch_drag.rect.get(), start_x);
                    change(fraction, window, cx);
                }
            }
            gpui::TouchPhase::Moved => {
                if let Some(change) = &change {
                    let fraction =
                        slider_fraction(touch_drag.rect.get(), f32::from(event.position.x));
                    change(fraction, window, cx);
                }
            }
            gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled => {
                if touch_drag.dragging.replace(false)
                    && let Some(commit) = &commit
                {
                    commit(window, cx);
                }
            }
        }
    });
}

fn paint_slider(
    bounds: Bounds<gpui::Pixels>,
    fraction: f32,
    track: Rgba,
    fill_color: Rgba,
    thumb_color: Rgba,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    if width <= 0.0 {
        return;
    }
    let y = f32::from(bounds.center().y);
    let track_height = 6.0;
    let track_bounds = Bounds::new(
        point(px(f32::from(bounds.left())), px(y - track_height / 2.0)),
        size(px(width), px(track_height)),
    );
    window.paint_quad(fill(track_bounds, track).corner_radii(px(track_height / 2.0)));

    let fraction = fraction.clamp(0.0, 1.0);
    let filled = width * fraction;
    if filled > 0.0 {
        let filled_bounds = Bounds::new(
            point(px(f32::from(bounds.left())), px(y - track_height / 2.0)),
            size(px(filled), px(track_height)),
        );
        window.paint_quad(fill(filled_bounds, fill_color).corner_radii(px(track_height / 2.0)));
    }

    let thumb = 16.0;
    let thumb_x = f32::from(bounds.left()) + width * fraction - thumb / 2.0;
    let thumb_bounds = Bounds::new(
        point(px(thumb_x), px(y - thumb / 2.0)),
        size(px(thumb), px(thumb)),
    );
    window.paint_quad(fill(thumb_bounds, thumb_color).corner_radii(px(thumb / 2.0)));
}

/// Static loading indicator: a muted ring with an accent dot. Reserved for
/// pages that show busy state.
#[allow(dead_code)]
pub struct Spinner {
    kit: KitStyle,
    size: f32,
}

#[allow(dead_code)]
impl Spinner {
    /// Creates a spinner of `size` pixels.
    pub fn new(theme: &Theme, size: f32) -> Self {
        Self {
            kit: KitStyle::from_theme(theme),
            size,
        }
    }
}

#[allow(dead_code)]
impl IntoElement for Spinner {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self { kit, size } = self;
        div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(size))
            .flex_shrink_0()
            .rounded_full()
            .border_1()
            .border_color(mix(kit.accent, TRANSPARENT, 0.55))
            .child(
                div()
                    .size(px((size * 0.35).max(2.0)))
                    .rounded_full()
                    .bg(kit.accent),
            )
            .into_any_element()
    }
}

/// Thin progress bar: track on the mixed surface, fill on the accent color.
pub struct ProgressBar {
    kit: KitStyle,
    fraction: f32,
    height: f32,
    width: Option<f32>,
}

impl ProgressBar {
    /// Creates a progress bar filled to `fraction` (`0.0..=1.0`).
    pub fn new(theme: &Theme, fraction: f32) -> Self {
        Self::with_kit(KitStyle::from_theme(theme), fraction)
    }

    /// Creates a progress bar from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(kit: KitStyle, fraction: f32) -> Self {
        Self {
            kit,
            fraction: fraction.clamp(0.0, 1.0),
            height: 6.0,
            width: None,
        }
    }

    /// Track height in pixels (default 6).
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(2.0);
        self
    }

    /// Fixed width in pixels; otherwise the bar fills its container.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
}

impl IntoElement for ProgressBar {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            kit,
            fraction,
            height,
            width,
        } = self;
        let track = mix(kit.surface_alt, kit.text_primary, 0.12);
        let radius = height / 2.0;
        let mut bar = div()
            .flex()
            .h(px(height))
            .rounded(px(radius))
            .bg(track)
            .overflow_hidden();
        bar = match width {
            Some(width) => bar.w(px(width)),
            None => bar.w_full(),
        };
        bar.child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(px(radius))
                .bg(kit.accent),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_fraction_maps_x_onto_the_track_and_clamps() {
        let rect = (100.0, 50.0, 200.0, 24.0);
        assert_eq!(slider_fraction(rect, 100.0), 0.0);
        assert_eq!(slider_fraction(rect, 200.0), 0.5);
        assert_eq!(slider_fraction(rect, 300.0), 1.0);
        // Off-track samples (release/first move before paint) clamp.
        assert_eq!(slider_fraction(rect, 0.0), 0.0);
        assert_eq!(slider_fraction(rect, 999.0), 1.0);
    }

    #[test]
    fn slider_fraction_of_collapsed_track_is_zero() {
        assert_eq!(slider_fraction((10.0, 10.0, 0.0, 24.0), 20.0), 0.0);
    }

    #[test]
    fn slider_registers_drag_listeners_for_change_or_commit_alone() {
        let theme = Theme::default();
        assert!(!Slider::new("s", &theme, 0.5).wants_listeners());
        assert!(
            Slider::new("s", &theme, 0.5)
                .on_change(|_, _, _| {})
                .wants_listeners()
        );
        // A commit-only slider still needs the drag + release listeners.
        assert!(
            Slider::new("s", &theme, 0.5)
                .on_commit(|_, _| {})
                .wants_listeners()
        );
        assert!(
            Slider::new("s", &theme, 0.5)
                .on_change(|_, _, _| {})
                .on_commit(|_, _| {})
                .wants_listeners()
        );
    }

    #[test]
    fn segment_indicator_slides_between_options() {
        // Two options: the pill is half the row and moves smoothly from the
        // left cell to the right one.
        assert_eq!(segment_indicator(0.0, 2), (0.0, 0.5));
        assert_eq!(segment_indicator(0.5, 2), (0.25, 0.5));
        assert_eq!(segment_indicator(1.0, 2), (0.5, 0.5));
        // Three options and clamping past either end.
        assert_eq!(segment_indicator(2.0, 3), (2.0 / 3.0, 1.0 / 3.0));
        assert_eq!(segment_indicator(-1.0, 3), (0.0, 1.0 / 3.0));
        assert_eq!(segment_indicator(7.0, 3), (2.0 / 3.0, 1.0 / 3.0));
        // Degenerate inputs stay in bounds.
        assert_eq!(segment_indicator(0.5, 0), (0.0, 1.0));
        assert_eq!(segment_indicator(0.0, 1), (0.0, 1.0));
    }

    #[test]
    fn switch_knob_travels_between_the_track_ends() {
        assert_eq!(switch_knob_offset(0.0), 0.0);
        assert_eq!(switch_knob_offset(0.5), 8.0);
        assert_eq!(switch_knob_offset(1.0), 16.0);
        // The knob never leaves the padded track.
        assert_eq!(switch_knob_offset(-0.5), 0.0);
        assert_eq!(switch_knob_offset(1.5), 16.0);
        // Off parks the knob one padding from the left edge; on parks it one
        // padding from the right edge.
        assert_eq!(SWITCH_PADDING + switch_knob_offset(0.0), SWITCH_PADDING);
        assert_eq!(
            SWITCH_PADDING + switch_knob_offset(1.0) + SWITCH_KNOB + SWITCH_PADDING,
            SWITCH_WIDTH
        );
    }

    #[test]
    fn toggle_animation_settles_at_its_target() {
        let now = Instant::now();
        let id = ElementId::Name("test-toggle".into());
        // First sighting starts settled, no animation.
        assert_eq!(toggle_fraction(&id, false, now), 0.0);
        assert!(!toggles_animating(now));
        // Flipping starts a tween from the settled value.
        assert_eq!(toggle_fraction(&id, true, now), 0.0);
        assert!(toggles_animating(now));
        let mid = now + Duration::from_millis(75);
        let mid_value = toggle_fraction(&id, true, mid);
        assert!(mid_value > 0.0 && mid_value < 1.0, "mid value {mid_value}");
        let end = now + TOGGLE_SPEC.duration + Duration::from_millis(1);
        assert_eq!(toggle_fraction(&id, true, end), 1.0);
        assert!(!toggles_animating(end));
        // Stale entries are pruned once the toggle stops being rendered.
        let stale = end + TOGGLE_STALE_AFTER + Duration::from_millis(1);
        let _ = toggle_fraction(&ElementId::Name("other-toggle".into()), false, stale);
        assert!(!toggles_animating(stale));
        assert!(
            !TOGGLE_ANIMS.with(|anims| anims.borrow().contains_key(&id)),
            "stale toggle entry should be pruned"
        );
    }
}
