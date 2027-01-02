//! Account transfer panel: a `tamuco://account/...` link plus its QR code.
//!
//! The panel is read-only. It is opened from the server row in the servers
//! overlay and shows the account identity (nickname and username only, never
//! the local avatar) together with the encoded identity payload.

use std::rc::Rc;

use gpui::{Context, IntoElement, PathBuilder, Rgba, canvas, div, point, prelude::*, px};
use qrcodegen::{QrCode, QrCodeEcc};
use uuid::Uuid;

use crate::client::display;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, KitStyle, Modal};

/// Draft state while the transfer panel is open.
#[derive(Clone)]
pub struct AccountTransferDraft {
    pub server_name: String,
    pub address: String,
    pub nickname: Option<String>,
    pub username: Option<String>,
    /// UUID of the account, used only for the fallback name.
    pub uuid: Uuid,
    /// QR-ready link, or `None` when the key could not be exported.
    pub link: Option<String>,
    pub qr: Option<Rc<QrGrid>>,
    pub error: Option<String>,
    /// Switches the copy button label after a successful clipboard write.
    pub copied: bool,
}

impl AccountTransferDraft {
    pub fn new(
        server_name: String,
        address: String,
        nickname: Option<String>,
        username: Option<String>,
        uuid: Uuid,
    ) -> Self {
        Self {
            server_name,
            address,
            nickname,
            username,
            uuid,
            link: None,
            qr: None,
            error: None,
            copied: false,
        }
    }

    /// Human-readable nickname shown above the handle. Falls back to the
    /// username and then to the shortened UUID, matching chat member rows.
    pub fn display_name(&self) -> String {
        self.nickname
            .clone()
            .or_else(|| self.username.clone())
            .unwrap_or_else(|| display::user_name(None, self.uuid))
    }
}

/// QR modules of one encoded link, row-major.
pub struct QrGrid {
    size: usize,
    dark: Vec<bool>,
}

impl QrGrid {
    /// Encodes `text` with medium error correction, the usual trade-off for a
    /// screen-to-camera handoff.
    pub fn encode(text: &str) -> Option<Self> {
        let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
        let size = usize::try_from(code.size()).ok()?;
        let mut dark = Vec::with_capacity(size * size);
        for y in 0..size {
            for x in 0..size {
                let x = i32::try_from(x).ok()?;
                let y = i32::try_from(y).ok()?;
                dark.push(code.get_module(x, y));
            }
        }
        Some(Self { size, dark })
    }

    fn module(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.size + x]
    }
}

/// Full-window dimming overlay with the transfer panel.
pub fn overlay(
    theme: &Theme,
    layout: Layout,
    draft: &AccountTransferDraft,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (420.0_f32.min((layout.width - 32.0).max(280.0))).max(220.0);
    let kit = KitStyle::from_theme(theme);

    let handle = draft
        .username
        .as_ref()
        .map(|username| format!("@{username}"));

    let error = draft.error.clone();
    let link = draft.link.clone();
    let qr_px = (panel_width - 2.0 * (kit.spacing + 4.0) - 40.0).clamp(120.0, 240.0);

    let mut modal = Modal::with_kit(
        "account-transfer-scroll",
        "account-transfer-close-x",
        kit,
        panel_width,
        appear,
    )
    .title("Перенос аккаунта")
    .on_close(cx.listener(MainView::account_transfer_close))
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .truncate()
                    .text_size(px(kit.font_size))
                    .text_color(kit.text_primary)
                    .child(draft.server_name.clone()),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child(draft.address.clone()),
            ),
    )
    .child(
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .truncate()
                    .text_size(px(kit.font_size))
                    .text_color(kit.text_primary)
                    .child(draft.display_name()),
            )
            .when_some(handle, |this, handle| {
                this.child(
                    div()
                        .truncate()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_secondary)
                        .child(handle),
                )
            }),
    );

    if let Some(error) = error {
        modal = modal.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child(error),
        );
    }

    if let Some(qr) = draft.qr.as_ref() {
        modal = modal.child(
            div()
                .flex()
                .justify_center()
                .child(qr.canvas(qr_px, kit.border)),
        );
    }

    if let Some(link) = link {
        modal = modal.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .p(px(kit.small_spacing))
                .rounded(px(kit.control_radius))
                .bg(kit.input)
                .child(
                    div()
                        .truncate()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_secondary)
                        .child(link),
                ),
        );
    }

    modal = modal
        .child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child(
                    "Откройте эту ссылку или QR-код на другом устройстве. \
                     Сервер добавится вместе с ключом и UUID аккаунта.",
                ),
        )
        .child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child("Код содержит ключ доступа — не показывайте его посторонним."),
        );

    if draft.link.is_some() {
        modal = modal.footer(
            Button::from_kit_variant(
                "account-transfer-copy",
                kit,
                if draft.copied {
                    "Скопировано"
                } else {
                    "Скопировать ссылку"
                },
                ButtonVariant::Primary,
            )
            .size(ButtonSize::Sm)
            .on_click(cx.listener(MainView::account_transfer_copy)),
        );
    }

    modal
}

impl QrGrid {
    /// White framed QR block. The dark modules are one filled path, which keeps
    /// the paint pass to a single GPU path instead of hundreds of quads.
    fn canvas(self: &Rc<Self>, size: f32, frame: Rgba) -> impl IntoElement {
        let grid = self.clone();
        // QR codes are scanned by cameras: the paper module must stay white
        // and the ink near-black regardless of the theme.
        let paper = Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        let ink = Rgba {
            r: 0.05,
            g: 0.05,
            b: 0.05,
            a: 1.0,
        };

        div()
            .p(px(20.0))
            .rounded(px(6.0))
            .bg(paper)
            .border_1()
            .border_color(frame)
            .child(
                canvas(
                    move |bounds, _, _| bounds,
                    move |bounds, _, window, _| {
                        let left = f32::from(bounds.left());
                        let top = f32::from(bounds.top());
                        let width = f32::from(bounds.size.width);
                        let height = f32::from(bounds.size.height);
                        if grid.size == 0 {
                            return;
                        }
                        let cell_x = width / grid.size as f32;
                        let cell_y = height / grid.size as f32;
                        // A small overlap hides antialiasing seams between
                        // neighbouring modules.
                        let overlap = 0.35;

                        let mut path = PathBuilder::fill();
                        for y in 0..grid.size {
                            for x in 0..grid.size {
                                if !grid.module(x, y) {
                                    continue;
                                }
                                let x0 = left + x as f32 * cell_x;
                                let y0 = top + y as f32 * cell_y;
                                let x1 = x0 + cell_x + overlap;
                                let y1 = y0 + cell_y + overlap;
                                path.move_to(point(px(x0), px(y0)));
                                path.line_to(point(px(x1), px(y0)));
                                path.line_to(point(px(x1), px(y1)));
                                path.line_to(point(px(x0), px(y1)));
                                path.close();
                            }
                        }
                        if let Ok(path) = path.build() {
                            window.paint_path(path, ink);
                        }
                    },
                )
                .size(px(size)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_grid_encodes_a_transfer_sized_link() {
        let link = format!("tamuco://account/{}", "A".repeat(200));
        let grid = QrGrid::encode(&link).expect("a 200-byte link fits a QR code");
        assert!(grid.size >= 21);
        assert_eq!(grid.dark.len(), grid.size * grid.size);
        // The top-left finder square starts with a dark module.
        assert!(grid.module(0, 0));
    }
}
