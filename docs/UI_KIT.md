# Client UI kit: theme v2, kit components, icons

Status: **landed** (client UI modernization batch, January 2027). Source of
truth is the code: `src/client/theme.rs`, `src/client/widgets/kit/**`,
`src/client/widgets/icons.rs`. Frame-cost rules behind these components are in
[`docs/PERFORMANCE.md`](PERFORMANCE.md) (§7.22, §7.24, §8).

## 1. Theme v2

A theme file (`themes/<name>.json`) holds `name`, `style`, `colors` and
`metrics`. Unknown fields are ignored, missing fields get defaults.

### Colour tokens (32)

The 19 legacy tokens keep their names and order:
`window_background`, `top_bar`, `rail`, `chat_list`, `chat`, `input`,
`message_own`, `message_other`, `text_primary`, `text_secondary`, `text_muted`,
`accent`, `accent_hover`, `hover`, `selected`, `divider`, `danger`, `success`,
`warning`.

The 13 v2 semantic tokens:

| token | role |
| --- | --- |
| `surface` | elevated card/dialog/popup background (`theme.panel_bg()` applies the style alpha) |
| `surface_alt` | inset/secondary surface: chips, nested cards, secondary buttons |
| `border` | card/control outline (`theme.border()` adjusts it per style) |
| `accent_pressed` | accent while pressed |
| `accent_soft` | tinted accent background for chips, selection, soft badges |
| `on_accent` | text/icons painted on an accent fill |
| `message_own_text` | text on an own-message bubble |
| `overlay_scrim` | modal scrim, includes its own alpha |
| `focus_ring` | focus outline around keyboard-focused controls |
| `danger_soft` / `success_soft` / `warning_soft` | tinted backgrounds behind status text/badges |
| `shadow` | depth token color |

`ThemeColors::entries()` lists all 32 in a stable order grouped by role
(`COLOR_GROUPS`: Поверхности / Текст / Акценты / Сообщения / Статусы); the
theme editor's row ids (`theme-color-{index}`) are index-based, so the order is
part of the contract. `color_mut(index)`, `color_index(key)` and
`color_label(key)` address the same order.

### Styles (3)

`ThemeStyle` = `Calm` (default) / `Glass` / `Compact`, persisted as
`calm` / `glass` / `compact`. Missing or unknown style parses to `Calm` (with a
warning from `load_or_create`), never fails the whole file.

| style | surfaces | metrics |
| --- | --- | --- |
| `Calm` | opaque | the `ThemeMetrics::default()` values |
| `Glass` | translucent panels (`surface_alpha = 0.86`), lighter borders; **no blur** — opacity + borders only, so the GPU cost stays a plain quad | larger radius (16), spacing 12/8, control height 36 |
| `Compact` | opaque, higher-contrast borders | tighter metrics: top bar 32, spacing 8/4, radius 6, control height 28, fonts 13/11/15, avatar 34 |

Style helpers on `Theme`: `is_glass()`, `is_compact()`, `surface_alpha()`,
`panel_bg()`, `overlay()` (Calm = scrim, Glass ×0.92 alpha, Compact +0.08),
`border()` (Calm = token, Glass mix 30 % toward `text_primary`, Compact 50 %),
`shadow()`, `radius()`, `control_radius()` (0.75 × radius clamped to half the
control height), `control_height()` (min 20), `focus_ring()`.

### Metrics (12)

`top_bar_height`, `chat_header_height`, `status_bar_height`,
`message_input_height`, `control_height` (v2, default 34), `spacing`,
`small_spacing`, `corner_radius`, `font_size`, `small_font_size`,
`title_font_size`, `avatar_size`. All are clamped in `ThemeMetrics::normalize`
and scaled by `appearance.ui_scale` (`Theme::scaled`).

### Presets (5)

`ThemePreset`: `SlateDark` (default, "Tamuco Slate"), `Midnight`, `Graphite`,
`PaperLight`, `MistLight` — three dark, then two light. Each preset's accent
family equals one `AccentChoice`, so the accent chips highlight it.
`ThemePreset::theme()` is style-independent (`Calm` metrics);
`Theme::apply_preset` keeps the currently selected style.

### Accents (7)

`AccentChoice`: `Slate` (default), `Teal`, `Violet`, `Rose`, `Amber`, `Green`,
`Sky`. Each has a dark and a light 8-slot palette
(`AccentPalette`: `accent`, `hover`, `pressed`, `soft`, `on_accent`, `focus`,
`own`, `own_text`). `ThemeColors::apply_accent` picks the polarity with
`is_dark()` (luminance of `chat`) and rewrites the whole accent family
(`accent`, `accent_hover`, `accent_pressed`, `accent_soft`, `on_accent`,
`focus_ring`, `message_own`, `message_own_text`) together.

### Legacy files and migration

- Old files load unchanged. Missing v2 tokens are derived from the colours the
  file does have (`ThemeColorsRaw` → `From`), using `mix` / `readable_on`, so a
  legacy light theme still gets light cards, borders and readable ink.
- The exact stock file earlier releases auto-created (no `style`, name
  `"Tamuco Dark"`, all 19 colours and 11 metrics at the old defaults) is
  recognized by `is_legacy_stock_theme` and migrated **once** to the built-in
  `Tamuco Slate` default, saved atomically. A customized legacy file is never
  rewritten; it keeps the user's colours with derived v2 tokens.
- `Theme::apply_style` resets the style-owned metrics to the new style's
  defaults only while the current metrics still match a style default. Metrics
  customized with the editor sliders survive a style change; colours are always
  preserved.
- Colours are hex text plus a cached parsed `Rgba` (`HexColor`,
  `#[serde(from = "String", into = "String")]`), accepted forms `#RGB`, `#RGBA`,
  `#RRGGBB`, `#RRGGBBAA` (with or without `#`). An unparsable colour keeps a
  fallback and produces a load warning. `parse_hex_color` rejects non-ASCII
  input up front (returns `None`) before slicing by byte length, so a multi-byte
  character in a theme file cannot slice through a char and abort the load; it
  falls back with a warning instead.

## 2. Kit components (`src/client/widgets/kit/**`)

| module | components |
| --- | --- |
| `button.rs` | `Button` (`ButtonVariant` Primary/Secondary/Ghost/Danger, `ButtonSize` Sm/Md/Lg, `disabled`, `leading`/`trailing` slots, `full_width`, `width`, `on_click`), `IconButton` (square, `child` for an icon, `label` fallback) |
| `surface.rs` | `Card` (`selected` accent outline, `on_click`, padding/gap override), `ListRow` (leading + title/subtitle + trailing, `selected`, `on_click`), `Badge` + `BadgeTone` (Neutral/Accent/Success/Warning/Danger), `SectionHeader`, `section_caption`, `divider` / `Divider` |
| `controls.rs` | `SettingRow`, `Chip` (optional `swatch` dot), `SegmentedControl<T>` (one-of-N), `Switch`, `Checkbox`, `Slider`, `ProgressBar`, `Spinner` (reserved), plus `change_handler` / `slider_change` / `commit_handler` |
| `modal.rs` | `Modal` — full-window scrim + centered scrollable panel with title row, close slot, body, footer, `on_backdrop` |
| `mod.rs` | `KitStyle` snapshot, `TRANSPARENT`, re-exports |

Interactive state ladder: rest on `surface_alt` (or `accent` when selected),
hover on `hover` / `accent_hover`, pressed on `selected` / `accent_pressed`, ink
on an accent fill uses `on_accent`. Disabled controls drop their handler and
paint `text_muted`.

### Usage rules

- **`KitStyle` is a `Copy` snapshot.** `KitStyle::from_theme(theme)` copies every
  token as `Rgba` plus the resolved metrics and `glass`/`compact` flags. Build it
  once per frame (`let kit = KitStyle::from_theme(theme);`) and pass it to
  `with_kit` / `from_kit` / `from_kit_variant` constructors when a screen renders
  many widgets. Widgets never hold or clone a `Theme` and never parse a hex string
  while painting. `new(...)` constructors take `&Theme` and snapshot internally.
- **Modal panel width is constant.** `Modal::new(scroll_id, close_id, theme,
  panel_width, appear)` takes the width from the caller; the appear animation
  changes only `.opacity(appear)`, a `.mt(px((1.0 - appear) * 14.0))` offset and
  the scrim alpha. Never tween the width: it changes `wrap_width` every frame
  and misses the line-layout cache for all text in the panel. Caller supplies
  both element ids so two overlays rendered during a transition never collide.
- **Mouse-down propagation.** The `Modal` panel stops propagation on left
  mouse-down (`cx.stop_propagation()`), so `on_backdrop` fires only for presses
  outside the panel (used to dismiss a focused text input and the soft
  keyboard). A hand-built panel (for example the chat-info panel, which keeps
  its own scrolling layout) must do the same — it uses `.occlude()` plus its own
  backdrop handler.
- **Slider preview vs persist.** `Slider::on_change(fraction, window, cx)` fires
  on press and on every drag sample — use it for cheap live preview
  (`MainView::preview_theme_edit`: no disk write). `Slider::on_commit(window, cx)`
  fires exactly once when the gesture ends (mouse up, release outside the window
  / pointer loss, touch end or cancel) — persistence belongs here
  (`MainView::commit_theme_edit` → `persist()`, which writes the JSON only when
  it differs from the last saved text). Wrap view methods with
  `change_handler(cx, ..)` / `slider_change(cx, ..)` / `commit_handler(cx, ..)`.
  The drag state lives in a thread-local map keyed by `ElementId` holding `Weak`
  references (GPUI clears window mouse listeners every frame and the rendered
  frame keeps the strong `Rc`s alive), so a remounted slider starts clean.
  The slider track, fill and thumb are painted with `paint_quad` (no path pass).
  Both callbacks work on their own: drag listeners are installed when **either**
  one is set, so a commit-only slider (`on_commit` with no `on_change`) is live
  and fires once per gesture on release / cancel / pointer loss, while an
  `on_change`-only slider previews continuously without persisting.
- **Row ids and labels.** `ListRow`/`Chip`/`SegmentedControl`/`Card` need stable
  element ids; derive them from the data, not from a frame counter. Labels are
  user-facing Russian strings.
- **Reserved widgets.** `Spinner` is the only reserved component still marked
  `#[allow(dead_code)]`. `Switch` and `Checkbox` are used by the chat-info page
  (notification and permission rows, `new(...)` constructors) and `ProgressBar`
  by the updater section (`with_kit`); none of them carries a `dead_code`
  exemption.

## 3. Vector icons (`src/client/widgets/icons.rs`)

`Icon` is an enum of 31 glyphs drawn as vector geometry (`canvas` +
`PathBuilder` meshes and rounded quads) on one 24×24 design grid with a shared
stroke weight. No glyph fonts, no Unicode symbols, no div-built icons and no
SVG/image assets, so a glyph renders pixel-identically on desktop and Android
(the bundled Android fonts lack arrows and dingbats, and a text glyph sits on
the font's line box instead of the optical centre).

```rust
use crate::client::widgets::icons::{Icon, icon};

div().child(icon(Icon::Send, theme.colors.text_primary.rgba(), 18.0));
```

- `icon(glyph: Icon, color: Rgba, size: f32) -> impl IntoElement` returns a
  `size × size` square that does not shrink in a flex row. Callers own the
  surrounding button, its id, hover state and click target (typically
  `IconButton::child` or `Button::leading`).
- Groups: chrome (`Back`, `More`, `Pencil`, `Close`, `Plus`, `Menu`, `Minimize`,
  `Maximize`, `Restore`), chat/media (`Send`, `Attach`, `Play`, `Pause`,
  `Download`, `Refresh`, `RotateCcw`, `RotateCw`, `ChevronDown`, `ChevronLeft`,
  `ChevronRight`, `Alert`), selection marks (`Check`, `Minus`), audio (`Volume`,
  `Mute`), settings drawer (`Profile`, `Server`, `Appearance`, `Memory`,
  `Plugins`), account (`Qr`).
- Stroke: `STROKE = 2.0` grid units (≈1.5 px at the 18 px chrome size, 2 px at
  24 px), floored at `MIN_STROKE = 1.6` px; chevrons use `CHEVRON_STROKE = 2.6`
  because their wedge is narrow and they sit over video.
- Cost: quad-only glyphs (`Plus`, `Menu`, `Minimize`, `Pause`, `Minus`, the
  volume body) are 1–3 `paint_quad` calls; outline/filled glyphs build a
  `PathBuilder` path that is tessellated again every frame (no per-glyph cache
  yet — a cache keyed by `(Icon, size)` is a possible later optimisation).
  Nothing allocates in layout, reads the theme or builds a `Vec` in the paint
  closure.

### Adding a glyph

1. Add the variant to `Icon` (plain semantics — no colour or size in the name).
2. Append it to `ALL: [Icon; 31]` in declaration order (update the array length).
3. Add a `match` arm in `paint` (it has no wildcard arm, so the compiler
   enforces it).
4. Draw on the 24×24 grid via the `Grid` helpers (`stroke`, `filled`, `bar`,
   `circle`, `rounded_rect`, `polyline`, `speaker`) — reuse an existing helper
   over hand-rolled paths.
5. Delete variants that lose their last call site; the enum must not carry dead
   icons. The unit test `registry_matches_the_enum` compares `ALL` against
   `Icon::COUNT` / `Icon::VARIANTS`, so a drifting list fails the build's tests.

### Non-icon canvases (stay where they are)

The icon module owns *every* icon in `src/client`, but data and gesture canvases
are not icons and remain hand-painted: QR code (`account_transfer.rs`), sliders
and their thumbs (`widgets/kit/controls.rs`, media timeline and audio seek in
`media_viewer/controls.rs`, `chat/attachments.rs`), upload/audio progress rings
(`chat/composer.rs`, `chat/attachments.rs`), the pending spinner
(`chat/messages.rs`), the caret and selection (`widgets/text_input/field.rs`,
long-press/selection canvas in `chat/messages.rs`) and gesture zones (drawer
swipe in `chatlist.rs`, viewer pan in `media_viewer/render.rs`). Do not paint an
ad-hoc icon canvas and do not use Unicode glyphs as icons.

## 4. Performance rules for UI code

See `docs/PERFORMANCE.md` (§7.22, §7.24) for the measurements behind these.

- **No `Theme::clone()` per frame** — take `&Theme` and copy the tokens you paint
  with (`KitStyle`, `FieldStyle`), or read `.rgba()` from the cached `HexColor`.
- **No hex parsing per frame** — `HexColor` keeps its parsed `Rgba`; any other
  cached colour (theme editor swatches, preset swatches, accent dots) is parsed
  on edit, never while painting.
- **No `format!`/`to_string()` per row per frame** — memoize labels, element ids
  and value text: cached `SharedString`s in the theme draft, bounded
  thread-local caches in the message list (row ids 256 entries, time labels 256
  entries, wrapped-width cache hash-bucketed with borrowed lookup).
- **Bounded caches** — every thread-local cache has a size cap and clears or
  prunes (subtitle cache 4096 entries, row-id/time-label caches 256, the slider
  drag map keeps `Weak` refs and prunes dead entries).
- **Constant modal width and constant top-bar height.** Appear animations tween
  opacity plus a 14 px offset only. On mobile the top bar keeps a constant height
  during the chat slide and is dropped once `chat_slide >= 1.0` instead of
  shrinking frame by frame.
- **Snapshot, don't copy, per-frame collections** — message-list rows take `Arc`
  snapshots of pending queue, chats and audio state; the server statuses list is
  read once per frame (`net.statuses()` returns a cached `Arc<[ServerStatus]>`).
- **Cheap state probes** — query the mutex-guarded progress value first and the
  rarely-true flags second (`sync_upload_animations`); animate a ring only while
  it is actually animating (`request_animation_frame`).
- **Persist on commit, not on drag** — slider previews go through the in-memory
  preview path; disk writes happen once per gesture.

## 5. Where the kit is used

Every screen, dialog, menu, chat and media-viewer render module builds from the
kit and/or the shared icon set:

- settings: `frames/settings/{page,appearance,memory,plugins,theme}.rs`;
- dialogs/overlays: `frames/{settings/page,servers,account_dialog,account_transfer,recovery_dialog,chat_dialog,chat_info}.rs`,
  `frames/server_dialog/{render,widgets}.rs`;
- drawer/menus: `frames/menu/{drawer,rows,account,updates}.rs`;
- chat: `frames/chat.rs`, `frames/chat/{messages,composer,attachments}.rs`,
  `frames/chatlist.rs`;
- chrome/main: `frames/main/render.rs`, `frames/compact.rs`,
  `widgets/topbar.rs`;
- media viewer: `frames/media_viewer/controls.rs` (transport and rotation
  buttons use `Icon`).

The theme editor draft (`frames/settings/theme.rs`) keeps the unscaled theme,
keeps cached rows/labels/swatches and writes through the JSON-diff `persist`
(no write when the serialized theme is unchanged, and opening the page writes
nothing). Slider drags preview through `MainView::preview_theme_edit` and save
once on release through `MainView::commit_theme_edit`.

## 6. Not done yet

- No on-device visual verification of the three styles, five presets and seven
  accents (contrast is unit-tested, appearance is not eyeballed on the phone).
- The renderer's headless pixel-equivalence tests for the `RoundedSolid` /
  `BorderSolid` pipelines are `cfg(target_os = "linux")` and have not been run
  yet.
- `gpui-pre` is still pinned to 0.3.12; the 0.3.13–0.3.16 upgrades (including a
  `PathBuilder` API break) are a separate change.
- A per-glyph vector cache keyed by `(Icon, size)` is not implemented.
