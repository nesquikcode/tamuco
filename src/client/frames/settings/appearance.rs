//! Appearance settings body built from the UI kit: preset cards, style
//! selector, Glass sliders (opacity and matte), accent palette, metric
//! sliders, the desktop-only window background control and the grouped hex
//! color editor.
//!
//! Everything rendered here comes from cached draft data (labels, ids,
//! swatches, slider value strings, info-card values) and one [`KitStyle`]
//! snapshot per frame, so a frame of the editor never formats a number or
//! parses a preset color.

use gpui::{AnyElement, ClickEvent, Context, Div, IntoElement, SharedString, div, prelude::*, px};

use crate::client::config::ClientConfig;
#[cfg(feature = "desktop")]
use crate::client::config::WindowBackground;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::theme::{Theme, ThemeStyle};
use crate::client::widgets::kit::{
    Button, ButtonSize, ButtonVariant, Card, Chip, KitStyle, LabelAlign, ListRow, SectionHeader,
    SegmentedControl, Slider, change_handler, commit_handler, slider_change,
};
use crate::client::widgets::text_input::TextField;

use super::theme::ThemeEditDraft;

/// Static width of one tile in the two-column option grid (presets, accents).
///
/// Derived only from the modal's inner content width and the (frozen) tile
/// gap, never from a label, description or selection state, so every tile has
/// the same width and the grid keeps two left-aligned columns for the whole
/// edit session.
fn grid_column_width(content_width: f32, gap: f32) -> f32 {
    ((content_width - gap) / 2.0).floor().max(1.0)
}

/// Builds the Appearance page. The body scrolls with the modal panel.
///
/// `content_width` is the inner width of the modal panel (panel width minus
/// the panel padding and border); the option grid derives its static tile
/// widths from it. The kit snapshot keeps the layout metrics captured when
/// the theme editor opened (see [`ThemeEditDraft::freeze_layout`]), so
/// dragging the density or font slider previews the live theme elsewhere but
/// never reflows this page under the finger.
pub(super) fn appearance_body(
    config: &ClientConfig,
    theme: &Theme,
    edit: Option<&ThemeEditDraft>,
    content_width: f32,
    cx: &mut Context<MainView>,
) -> AnyElement {
    // One token snapshot for the whole page: every kit widget reuses it
    // instead of re-reading the theme's color strings. Colors and radius stay
    // live; spacing and font metrics are frozen while editing.
    let live_kit = KitStyle::from_theme(theme);
    let kit = edit
        .map(|draft| draft.freeze_layout(live_kit))
        .unwrap_or(live_kit);
    let tile_width = grid_column_width(content_width, kit.small_spacing);

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(kit.spacing))
        .child(info_card(config, edit, kit));

    if let Some(edit) = edit {
        body = body
            .child(presets_section(kit, edit, tile_width, cx))
            .child(style_section(kit, edit, cx));
        // Glass-only parameters: panel opacity and matte approximation. Other
        // styles neutralize them, so the sliders only appear for Glass.
        if edit.theme().style == ThemeStyle::Glass {
            body = body.child(glass_section(kit, edit, cx));
        }
        body = body
            .child(accent_section(kit, edit, tile_width, cx))
            .child(metrics_section(kit, edit, cx));

        #[cfg(feature = "desktop")]
        {
            body = body.child(window_background_section(config, kit, cx));
        }

        body = body.child(colors_section(theme, kit, edit, cx));
        body = body.child(reset_row(kit, cx));
    }

    body.into_any_element()
}

/// Theme metadata: active name, UI scale, themes folder and the edited file.
/// All values come from the draft's cached strings (or the config when no
/// draft is open), so painting allocates nothing per frame.
fn info_card(config: &ClientConfig, edit: Option<&ThemeEditDraft>, kit: KitStyle) -> Card {
    let mut card = Card::with_kit("theme-info", kit).gap(kit.small_spacing);
    match edit {
        Some(edit) => {
            card = card
                .child(info_row("Тема", edit.info_name.clone(), kit))
                .child(info_row("Масштаб интерфейса", edit.info_scale.clone(), kit))
                .child(info_row("Папка тем", edit.info_dir.clone(), kit))
                .child(info_row("Файл темы", edit.info_path.clone(), kit));
        }
        None => {
            let scale: SharedString = format!("{:.2}x", config.appearance.ui_scale).into();
            let dir: SharedString = config.appearance.themes_dir.display().to_string().into();
            card = card
                .child(info_row(
                    "Тема",
                    SharedString::from(config.appearance.theme.clone()),
                    kit,
                ))
                .child(info_row("Масштаб интерфейса", scale, kit))
                .child(info_row("Папка тем", dir, kit));
        }
    }
    card
}

fn info_row(label: &'static str, value: SharedString, kit: KitStyle) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_secondary)
                .child(label),
        )
        .child(
            div()
                .truncate()
                .text_size(px(kit.font_size))
                .text_color(kit.text_primary)
                .child(value),
        )
}

/// Preset palette cards with preview swatches. The cards form an equal-width
/// two-column grid (`tile_width` is static, see [`grid_column_width`]) with
/// left-aligned content and symmetric horizontal padding; descriptions wrap
/// inside the card instead of widening it.
fn presets_section(
    kit: KitStyle,
    edit: &ThemeEditDraft,
    tile_width: f32,
    cx: &mut Context<MainView>,
) -> Div {
    let mut row = div().flex().flex_wrap().gap(px(kit.small_spacing));

    for preset in &edit.presets {
        let selected = edit.is_preset(preset.preset);
        let choice = preset.preset;

        let mut swatches = div().flex().items_center().gap(px(3.0));
        for color in preset.swatches {
            swatches = swatches.child(
                div()
                    .size(px(14.0))
                    .flex_shrink_0()
                    .rounded(px(3.0))
                    .bg(color)
                    .border_1()
                    .border_color(kit.border),
            );
        }

        row = row.child(
            Card::with_kit(preset.id.clone(), kit)
                .width(tile_width)
                .selected(selected)
                .padding(kit.small_spacing + 2.0)
                .gap(4.0)
                .on_click(cx.listener(move |view, _: &ClickEvent, _window, cx| {
                    view.apply_theme_preset(choice, cx);
                }))
                .child(swatches)
                .child(
                    div()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_primary)
                        .child(preset.label.clone()),
                )
                .child(
                    div()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_muted)
                        .child(preset.description.clone()),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(
            SectionHeader::with_kit(kit, "Пресеты")
                .description("Готовая палитра. Стиль и акцент можно изменить ниже."),
        )
        .child(row)
}

/// Style selector: Calm / Glass / Compact. Equal-width segments with
/// left-aligned labels and symmetric horizontal padding.
fn style_section(kit: KitStyle, edit: &ThemeEditDraft, cx: &mut Context<MainView>) -> Div {
    let current = edit.theme().style;
    let mut control = SegmentedControl::with_kit("theme-style", kit, current);
    for style in ThemeStyle::ALL {
        control = control.option(style, style.label_ru());
    }
    let control = control
        .label_align(LabelAlign::Start)
        .on_select(change_handler(
            cx,
            |view, style: ThemeStyle, _window, cx| {
                view.apply_theme_style(style, cx);
            },
        ));

    div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(SectionHeader::with_kit(kit, "Стиль"))
        .child(control)
        .child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child(current.description_ru()),
        )
}

/// Glass parameters: panel opacity ("Прозрачность") and the matte/frosted
/// approximation ("Матовость"). Both are theme tokens; the renderer has no
/// backdrop blur, so matte is a milky tint plus a lighter border sheen. While
/// dragging, the theme is previewed live; the file is saved once on release.
fn glass_section(kit: KitStyle, edit: &ThemeEditDraft, cx: &mut Context<MainView>) -> Div {
    // Fixed width for the value text ("40 %" .. "100 %"), so growing digits
    // never shift the header row of a slider.
    let value_width = (kit.small_font_size * 4.0).max(48.0);
    let sliders = div()
        .flex()
        .flex_col()
        .gap(px(kit.spacing))
        .child(
            Slider::with_kit("theme-glass-opacity", kit, edit.glass_opacity_fraction())
                .title("Прозрачность")
                .value_label(edit.glass_opacity_label.clone())
                .value_width(value_width)
                .on_change(slider_change(cx, |view, fraction, _window, cx| {
                    view.set_theme_glass_opacity(fraction, cx);
                }))
                .on_commit(commit_handler(cx, |view, _window, cx| {
                    view.commit_theme_edit(cx);
                })),
        )
        .child(
            Slider::with_kit("theme-glass-matte", kit, edit.glass_matte_fraction())
                .title("Матовость")
                .value_label(edit.glass_matte_label.clone())
                .value_width(value_width)
                .on_change(slider_change(cx, |view, fraction, _window, cx| {
                    view.set_theme_glass_matte(fraction, cx);
                }))
                .on_commit(commit_handler(cx, |view, _window, cx| {
                    view.commit_theme_edit(cx);
                })),
        );

    div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(SectionHeader::with_kit(kit, "Стекло").description(
            "Прозрачность панелей и матовая «дымка»: оттенок, светлые границы и мягкая тень. \
                 Фон не размывается.",
        ))
        .child(sliders)
}

/// Accent palette chips on the same two-column grid as the preset cards:
/// equal static width, left-aligned swatch and label, symmetric padding.
fn accent_section(
    kit: KitStyle,
    edit: &ThemeEditDraft,
    tile_width: f32,
    cx: &mut Context<MainView>,
) -> Div {
    let selected_accent = edit.selected_accent();
    let mut row = div().flex().flex_wrap().gap(px(kit.small_spacing));
    for accent in &edit.accents {
        let choice = accent.choice;
        let selected = selected_accent == Some(choice);
        row = row.child(
            Chip::with_kit(accent.id.clone(), kit, accent.label.clone())
                .width(tile_width)
                .swatch(accent.swatch)
                .selected(selected)
                .on_click(cx.listener(move |view, _: &ClickEvent, _window, cx| {
                    view.apply_theme_accent(choice, cx);
                })),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(
            SectionHeader::with_kit(kit, "Акцент").description(
                "Меняет пару «акцент и свои сообщения». Точные цвета — в группах «Акценты» и «Сообщения».",
            ),
        )
        .child(row)
}

/// Radius, density and font size sliders stored in the theme metrics. While
/// dragging, the theme is previewed live; the file is saved once on release.
fn metrics_section(kit: KitStyle, edit: &ThemeEditDraft, cx: &mut Context<MainView>) -> Div {
    // Fixed width for the value text ("12 px" .. "100 px"), so growing digits
    // never shift the header row of a slider.
    let value_width = (kit.small_font_size * 4.0).max(48.0);
    let sliders = div()
        .flex()
        .flex_col()
        .gap(px(kit.spacing))
        .child(
            Slider::with_kit("theme-radius", kit, edit.radius_fraction())
                .title("Скругление")
                .value_label(edit.radius_label.clone())
                .value_width(value_width)
                .on_change(slider_change(cx, |view, fraction, _window, cx| {
                    view.set_theme_radius(fraction, cx);
                }))
                .on_commit(commit_handler(cx, |view, _window, cx| {
                    view.commit_theme_edit(cx);
                })),
        )
        .child(
            Slider::with_kit("theme-density", kit, edit.density_fraction())
                .title("Плотность отступов")
                .value_label(edit.density_label.clone())
                .value_width(value_width)
                .on_change(slider_change(cx, |view, fraction, _window, cx| {
                    view.set_theme_density(fraction, cx);
                }))
                .on_commit(commit_handler(cx, |view, _window, cx| {
                    view.commit_theme_edit(cx);
                })),
        )
        .child(
            Slider::with_kit("theme-font", kit, edit.font_fraction())
                .title("Размер шрифта")
                .value_label(edit.font_label.clone())
                .value_width(value_width)
                .on_change(slider_change(cx, |view, fraction, _window, cx| {
                    view.set_theme_font_scale(fraction, cx);
                }))
                .on_commit(commit_handler(cx, |view, _window, cx| {
                    view.commit_theme_edit(cx);
                })),
        );

    div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(
            SectionHeader::with_kit(kit, "Форма и текст")
                .description("Скругления, плотность отступов и базовый размер шрифта."),
        )
        .child(sliders)
}

#[cfg(feature = "desktop")]
fn window_background_section(
    config: &ClientConfig,
    kit: KitStyle,
    cx: &mut Context<MainView>,
) -> Div {
    let current = config.appearance.background;
    let control = SegmentedControl::with_kit("window-background", kit, current)
        .option(WindowBackground::Opaque, "Непрозрачный")
        .option(WindowBackground::Transparent, "Прозрачный")
        .option(WindowBackground::Blurred, "Размытие")
        .label_align(LabelAlign::Start)
        .on_select(change_handler(
            cx,
            |view, background: WindowBackground, window, cx| {
                view.set_window_background(background, window, cx);
            },
        ));

    // Full-width control on the same grid as the style selector, with
    // left-aligned equal-width segments instead of a content-sized trailing
    // control.
    div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(SectionHeader::with_kit(kit, "Фон окна").description(
            "Прозрачность окна работает, если последние две цифры фона заданы ниже ff.",
        ))
        .child(control)
}

/// Grouped color editor: one row per theme token.
fn colors_section(
    theme: &Theme,
    kit: KitStyle,
    edit: &ThemeEditDraft,
    cx: &mut Context<MainView>,
) -> Div {
    let mut body = div().flex().flex_col().gap(px(kit.spacing)).child(
        SectionHeader::with_kit(kit, "Цвета").description(
            "Нажмите на поле и введите #RRGGBBAA. Две последние цифры — прозрачность.",
        ),
    );

    if let Some(error) = edit.error.as_deref() {
        body = body.child(
            div()
                .px(px(kit.small_spacing))
                .py(px(4.0))
                .rounded(px(kit.control_radius))
                .bg(kit.danger_soft)
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child(SharedString::from(error.to_string())),
        );
    }

    // Field height follows the style's control height (scaled with the UI).
    let field_height = (kit.control_height - 4.0).max(24.0);

    for (group_index, group) in edit.groups.iter().enumerate() {
        let mut rows = div().flex().flex_col().gap(px(2.0));
        for index in group.range.clone() {
            let row = &edit.rows[index];
            let focused = edit.focused == Some(index);
            let swatch = edit.swatch(index).unwrap_or(kit.text_muted);

            let field = TextField::new(row.field_id.clone(), theme, row.value.clone(), "#RRGGBBAA")
                .focused(focused)
                .editing(edit.cursor())
                .height(field_height)
                .font_size(kit.small_font_size)
                .padding(kit.small_spacing)
                .radius(kit.control_radius)
                .on_activate(field_activate(cx, EditTarget::ThemeColor(index)))
                .on_drag(field_drag(cx, EditTarget::ThemeColor(index)))
                .on_context(field_context(cx, EditTarget::ThemeColor(index)));

            rows = rows.child(
                ListRow::with_kit(("theme-row", index), kit, row.label.clone())
                    .selected(focused)
                    .leading(
                        div()
                            .size(px(18.0))
                            .flex_shrink_0()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(kit.border)
                            .bg(swatch),
                    )
                    .trailing(div().w(px(132.0)).flex_shrink_0().child(field)),
            );
        }

        body = body.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_secondary)
                        .child(group.title.clone()),
                )
                .child(
                    Card::with_kit(("theme-group", group_index), kit)
                        .padding(4.0)
                        .gap(0.0)
                        .child(rows),
                ),
        );
    }

    body
}

/// Reset-to-default action with a hint that edits save immediately.
fn reset_row(kit: KitStyle, cx: &mut Context<MainView>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(kit.spacing))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child("Изменения применяются сразу и сохраняются в файл темы."),
        )
        .child(
            Button::from_kit_variant(
                "theme-reset",
                kit,
                "Сбросить тему",
                ButtonVariant::Secondary,
            )
            .size(ButtonSize::Sm)
            .label_align(LabelAlign::Start)
            .on_click(cx.listener(MainView::reset_theme_edit)),
        )
}
