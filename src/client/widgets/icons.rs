//! Unified vector icon set for the client UI.
//!
//! Every icon is drawn as vector geometry (`canvas` + `PathBuilder` meshes and
//! rounded quads) on one 24×24 design grid with a shared stroke weight. No
//! glyph fonts, no Unicode symbols (`×`, `▶`, `↓`, `+`, arrows…), no stacks of
//! div rectangles and no external SVG/image assets are involved, so a glyph
//! renders pixel-identically on desktop and Android. The bundled Android fonts
//! do not carry arrow or dingbat characters, and a text "icon" also sits on the
//! font's line box instead of the optical centre.
//!
//! ## API
//!
//! ```text
//! use crate::client::widgets::icons::{Icon, icon};
//!
//! div().child(icon(Icon::Send, theme.colors.text_primary.rgba(), 18.0));
//! ```
//!
//! * [`icon`] takes the [`Icon`] variant, the colour as `Rgba`
//!   (`theme.colors.x.rgba()`) and the side of the square box in pixels. It
//!   returns an `impl IntoElement` that lays out as a `size × size` square and
//!   does not shrink in a flex row.
//! * Callers own the surrounding button, its id, hover state and click target.
//! * Cost per painted icon is the same as the per-widget canvases it replaced:
//!   quad-only glyphs (`Plus`, `Menu`, `Minimize`, `Pause`, `Minus`, the volume
//!   body) are 1–3 `paint_quad` calls, outline/filled glyphs build a
//!   `PathBuilder` path that is tessellated again on every frame (no per-glyph
//!   cache yet — a cache keyed by `(Icon, size)` is a possible later
//!   optimisation). Nothing here allocates in layout or reads the theme, and no
//!   glyph builds a `Vec` in its paint closure.
//!
//! ## Glyph set
//!
//! | group | variants |
//! | --- | --- |
//! | chrome | `Back`, `More`, `Pencil`, `Close`, `Plus`, `Menu`, `Minimize`, `Maximize`, `Restore` |
//! | chat/media | `Send`, `Attach`, `Play`, `Pause`, `Download`, `Refresh`, `RotateCcw`, `RotateCw`, `ChevronDown`, `ChevronLeft`, `ChevronRight`, `Alert` |
//! | status marks | `Check`, `Minus` (dash, used for a partial selection) |
//! | audio | `Volume`, `Mute` |
//! | settings drawer | `Profile`, `Server`, `Appearance`, `Memory`, `Plugins` |
//! | account | `Qr` |
//!
//! `Minimize`/`Maximize`/`Restore`/`Close` are the window controls, `Play`/
//! `Pause` and `Volume`/`Mute` are the media transport, `Download` is also the
//! "update available" affordance, `Refresh` re-checks for updates and
//! `ChevronDown`/`ChevronRight` are disclosure arrows.
//!
//! ## Rules for call sites
//!
//! * This module owns *every* icon in `src/client`. Do not paint an ad-hoc icon
//!   canvas, do not build one from divs and do not use Unicode glyphs as icons.
//! * Non-icon canvases stay where they are: QR code data, sliders and their
//!   thumbs, progress rings, the pending spinner, selection highlights, caret
//!   and gesture zones (swipe/pan strips).
//! * Add a new glyph as an `Icon` variant, append it to [`ALL`] and add a
//!   `match` arm in `paint`; delete variants without a call site so the enum
//!   never carries dead icons. Both `paint` (no wildcard arm) and the registry
//!   test fail to compile/pass if the list and the enum drift apart.

use gpui::{
    Bounds, IntoElement, PathBuilder, Pixels, Point, Rgba, Window, canvas, fill, point, prelude::*,
    px,
};

/// Side of the design grid every glyph is drawn on, in grid units.
const GRID: f32 = 24.0;

/// Stroke weight of the outline glyphs in grid units: ≈1.5 px at the 18 px icon
/// size used across the chrome and 2 px at 24 px.
const STROKE: f32 = 2.0;

/// Floor for the stroke weight, in pixels. Small glyphs (10–14 px chevrons,
/// marks, icons in 16 px chips) keep at least this weight instead of thinning
/// to a hairline: the old hand-drawn canvases used 1.6–2.4 px at these sizes.
const MIN_STROKE: f32 = 1.6;

/// Stroke weight of the chevrons, in grid units. Their geometry is a narrow
/// 6-unit wedge, so they carry a heavier stroke to stay readable over video and
/// in small disclosure rows.
const CHEVRON_STROKE: f32 = 2.6;

/// One glyph of the client's vector icon set.
///
/// Variants are plain semantics, not colours or sizes; the colour and box size
/// come from [`icon`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::EnumCount, strum::VariantArray)]
pub enum Icon {
    // Navigation and window chrome.
    Back,
    More,
    Pencil,
    Close,
    Plus,
    Menu,
    Minimize,
    Maximize,
    Restore,
    // Chat, media and update controls.
    Send,
    Attach,
    Play,
    Pause,
    Download,
    Refresh,
    RotateCcw,
    RotateCw,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Alert,
    // Selection marks.
    Check,
    Minus,
    // Audio.
    Volume,
    Mute,
    // Settings drawer entries.
    Profile,
    Server,
    Appearance,
    Memory,
    Plugins,
    // Account transfer.
    Qr,
}

/// Every glyph of the set, in declaration order. Tests compare this registry
/// against the enum, so adding a variant without listing it here fails a test
/// (and the `match` in [`paint`] has no wildcard arm either).
pub const ALL: [Icon; 31] = [
    Icon::Back,
    Icon::More,
    Icon::Pencil,
    Icon::Close,
    Icon::Plus,
    Icon::Menu,
    Icon::Minimize,
    Icon::Maximize,
    Icon::Restore,
    Icon::Send,
    Icon::Attach,
    Icon::Play,
    Icon::Pause,
    Icon::Download,
    Icon::Refresh,
    Icon::RotateCcw,
    Icon::RotateCw,
    Icon::ChevronDown,
    Icon::ChevronLeft,
    Icon::ChevronRight,
    Icon::Alert,
    Icon::Check,
    Icon::Minus,
    Icon::Volume,
    Icon::Mute,
    Icon::Profile,
    Icon::Server,
    Icon::Appearance,
    Icon::Memory,
    Icon::Plugins,
    Icon::Qr,
];

/// Renders `glyph` as vector geometry in a `size` × `size` square.
///
/// `color` is the fill/stroke colour (`theme.colors.x.rgba()`), `size` the side
/// of the square box in pixels. The glyph is centred inside the box, so the
/// caller only positions the box (usually inside a flex button that centres its
/// children).
pub fn icon(glyph: Icon, color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint(glyph, bounds, color, window),
    )
    .size(px(size))
    .flex_shrink_0()
}

/// Maps the 24×24 design grid onto a square paint box.
struct Grid {
    origin_x: f32,
    origin_y: f32,
    unit: f32,
    /// Stroke weight of the glyph being painted, in grid units.
    stroke: f32,
}

impl Grid {
    /// Grid point to window pixels.
    fn at(&self, x: f32, y: f32) -> Point<Pixels> {
        point(
            px(self.origin_x + x * self.unit),
            px(self.origin_y + y * self.unit),
        )
    }

    /// Grid lengths to arc radii in pixels.
    fn radii(&self, x: f32, y: f32) -> Point<Pixels> {
        point(px(x * self.unit), px(y * self.unit))
    }

    /// Stroke weight in pixels: the glyph's weight on the grid, never below
    /// [`MIN_STROKE`].
    fn thickness(&self) -> Pixels {
        px((self.stroke * self.unit).max(MIN_STROKE))
    }

    /// Grid rectangle in window pixels.
    fn rect(&self, x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(
            self.at(x, y),
            gpui::size(px(width * self.unit), px(height * self.unit)),
        )
    }
}

/// Strokes one path with the shared weight and paints it.
fn stroke(g: &Grid, color: Rgba, window: &mut Window, draw: impl FnOnce(&mut PathBuilder)) {
    let mut builder = PathBuilder::stroke(g.thickness());
    draw(&mut builder);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Fills one path and paints it.
fn filled(color: Rgba, window: &mut Window, draw: impl FnOnce(&mut PathBuilder)) {
    let mut builder = PathBuilder::fill();
    draw(&mut builder);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Filled rounded bar: the cheap quad primitive behind plus/menu/minimise,
/// pause bars and the volume body.
fn bar(g: &Grid, color: Rgba, window: &mut Window, x: f32, y: f32, w: f32, h: f32, r: f32) {
    window.paint_quad(fill(g.rect(x, y, w, h), color).corner_radii(px(r * g.unit)));
}

/// Adds a closed polygon that approximates a circle on the grid. `PathBuilder`
/// has no circle primitive, and 12–20 segments already read as round at icon
/// sizes (`stroke` and `filled` both accept closed polygons). Points are fed
/// straight into the builder: painting must not allocate.
fn circle(path: &mut PathBuilder, g: &Grid, cx: f32, cy: f32, r: f32, segments: usize) {
    for step in 0..segments {
        let angle = step as f32 / segments as f32 * std::f32::consts::TAU;
        let at = g.at(cx + r * angle.cos(), cy + r * angle.sin());
        if step == 0 {
            path.move_to(at);
        } else {
            path.line_to(at);
        }
    }
    path.close();
}

/// Adds a rounded-rectangle outline traced clockwise from the top-left corner.
fn rounded_rect(path: &mut PathBuilder, g: &Grid, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let radii = g.radii(r, r);
    path.move_to(g.at(x + r, y));
    path.line_to(g.at(x + w - r, y));
    path.arc_to(radii, px(0.0), false, true, g.at(x + w, y + r));
    path.line_to(g.at(x + w, y + h - r));
    path.arc_to(radii, px(0.0), false, true, g.at(x + w - r, y + h));
    path.line_to(g.at(x + r, y + h));
    path.arc_to(radii, px(0.0), false, true, g.at(x, y + h - r));
    path.line_to(g.at(x, y + r));
    path.arc_to(radii, px(0.0), false, true, g.at(x + r, y));
}

/// Strokes an open or closed polyline through the given grid points.
fn polyline(g: &Grid, color: Rgba, window: &mut Window, points: &[(f32, f32)]) {
    stroke(g, color, window, |path| {
        let mut iter = points.iter();
        if let Some(&(x, y)) = iter.next() {
            path.move_to(g.at(x, y));
        }
        for &(x, y) in iter {
            path.line_to(g.at(x, y));
        }
    });
}

/// Circular arrow for the media-viewer quarter-turn buttons: three quarters of
/// a circle plus a tangent arrow head at the open end.
fn rotate(g: &Grid, color: Rgba, window: &mut Window, clockwise: bool) {
    let center = 12.0_f32;
    let radius = 7.2_f32;
    let on_circle = |degrees: f32| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        (center + radius * cos, center + radius * sin)
    };
    let (start, end) = if clockwise {
        (135.0_f32, 45.0_f32)
    } else {
        (45.0_f32, 135.0_f32)
    };
    let (start_x, start_y) = on_circle(start);
    let (end_x, end_y) = on_circle(end);
    stroke(g, color, window, |path| {
        path.move_to(g.at(start_x, start_y));
        path.arc_to(
            g.radii(radius, radius),
            px(0.0),
            true,
            clockwise,
            g.at(end_x, end_y),
        );

        // Tangent of the arc at its open end, pointing in the rotation
        // direction.
        let (sin, cos) = end.to_radians().sin_cos();
        let (dir_x, dir_y) = if clockwise { (-sin, cos) } else { (sin, -cos) };
        let length = GRID * 0.16;
        let back = (end_x - dir_x * length, end_y - dir_y * length);
        let half = GRID * 0.09;
        path.move_to(g.at(back.0 - dir_y * half, back.1 + dir_x * half));
        path.line_to(g.at(end_x, end_y));
        path.line_to(g.at(back.0 + dir_y * half, back.1 - dir_x * half));
    });
}

/// Speaker cone with sound waves or a mute slash.
fn speaker(g: &Grid, color: Rgba, window: &mut Window, muted: bool) {
    bar(g, color, window, 3.84, 9.6, 3.36, 4.8, 0.4);
    filled(color, window, |path| {
        path.move_to(g.at(7.2, 8.64));
        path.line_to(g.at(12.96, 4.32));
        path.line_to(g.at(12.96, 19.68));
        path.line_to(g.at(7.2, 15.36));
        path.close();
    });
    if muted {
        polyline(g, color, window, &[(14.88, 7.2), (21.12, 16.8)]);
    } else {
        stroke(g, color, window, |path| {
            path.move_to(g.at(15.36, 9.12));
            path.line_to(g.at(17.28, 12.0));
            path.line_to(g.at(15.36, 14.88));
            path.move_to(g.at(18.24, 7.2));
            path.line_to(g.at(20.64, 12.0));
            path.line_to(g.at(18.24, 16.8));
        });
    }
}

/// Paints one glyph into `bounds`.
fn paint(glyph: Icon, bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let side = width.min(height);
    if side <= 0.0 {
        return;
    }
    let g = Grid {
        origin_x: f32::from(bounds.left()) + (width - side) / 2.0,
        origin_y: f32::from(bounds.top()) + (height - side) / 2.0,
        unit: side / GRID,
        stroke: match glyph {
            Icon::ChevronDown | Icon::ChevronLeft | Icon::ChevronRight => CHEVRON_STROKE,
            _ => STROKE,
        },
    };

    match glyph {
        Icon::Back => stroke(&g, color, window, |path| {
            path.move_to(g.at(19.0, 12.0));
            path.line_to(g.at(5.0, 12.0));
            path.move_to(g.at(12.0, 19.0));
            path.line_to(g.at(5.0, 12.0));
            path.line_to(g.at(12.0, 5.0));
        }),
        Icon::More => filled(color, window, |path| {
            for cx in [5.0_f32, 12.0, 19.0] {
                circle(path, &g, cx, 12.0, 2.0, 14);
            }
        }),
        Icon::Pencil => filled(color, window, |path| {
            // Nib at the bottom-left, shaft and eraser end up-right. The
            // outline is 14.4×14.4 around the optical centre (12, 12), so it
            // sits level with the round and bar glyphs next to it.
            path.move_to(g.at(6.4, 14.8));
            path.line_to(g.at(16.4, 4.8));
            path.line_to(g.at(19.2, 7.6));
            path.line_to(g.at(9.2, 17.6));
            path.line_to(g.at(4.8, 19.2));
            path.close();
        }),
        Icon::Close => stroke(&g, color, window, |path| {
            path.move_to(g.at(6.0, 6.0));
            path.line_to(g.at(18.0, 18.0));
            path.move_to(g.at(18.0, 6.0));
            path.line_to(g.at(6.0, 18.0));
        }),
        Icon::Plus => {
            bar(&g, color, window, 4.0, 11.0, 16.0, 2.0, 1.0);
            bar(&g, color, window, 11.0, 4.0, 2.0, 16.0, 1.0);
        }
        Icon::Menu => {
            for top in [5.5_f32, 11.0, 16.5] {
                bar(&g, color, window, 4.0, top, 16.0, 2.0, 1.0);
            }
        }
        Icon::Minimize => bar(&g, color, window, 5.0, 16.0, 14.0, 2.0, 1.0),
        Icon::Maximize => stroke(&g, color, window, |path| {
            rounded_rect(path, &g, 5.0, 5.0, 14.0, 14.0, 1.2);
        }),
        Icon::Restore => stroke(&g, color, window, |path| {
            // Front square plus the visible L-shaped remainder of the square
            // tucked behind it.
            rounded_rect(path, &g, 9.0, 4.0, 11.0, 11.0, 1.4);
            path.move_to(g.at(9.0, 9.0));
            path.line_to(g.at(4.0, 9.0));
            path.line_to(g.at(4.0, 20.0));
            path.line_to(g.at(15.0, 20.0));
            path.line_to(g.at(15.0, 15.0));
        }),
        Icon::Send => filled(color, window, |path| {
            // Nose on the right, two swept wings and a notched tail.
            path.move_to(g.at(22.5, 12.0));
            path.line_to(g.at(2.0, 2.5));
            path.line_to(g.at(9.0, 12.0));
            path.line_to(g.at(2.0, 21.5));
            path.close();
        }),
        Icon::Attach => stroke(&g, color, window, |path| {
            // One continuous wire: wide bottom turn, narrow top turn, inner
            // hook.
            path.move_to(g.at(17.28, 4.8));
            path.line_to(g.at(17.28, 14.88));
            path.arc_to(g.radii(5.52, 5.52), px(0.0), false, true, g.at(6.72, 14.88));
            path.line_to(g.at(6.72, 6.72));
            path.arc_to(g.radii(3.84, 3.84), px(0.0), false, true, g.at(13.92, 6.72));
            path.line_to(g.at(13.92, 12.96));
            path.arc_to(g.radii(2.4, 2.4), px(0.0), false, true, g.at(9.6, 12.96));
            path.line_to(g.at(9.6, 8.16));
        }),
        Icon::Play => filled(color, window, |path| {
            path.move_to(g.at(7.0, 4.5));
            path.line_to(g.at(20.0, 12.0));
            path.line_to(g.at(7.0, 19.5));
            path.close();
        }),
        Icon::Pause => {
            bar(&g, color, window, 6.0, 5.0, 4.0, 14.0, 1.0);
            bar(&g, color, window, 14.0, 5.0, 4.0, 14.0, 1.0);
        }
        Icon::Download => stroke(&g, color, window, |path| {
            // Shaft and head into a tray.
            path.move_to(g.at(12.0, 3.5));
            path.line_to(g.at(12.0, 15.0));
            path.move_to(g.at(6.5, 9.5));
            path.line_to(g.at(12.0, 15.0));
            path.line_to(g.at(17.5, 9.5));
            path.move_to(g.at(4.0, 14.5));
            path.line_to(g.at(4.0, 20.0));
            path.line_to(g.at(20.0, 20.0));
            path.line_to(g.at(20.0, 14.5));
        }),
        Icon::Refresh => {
            let radius = 7.2_f32;
            let on_circle = |degrees: f32| {
                let (sin, cos) = degrees.to_radians().sin_cos();
                (12.0 + radius * cos, 12.0 + radius * sin)
            };
            let (start_x, start_y) = on_circle(315.0);
            let (end_x, end_y) = on_circle(270.0);
            stroke(&g, color, window, |path| {
                path.move_to(g.at(start_x, start_y));
                path.arc_to(
                    g.radii(radius, radius),
                    px(0.0),
                    true,
                    true,
                    g.at(end_x, end_y),
                );
                // Head at the arc's open end, pointing clockwise (right).
                path.move_to(g.at(end_x - 2.6, end_y - 2.6));
                path.line_to(g.at(end_x, end_y));
                path.line_to(g.at(end_x - 2.6, end_y + 2.6));
            });
        }
        Icon::RotateCcw => rotate(&g, color, window, false),
        Icon::RotateCw => rotate(&g, color, window, true),
        Icon::ChevronDown => polyline(&g, color, window, &[(6.0, 9.0), (12.0, 15.0), (18.0, 9.0)]),
        Icon::ChevronLeft => polyline(&g, color, window, &[(15.0, 6.0), (9.0, 12.0), (15.0, 18.0)]),
        Icon::ChevronRight => polyline(&g, color, window, &[(9.0, 6.0), (15.0, 12.0), (9.0, 18.0)]),
        Icon::Alert => {
            // Mitre joins at the base corners reach ~1.6 grid units past the
            // vertex, so the base stops at 3/21 to stay inside the 0..24 box.
            stroke(&g, color, window, |path| {
                path.move_to(g.at(12.0, 3.5));
                path.line_to(g.at(21.0, 20.0));
                path.line_to(g.at(3.0, 20.0));
                path.close();
                path.move_to(g.at(12.0, 9.5));
                path.line_to(g.at(12.0, 14.5));
            });
            filled(color, window, |path| {
                circle(path, &g, 12.0, 17.2, 1.0, 12);
            });
        }
        Icon::Check => polyline(&g, color, window, &[(5.0, 12.5), (10.0, 17.5), (19.0, 7.0)]),
        Icon::Minus => bar(&g, color, window, 5.0, 11.0, 14.0, 2.0, 1.0),
        Icon::Volume => speaker(&g, color, window, false),
        Icon::Mute => speaker(&g, color, window, true),
        Icon::Profile => stroke(&g, color, window, |path| {
            circle(path, &g, 12.0, 8.2, 3.6, 16);
            path.move_to(g.at(4.6, 20.0));
            path.cubic_bezier_to(g.at(12.0, 14.0), g.at(4.6, 16.4), g.at(7.9, 14.0));
            path.cubic_bezier_to(g.at(19.4, 20.0), g.at(16.1, 14.0), g.at(19.4, 16.4));
        }),
        Icon::Server => stroke(&g, color, window, |path| {
            rounded_rect(path, &g, 4.5, 4.5, 15.0, 5.5, 1.5);
            rounded_rect(path, &g, 4.5, 14.0, 15.0, 5.5, 1.5);
        }),
        Icon::Appearance => stroke(&g, color, window, |path| {
            // Gear: outer ring, eight teeth, hub.
            circle(path, &g, 12.0, 12.0, 4.6, 20);
            for tooth in 0..8 {
                let angle = tooth as f32 * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = angle.sin_cos();
                path.move_to(g.at(12.0 + 5.6 * cos, 12.0 + 5.6 * sin));
                path.line_to(g.at(12.0 + 8.0 * cos, 12.0 + 8.0 * sin));
            }
            circle(path, &g, 12.0, 12.0, 1.7, 12);
        }),
        Icon::Memory => stroke(&g, color, window, |path| {
            // Chip body with two pins per side.
            rounded_rect(path, &g, 6.5, 6.5, 11.0, 11.0, 2.0);
            for x in [9.5_f32, 14.5] {
                path.move_to(g.at(x, 3.0));
                path.line_to(g.at(x, 6.5));
                path.move_to(g.at(x, 17.5));
                path.line_to(g.at(x, 21.0));
            }
            for y in [9.5_f32, 14.5] {
                path.move_to(g.at(3.0, y));
                path.line_to(g.at(6.5, y));
                path.move_to(g.at(17.5, y));
                path.line_to(g.at(21.0, y));
            }
        }),
        Icon::Plugins => stroke(&g, color, window, |path| {
            // Plug: two prongs, body and a short cord below.
            for x in [9.5_f32, 14.5] {
                path.move_to(g.at(x, 3.8));
                path.line_to(g.at(x, 8.5));
            }
            rounded_rect(path, &g, 6.5, 8.5, 11.0, 6.0, 1.8);
            path.move_to(g.at(12.0, 14.5));
            path.line_to(g.at(12.0, 20.5));
        }),
        Icon::Qr => {
            // Finder squares and three data modules: reads as a code rather
            // than a generic "share" arrow.
            let at = |x: f32, y: f32| g.at(GRID * x, GRID * y);
            stroke(&g, color, window, |path| {
                for (x, y) in [(0.08_f32, 0.08_f32), (0.56, 0.08), (0.08, 0.56)] {
                    path.move_to(at(x, y));
                    path.line_to(at(x + 0.36, y));
                    path.line_to(at(x + 0.36, y + 0.36));
                    path.line_to(at(x, y + 0.36));
                    path.close();
                }
            });
            filled(color, window, |path| {
                let cell = 0.14;
                for (x, y) in [(0.56_f32, 0.56_f32), (0.74, 0.56), (0.56, 0.74)] {
                    path.move_to(at(x, y));
                    path.line_to(at(x + cell, y));
                    path.line_to(at(x + cell, y + cell));
                    path.line_to(at(x, y + cell));
                    path.close();
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::{EnumCount, VariantArray};

    #[test]
    fn registry_matches_the_enum() {
        // The registry, the enum and the `match` in `paint` (no wildcard arm)
        // must agree: a new variant that is not drawn fails to compile, one
        // missing from `ALL` (or listed twice) fails here.
        assert_eq!(ALL.len(), Icon::COUNT);
        let registry: std::collections::HashSet<_> = ALL.iter().copied().collect();
        let variants: std::collections::HashSet<_> = Icon::VARIANTS.iter().copied().collect();
        assert_eq!(registry, variants);
    }
}
