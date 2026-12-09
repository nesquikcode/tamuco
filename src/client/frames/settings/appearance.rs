//! Appearance settings body: theme metadata, editable color rows and the
//! desktop-only window background control.

use gpui::{Context, Div, div, prelude::*, px};

use crate::client::config::ClientConfig;
#[cfg(feature = "desktop")]
use crate::client::config::WindowBackground;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::plugins::PluginHost;
use crate::client::theme::{Theme, parse_hex_color};
use crate::client::widgets::text_input::TextField;

use super::page::info_row;
use super::plugins::plugins_section;
use super::theme::{ThemeEditDraft, field_label};

pub(super) fn appearance_body(
    config: &ClientConfig,
    theme: &Theme,
    edit: Option<&ThemeEditDraft>,
    plugins: &PluginHost,
    cx: &mut Context<MainView>,
) -> Div {
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(info_row("Theme", &config.appearance.theme, theme))
        .child(info_row(
            "UI scale",
            &format!("{:.2}x", config.appearance.ui_scale),
            theme,
        ))
        .child(info_row(
            "Themes folder",
            &config.appearance.themes_dir.display().to_string(),
            theme,
        ));

    #[cfg(feature = "desktop")]
    {
        body = body.child(window_background_section(config, theme, cx));
    }

    if let Some(edit) = edit {
        body = body
            .child(info_row(
                "Theme file",
                &edit.path().display().to_string(),
                theme,
            ))
            .child(
                div()
                    .pt(px(theme.metrics.small_spacing))
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_secondary.rgba())
                    .child("Colors"),
            )
            .child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child("Tap a value and type #RRGGBBAA. The last two digits are opacity."),
            );

        if let Some(error) = edit.error.as_deref() {
            body = body.child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.danger.rgba())
                    .child(error.to_string()),
            );
        }

        for index in 0..edit.rows.len() {
            let focused = edit.focused == Some(index);
            let (label, value) = edit.row(index).unwrap_or(("", ""));
            let swatch = parse_hex_color(value).unwrap_or(theme.colors.text_muted.rgba());

            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.metrics.small_spacing))
                    .child(
                        div()
                            .w(px(120.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.text_secondary.rgba())
                            .child(field_label(label)),
                    )
                    .child(
                        div()
                            .size(px(18.0))
                            .flex_shrink_0()
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(theme.colors.divider.rgba())
                            .bg(swatch),
                    )
                    .child(
                        TextField::new(
                            format!("theme-color-{index}"),
                            theme,
                            value.to_string(),
                            "#RRGGBBAA",
                        )
                        .focused(focused)
                        .editing(edit.cursor())
                        .height(30.0)
                        .font_size(theme.metrics.small_font_size)
                        .padding(theme.metrics.small_spacing)
                        .grow()
                        .on_activate(field_activate(cx, EditTarget::ThemeColor(index)))
                        .on_drag(field_drag(cx, EditTarget::ThemeColor(index)))
                        .on_context(field_context(cx, EditTarget::ThemeColor(index))),
                    ),
            );
        }
    }

    body = body.child(plugins_section(
        &config.plugins,
        plugins,
        config.config_path(),
        theme,
        cx,
    ));

    body
}

#[cfg(feature = "desktop")]
fn window_background_section(
    config: &ClientConfig,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> Div {
    let mut row = div()
        .flex()
        .flex_wrap()
        .gap(px(theme.metrics.small_spacing));

    for (index, background) in [
        WindowBackground::Opaque,
        WindowBackground::Transparent,
        WindowBackground::Blurred,
    ]
    .into_iter()
    .enumerate()
    {
        let selected = config.appearance.background == background;
        let bg = if selected {
            theme.colors.accent.rgba()
        } else {
            theme.colors.input.rgba()
        };
        let hover = if selected {
            theme.colors.accent_hover.rgba()
        } else {
            theme.colors.hover.rgba()
        };

        row = row.child(
            div()
                .id(("window-background", index))
                .px(px(theme.metrics.spacing))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                    view.set_window_background(background, window, cx);
                }))
                .child(background_label(background)),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .pt(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Window background"),
        )
        .child(row)
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Set a color's last hex digits below ff to let the window show through."),
        )
}

#[cfg(feature = "desktop")]
fn background_label(background: WindowBackground) -> &'static str {
    match background {
        WindowBackground::Opaque => "Opaque",
        WindowBackground::Transparent => "Transparent",
        WindowBackground::Blurred => "Blurred",
    }
}
