# Client UI kit: theme v2, kit components, icons

Status: **landed** (client UI modernization batch, January 2027). Source of
truth is the code: `src/client/theme.rs`, `src/client/widgets/kit/**`,
`src/client/widgets/icons.rs` (and, for the attachment bottom sheet,
`src/client/frames/chat/attach_sheet.rs`). Frame-cost rules behind these
components are in [`docs/PERFORMANCE.md`](PERFORMANCE.md) (§7.22, §7.24, §8).

## 1. Theme v2

A theme file (`themes/<name>.json`) holds `name`, `style`, `colors`,
`metrics` and the two Glass parameters `glass_opacity` / `glass_matte`.
Unknown fields are ignored, missing fields get defaults.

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
| `Calm` | opaque (`glass_opacity = 1.0`, `glass_matte = 0.0`) | the `ThemeMetrics::default()` values |
| `Glass` | translucent panels (`surface_alpha() = glass_opacity`, default `0.80`, range `0.40..=1.0`) with the matte tint (`glass_matte`, default `0.50`, `0.0..=1.0`); lighter borders and a softer shadow; **no blur and no grain** — opacity, a milky tint, a lighter border sheen and a softened shadow only, so the GPU cost stays a plain quad | larger radius (16), spacing 12/8, control height 36 |
| `Compact` | opaque, higher-contrast borders (`glass_opacity = 1.0`, `glass_matte = 0.0`) | tighter metrics: top bar 32, spacing 8/4, radius 6, control height 28, fonts 13/11/15, avatar 34 |

Style helpers on `Theme`:

- `is_glass()`, `is_compact()`.
- `surface_alpha()` — `glass_opacity` clamped to `0.40..=1.0` for `Glass`,
  always `1.0` for `Calm` / `Compact` (non-Glass styles ignore the field).
- `matte()` — `glass_matte` clamped to `0.0..=1.0` for `Glass`, always `0.0`
  for the other styles.
- `frost()` — the milky tint the matte mixes toward: near-white `(0.94, 0.96,
  1.0)` on dark themes, cool haze `(0.90, 0.93, 0.98)` on light themes.
- `panel_bg()` — `colors.surface` mixed toward `frost()` by `matte * 0.30`
  (private `frosted()`), then its alpha is multiplied by `surface_alpha()`.
- `surface_alt()` — `colors.surface_alt` with the same matte tint; the token's
  own alpha is kept (chips and inset tiles stay readable on a translucent
  panel).
- `overlay()` — Calm = scrim; Glass = `scrim.a * (0.60 + 0.40 * surface_alpha)`;
  Compact = `scrim.a + 0.08`; alpha clamped to `0..=1`.
- `border()` — Calm = token; Compact = 50 % mix toward `text_primary`; Glass =
  30 % mix toward `text_primary`, then (when `matte > 0`) mixed toward
  `frost()` by `matte * 0.35` with its alpha raised by `matte * 0.20`.
- `shadow()` — the `shadow` token with its alpha multiplied by
  `1.0 - 0.40 * matte`.
- `radius()`, `control_radius()` (0.75 × radius clamped to half the control
  height), `control_height()` (min 20), `focus_ring()`.

### Glass parameters (2)

`glass_opacity` (`0.40..=1.0`, `1.0` = opaque) and `glass_matte`
(`0.0..=1.0`) are persisted theme fields.

- **Defaults per style:** `Glass` = `0.80` / `0.50`; `Calm` and `Compact` are
  neutral (`1.0` / `0.0`). Older theme files without the two fields load with
  the style's defaults (`ThemeRaw` keeps both `Option<f32>`), so a legacy Glass
  theme keeps its translucent/frosted look and Calm/Compact stay neutral.
- `Theme::normalize` clamps both (non-finite values fall back to the style
  default).
- `Theme::apply_style` installs the new style's values: switching to Glass
  installs `0.80` / `0.50`, switching to or within Calm/Compact neutralizes to
  `1.0` / `0.0`. Re-applying `Glass` to an already-Glass theme keeps the
  user's slider values. `Theme::apply_preset` reinstalls the selected style's
  defaults, like the metrics.
- **Theme editor:** the draft caches the labels as whole percents
  (`glass_opacity_label` / `glass_matte_label`, e.g. `"80 %"`,
  `"Прозрачность"` / `"Матовость"` sliders in the «Стекло» section, shown only
  while the style is `Glass`), maps them to fractions
  (`set_glass_opacity_fraction` / `set_glass_matte_fraction`, stored as whole
  percents), copies both in `sync_from_preview` and includes them in
  `persist`. The actions `set_theme_glass_opacity` / `set_theme_glass_matte`
  follow the same preview/commit contract as the metric sliders.
- **Honest limitation:** `gpui-pre` 0.3.12 has no backdrop blur API and no
  image tiling/repeat, so matte is a milky tint plus a lighter border sheen
  and a softer shadow — not blurred glass and not a grain texture.
- **Known scope:** surfaces painted from raw tokens are not affected by the
  Glass parameters. That includes the chat background (`colors.chat`), the top
  bar (`colors.top_bar`), the desktop root `colors.window_background`,
  message bubbles (`message_own` / `message_other`), and places that read
  `colors.surface_alt` directly (chat-info avatar fallback, composer
  attachment tiles) instead of `theme.surface_alt()` / `kit.surface_alt`.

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
`ThemePreset::theme()` is style-independent (`Calm` metrics, neutral Glass
parameters); `Theme::apply_preset` keeps the currently selected style and
reinstalls that style's metric and Glass-parameter defaults.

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
  defaults only while the current metrics still match a style default, and
  installs/neutralizes the Glass parameters (see «Glass parameters»). Metrics
  customized with the editor sliders survive a style change; colours are always
  preserved. `Theme::apply_preset` resets the selected style's defaults for
  both metrics and Glass parameters.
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
| `button.rs` | `Button` (`ButtonVariant` Primary/Secondary/Ghost/Danger, `ButtonSize` Sm/Md/Lg, `disabled`, `leading`/`trailing` slots, `full_width`, `width`, `label_align(LabelAlign)`, `on_click`), `IconButton` (square, `child` for an icon, `label` fallback) |
| `surface.rs` | `Card` (`selected` accent outline, `on_click`, padding/gap override, fixed `width`), `ListRow` (leading + title/subtitle + trailing, `selected`, `on_click`), `Badge` + `BadgeTone` (Neutral/Accent/Success/Warning/Danger), `SectionHeader`, `section_caption`, `divider` / `Divider` |
| `controls.rs` | `SettingRow`, `Chip` (optional `swatch` dot, fixed `width`), `SegmentedControl<T>` (one-of-N, `label_align(LabelAlign)`, opt-in `selection_position(f32)` sliding pill), `Switch`, `Checkbox` (150 ms EaseOutCubic knob/color/check transitions), `Slider` (`title`, `value_label`, fixed `value_width`), `ProgressBar`, `Spinner` (reserved), plus `change_handler` / `slider_change` / `commit_handler` |
| `modal.rs` | `Modal` — full-window scrim + centered scrollable panel with title row, close slot, body, footer, `on_backdrop` |
| `mod.rs` | `KitStyle` snapshot (`frost` tint included) and `with_layout_of(layout)`, `LabelAlign` (`Center` default / `Start`), `TRANSPARENT`, re-exports |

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
- **Fixed widths instead of content-sized option grids.** In the Appearance
  page `grid_column_width(content_width, gap)` computes
  `floor((content_width - gap) / 2)` once from the modal's inner width and the
  frozen tile gap; preset `Card`s and accent `Chip`s pass it to `.width(...)`,
  so the two-column grid stays equal-width and left-aligned for the whole edit
  session (content inside is truncated, never re-widening a tile). A slider's
  value column uses `Slider::value_width` (e.g. `48 px` min) so `"80 %"` ->
  `"100 %"` or `"16 px"` -> `"100 px"` never shifts its header row.
- **Label alignment.** `LabelAlign::Center` is the kit default everywhere
  (`Button`, `SegmentedControl`). `LabelAlign::Start` left-aligns the label
  with symmetric horizontal padding and truncation — used for the style and
  window-background `SegmentedControl`s (full-width rows) and the reset button.
- **Frozen layout while editing the theme.** `ThemeEditDraft` captures
  `layout: KitStyle` from the scaled theme when the draft opens and
  `freeze_layout(live)` returns `live.with_layout_of(&draft.layout)`:
  spacing, small spacing, control height and the three font sizes stay frozen
  while colours, radius and style flags stay live. Dragging the density or
  font slider previews the rest of the app live but never reflows the editor
  above the finger; switching style likewise does not change the editor's own
  layout metrics until the page is reopened. Any other screen that must stay
  still during a preview should use `KitStyle::with_layout_of`. There is no
  per-frame relayout: preview changes only repaint.
- **Animations change opacity and offsets, never geometry.** Concrete
  mechanisms: the mobile chat pane is mounted at the root with a constant
  `content_height` and only its `top`/`left` move (`chat_pane_top`,
  `chat_pane_left` in `frames/main/render.rs`); the top bar keeps a constant
  slot height whose content translates up and is clipped by
  `overflow_hidden` (`topbar_exit_offset`), so the visible strip shrinks to
  zero as `chat_slide` reaches `1.0`; a `SegmentedControl` with
  `selection_position(position)` paints one absolute pill at a fractional
  option index over gap-less flex cells (label colours lerp with `mix`), while
  the default instant per-segment path is unchanged — omit the method unless a
  caller tweens the position (chat-info tabs do); `Switch`/`Checkbox` move the
  knob via a relative `left` offset and fade the check dot. The theme editor
  sliders and `Modal`/dialogs animate `.opacity(...)` plus a small `.mt(...)`
  only.
- **One animation clock gate.** `MainView::is_animating(now)`
  (`frames/main/state.rs`) is the single source `render` uses to call
  `window.request_animation_frame()`; it includes `menu_anim`, `drawer_drag`,
  `overlay_anim`, `closing_anim`, `chat_info_anim`, `chat_info.tab_anim`,
  the kit `toggles_animating(now)`, `chat_slide`, context-menu tweens, the
  server dialog `advanced_anim`, the memory cache dropdown tween (only while
  the Memory page is shown), `MediaViewer::is_animating`, the attachment-sheet
  tween (`attach_sheet_anim`) and its drag (`attach_sheet_drag.is_dragging()`).
  A new animation must be added there and live in a bounded thread-local map
  keyed by a stable `ElementId` when the widget is rebuilt every frame (kit
  toggles are pruned after 2 s of not being rendered).
- **Pill/segment animations stay horizontal.** The sliding pill uses relative
  `left`/`w` fractions (`segment_indicator(position, option_count)` clamps to
  the option range); no segment width is tweened, so the row's layout and
  label wrap widths do not change per frame.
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

See `docs/PERFORMANCE.md` (§7.22, §7.24, §7.25) for the measurements behind these.

- **No `Theme::clone()` per frame** — take `&Theme` and copy the tokens you paint
  with (`KitStyle`, `FieldStyle`), or read `.rgba()` from the cached `HexColor`.
- **No hex parsing per frame** — `HexColor` keeps its parsed `Rgba`; any other
  cached colour (theme editor swatches, preset swatches, accent dots) is parsed
  on edit, never while painting.
- **No `format!`/`to_string()` per row per frame** — memoize labels, element ids
  and value text: cached `SharedString`s in the theme draft, bounded
  thread-local caches in the message list (row ids 256 entries, time labels 256
  entries, wrapped-width cache hash-bucketed with borrowed lookup) and in the
  attachment sheet (`tile_labels`, 512 entries, see §5).
- **Bounded caches** — every thread-local cache has a size cap and clears or
  prunes (subtitle cache 4096 entries, row-id/time-label caches 256, the slider
  drag map keeps `Weak` refs and prunes dead entries).
- **Constant modal width and constant top-bar height.** Appear animations tween
  opacity plus a 14 px offset only. On mobile the top bar keeps a constant slot
  height during the chat slide with its content translated up and clipped, and
  the chat pane is mounted at the root with a constant `content_height` and
  only its `top`/`left` moving — no width/height is tweened, so the message
  list is never re-laid out on an animation frame (see `docs/PERFORMANCE.md`
  §7.22 C6, §7.25).
- **One `request_animation_frame` gate** — `MainView::is_animating` (§2), so
  idle frames stay truly idle and a running tween is the only thing that keeps
  the clock alive.
- **Glass is token arithmetic, not a shader** — `panel_bg()`, `surface_alt()`,
  `border()`, `shadow()` and `overlay()` are `mix`/alpha operations on cached
  `Rgba` values. There is no backdrop blur and no grain texture (`gpui-pre`
  0.3.12 has no blur API and no image tiling/repeat), so a Glass panel is still
  one plain quad and costs no extra pass. Be honest about that approximation
  in UI text and docs.
- **Bounded thread-local animation state** — kit `Switch`/`Checkbox` tweens
  live in `TOGGLE_ANIMS` keyed by `ElementId` (150 ms EaseOutCubic) and stale
  entries are pruned after 2 s; the memory cache dropdown uses the
  `CACHE_MENU_TWEEN` thread-local retargeted once per frame from
  `MainView::render`. First appearance of a toggle starts settled.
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

- settings: `frames/settings/{page,appearance,memory,plugins,theme}.rs`
  (`appearance.rs`: two-column `grid_column_width` option grid, «Стекло»
  opacity/matte sliders shown only for Glass; `memory.rs`: animated cache
  server dropdown);
- dialogs/overlays: `frames/{settings/page,servers,account_dialog,account_transfer,recovery_dialog,chat_dialog,chat_info}.rs`,
  `frames/server_dialog/{render,widgets}.rs` (`server_dialog` «Advanced»
  section fades/slides via `advanced_anim`; `chat_info` tab row uses the
  sliding `selection_position` pill and a 200 ms crossfade between its two
  tab pages, with separate scroll handles per tab);
- drawer/menus: `frames/menu/{drawer,rows,account,updates}.rs`;
- chat: `frames/chat.rs`, `frames/chat/{messages,composer,attachments}.rs`,
  `frames/chatlist.rs`, and the attachment bottom sheet
  `frames/chat/attach_sheet.rs` (own section below — it is not a kit
  component);
- chrome/main: `frames/main/render.rs` (root-mounted mobile chat pane and
  constant-height top-bar slot), `frames/compact.rs`,
  `widgets/topbar.rs`;
- media viewer: `frames/media_viewer/controls.rs` (transport and rotation
  buttons use `Icon`), `frames/media_viewer/render.rs` (media block rises
  `VIEWER_APPEAR_SLIDE` = 12 px while fading; chrome and control bar fade with
  the entrance, the video bar additionally with its `controls_anim`
  140 ms EaseOutCubic show/auto-hide tween, sampled from
  `frames/main/media.rs::sync_media_viewer`). `video_controls` takes two
  separate flags: `enabled` (playable, no player error) colours the buttons,
  track and fill and stays put through the auto-hide fade, so the bar never
  flashes disabled colours mid-fade; `interactive`
  (`controls_enabled && (android || viewer.video_controls_visible(now))`)
  gates the click/drag handlers and the pointer cursor, so a fading-out bar
  stops taking input immediately and a fading-in one already accepts clicks
  in its first appear frames.

The theme editor draft (`frames/settings/theme.rs`) keeps the unscaled theme,
keeps cached rows/labels/swatches (including the cached whole-percent Glass
labels) and writes through the JSON-diff `persist` (no write when the
serialized theme is unchanged, and opening the page writes nothing). Slider
drags preview through `MainView::preview_theme_edit` and save once on release
through `MainView::commit_theme_edit`; the draft's captured `layout` keeps the
editor from reflowing while the preview metrics change elsewhere, and a style
switch does not change the editor's own layout metrics until the page is
reopened.

### Attachment bottom sheet (`frames/chat/attach_sheet.rs`)

The composer's attach button opens a docked bottom sheet instead of a system
picker. It is built from the kit (`SegmentedControl`, `Button`, `TextField`,
`Spinner`, `IconButton`) but lives in `frames/chat/attach_sheet.rs` rather than
`widgets/kit/` because its geometry and gesture math belong to the chat
composer. The device media library behind it is `src/client/media_library.rs`
with platform halves `media_library/android.rs` (JNI to
`GpuiMediaLibrary.java`) and `media_library/desktop.rs` (folder scan).

- **Geometry** (`sheet_height`, `sheet_width`, `sheet_left`, `sheet_top`):
  docked height `SHEET_HEIGHT_RATIO = 0.55` of `content_height` (which already
  excludes the software keyboard); the top corners are rounded (`kit.radius`)
  and the bottom edge sits flush with the screen bottom — the panel overhangs
  the root by `SHEET_OVERHANG = 2` px and is clipped by the `overflow_hidden`
  root wrapper, so the rounding can never leave a gap. On the mobile shell the
  sheet is full width; on desktop it is centered between
  `DESKTOP_SIDE_MARGIN = 24` px margins and capped at `DESKTOP_MAX_WIDTH = 720`
  px.
- **Structure** top to bottom: optional removable chips for external files
  picked through «Обзор…» (shown on every tab), a `flex_1` scrollable grid of
  104 px square tiles (`TILE`, `TILE_GAP = 6`) with loading / permission /
  error / empty placeholders, the tab bar (`SegmentedControl` «Медиа» /
  «Музыка» / «Файлы») with the «Обзор…» `Button`, and the footer with the
  caption `TextField` («Подпись…», `CAPTION_LIMIT = 1024`), the `"N / 8"`
  counter and the primary «Отправить» `Button`. A tile paints the thumbnail when
  cached, an extension-label placeholder while the decode is pending or failed,
  a numbered selection overlay in the top-left corner and a size/duration badge
  in the bottom-right. Selection keeps insertion order and is capped at
  `MAX_MESSAGE_ATTACHMENTS` (8); external paths dedupe and respect the same cap.
  A library entry and an «Обзор…» path that are the same file count as one
  entry (`SheetSelection::same_entry`: library items by id, external paths
  exactly, and a `MediaSource::LocalPath` item against an external path via
  `comparable_path` — canonicalized when the file exists, lexically cleaned
  otherwise, only on toggles and never on the render path). A
  `MediaSource::ContentUri` entry (Android) has no filesystem path to compare
  and stays distinct from every external pick.
- **Animations** (`SHEET_OPEN`, `SHEET_CLOSE`, `SHEET_SETTLE`): open 220 ms
  EaseOutCubic, close 190 ms EaseInOutCubic, drag-release settle 200 ms
  EaseOutCubic. One `attach_sheet_anim` tween (0 hidden, 1 docked) drives only
  `sheet_top(...)` and the backdrop alpha (`fade(kit.overlay, appear)`); height
  and width are constant, so the grid is never re-laid out on an animation
  frame. The sheet is mounted at the root above the chat and composer (below the
  context menu) and stays mounted through the closing slide, unmounting once
  the tween settles.
- **Gestures**: backdrop tap, Esc / Android Back (and Enter to send) are
  handled while the sheet is mounted — `frames/main/keys.rs` gives the sheet
  the keyboard and swallows all other keys. A vertical swipe down drags the
  sheet closed (`SheetDrag`, `handle_attach_sheet_pan`) only while the grid is
  at its top (`offset().y <= 0.5`) and the pan is predominantly vertical
  (`SWIPE_SLOP = 8` px, `SWIPE_AXIS_RATIO = 1.0`). The release settles by fling
  velocity (`FLING_VELOCITY = 700` px/s over a `VELOCITY_WINDOW = 100` ms
  sample window) or by the 0.2 s projection crossing 0.5. The pan is tracked
  through the axis-locked `ScrollEvent` stream (capture-phase listener
  registered by a canvas child of the panel), not `TouchDragEvent`, so taps and
  grid scrolling stay intact and a claimed drag stops the grid from scrolling.
- **States**: `LibraryStatus::Idle | Loading` shows a spinner; `NeedsPermission`
  shows «Разрешить доступ» (`PermissionState::Requestable`) or the settings
  hint + «Открыть настройки» (`Denied`); the prompt title and hint follow the
  tab and the state (`permission_text`): Media — «Нужен доступ к фото и видео»
  / «Доступ к фото и видео запрещён», Music — «Нужен доступ к аудио» /
  «Доступ к аудио запрещён», Files — «Нужен доступ к файлам» / «Доступ к
  файлам запрещён», each naming only the access that tab actually requests;
  `Failed` shows the message and «Повторить»; an empty `Ready` tab shows «Файлы не найдены» (plus the
  «Обзор…» hint on the Files tab). The next page loads automatically within
  `AUTO_LOAD_MARGIN = 96` px of the grid end and there is a manual «Показать
  ещё» button; a failed page keeps the loaded items and shows an inline retry.
- **Caption and send**: the caption is its own edit target,
  `EditTarget::AttachCaption` (`frames/main/editing.rs`), with a separate
  cursor and `TextLimit::chars(CAPTION_LIMIT)`; caption and selection survive
  tab switches and are dropped when the sheet closes. «Отправить»
  (`send_enabled(selected, importing, session_ready)`) runs `import_selection`
  on the background executor, queues the uploads, merges the caption into the
  composer draft and sets `message_auto_submit`: `maybe_auto_submit`
  (`frames/main/messaging.rs`, called at the top of `render`) sends the message
  as soon as every attachment is stored, and an upload error cancels the
  automatic send. A caption that had to be cut to fit the message byte limit
  (`attach_sheet::merge_caption` → `CaptionMerge::Merged { truncated: true }`)
  is **not** auto-submitted: `message_auto_submit = !truncated`, the merged
  text stays in the composer with the warning «Подпись обрезана: сообщение
  длиннее допустимого» (`message_error`), so a cleared error can never hide
  that the caption was cut; a merge that cannot fit the separator newline plus
  one character (`CaptionMerge::Rejected`) keeps the sheet (and its caption and
  selection) open and surfaces the reason as the sheet's error. An import
  error keeps the sheet open and shows the message; cache copies made by the
  batch are removed on every failure path and when the sheet is closed or
  cancelled while the worker is still copying (`discard_unused_imports` →
  `media_library::discard_imported`, which only removes
  `cache/gpui-import-<uuid>` directories inside the app cache).
- **Performance rules**: `media_library::snapshot(tab)` returns a cached `Arc`
  per tab that is invalidated on change; `tile_labels` memoizes the badge,
  extension label and element id per item id in a bounded thread-local map
  (`LABEL_CACHE_CAPACITY = 512`, borrowed lookup, cleared at the cap instead of
  growing) so the hot tile path formats nothing per frame; a cache hit also
  checks the item's size, duration, kind and source name, so a renamed item is
  re-labelled on the next frame;
  `media_library::release_evicted_thumbnails(window, cx)` runs once per frame
  in `MainView::render` next to `thumbnail::release_evicted_chat_images`; the
  idle poll shortens to 100 ms while `media_library::is_active()` and repaints
  only when `media_library::revision()` or `thumbnail_revision()` moved.

## 6. Not done yet

- No on-device visual verification of the three styles, five presets and seven
  accents (contrast is unit-tested, appearance is not eyeballed on the phone),
  and none yet for the Glass opacity/matte sliders or the animation waves
  (mobile pane/top bar, viewer entrance, dialogs, tabs, toggles).
- The attachment bottom sheet has not been verified on a device: the
  MediaStore/permission flows on Android, touch swipe feel, the grid's
  auto-load behaviour and thumbnail timings are covered only by unit tests of
  the pure geometry/gesture/state helpers.
- **No backdrop blur or grain texture in Glass.** `gpui-pre` 0.3.12 exposes no
  blur API and no image tiling/repeat; `glass_matte` is a token
  approximation (milky tint, lighter border sheen, softened shadow), and the
  surfaces listed under «Known scope» bypass the helpers entirely.
- **No reduced-motion mechanism** exists in the client: the new transitions
  run unconditionally; an OS/accessibility setting would need a separate
  implementation.
- The renderer's headless pixel-equivalence tests for the `RoundedSolid` /
  `BorderSolid` pipelines are `cfg(target_os = "linux")` and have not been run
  yet.
- `gpui-pre` is still pinned to 0.3.12; the 0.3.13–0.3.16 upgrades (including a
  `PathBuilder` API break) are a separate change.
- A per-glyph vector cache keyed by `(Icon, size)` is not implemented.
