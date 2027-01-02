# Client performance audit

Status: static audit (no on-device profile yet), updated after the first fix
landed. Scope: the whole GPUI client (`src/client/**`), the Android platform
layer (`gpui-mobile`), and the wgpu renderer (`gpui-pre-wgpu` 0.3.12, vendored
under `vendor/gpui-pre-wgpu`).

The report is ordered by impact. Every claim points at the code that causes it.
Items marked **[measure]** need a device trace before we change behaviour.

---

## 1. Executive summary

1. The Android client is **GPU/bandwidth bound during animation frames**, not by
   the chat view. An empty screen repaints slowly as soon as frames are produced
   continuously, which rules out list virtualization as the primary cause.
2. The largest *avoidable* cost on frames that contain an icon is the **path
   pass**: any `canvas`/`PathBuilder` primitive puts the renderer into a second,
   full-window render target with **4x MSAA**, a full clear, a full resolve, and
   a main-pass store/reload. At 1080x2400 that is roughly **90-120 MB of memory
   traffic per frame**. At 60 Hz this alone can exceed a budget phone's
   bandwidth. It does not explain every slow screen (see the caveat in 4.1),
   which is why the baseline pipeline cost must be measured.
3. Every animation frame also **re-encodes the whole scene**: all instance
   arrays are uploaded again and 6+ bind groups are created per frame. This is
   cheap on desktop, not free on GLES.
4. The Android loop is demand-driven and correctly paced to one vsync per frame,
   but the **vsync callback is posted from inside the frame**, so a frame that
   overruns the refresh interval stops pacing and the renderer runs
   back-to-back against a Mailbox/FIFO swapchain. This produces the
   characteristic "smooth, then stutter, then catch up" behaviour. **[measure]**
5. The client itself has real per-frame waste (deep `ClientConfig` clone,
   history growth — now capped — and both mobile panes mounted during the
   slide). The lists are now virtualized, so loaded history no longer adds
   per-frame work; the remaining costs dominate only on content-heavy screens
   and are not why an empty client animates badly. The dual-pane slide mount
   and the mounted body under the full-screen settings page are still open
   (section 8, P3).
6. The theme in `themes/Tamuco_Dark.json` sets the window background to
   `#31333800` (alpha 0). On Android there is no blur, so the window is
   transparent and every frame blends the full screen over a transparent clear.
   This is a correctness bug and a small extra cost.
7. `refresh_statuses` used to re-lay out and repaint the **entire window every
   500 ms, forever**, bypassing the view cache (`cx.refresh()` sets
   `window.refreshing`). **Fixed:** it now refreshes only when a
   `NetState.revision` counter moved (section 5.6), so an unchanged client
   draws nothing.
8. Chat photos looked like a client problem but are a **sprite-fill** problem
   (sections 7.13-7.15). A decoded thumbnail is a hash-map hit and a one-time
   upload; the per-frame cost is the tile itself — up to 0.77M device px per photo
   on a high-density screen, i.e. ~1 ms of blended fill at the measured rate — and
   `fs_poly_sprite` used to reload the 96-byte instance and run the corner SDF for
   every one of those pixels. **Fixed:** the sprite fields are flat varyings, the
   mask test precedes the texture fetch, interior fragments skip the SDF, the
   cache eviction now frees the atlas tile and decoded image, and an image tile
   whose pixels are all opaque cuts the fills under it out of the frame, so the
   photo is no longer painted twice.
9. **The bottom fill is now the pass clear** (section 7.17). Every screen's
   largest primitive is the full-window root background: 1080x2292 = 2.47M
   device px, about 70% of the `qx` fill of a photo chat. It is a plain opaque
   quad drawn first over a transparent clear, so the render pass now clears to
   its colour and the quad is not drawn at all — the same bytes, one full-window
   fill cheaper. The colour is derived from the same `f32` arithmetic the shader
   uses and passed as `byte / 255`, so the unorm conversion cannot differ.
10. **A bordered panel now hides the fills under it** (section 7.18). Every
    settings page and dialog is `bg(panel).rounded().border_1()` over a
    still-mounted body and a full-window 50% scrim. `fs_quad` paints the
    background under the border, so the whole interior is opaque, and the
    renderer now treats that interior as a cover: the body fill is cut away
    there and the scrim is not blended there at all. The border used to make the
    cover test reject the quad, which is exactly the settings/theme screen — the
    only screen still short of 120 fps.
11. **Sprite batches are scissored to their content mask** (section 7.19).
    Quads have had a real scissor since 7.5, but image draws did not: a photo
    scrolled half out of a chat viewport, or under another pane, was still
    sampled over its whole bounds and then discarded per fragment. Each sprite
    run now sets the scissor of its mask, so only the visible part is sampled.
    Same argument as the quads: the fragment stage keeps exactly the mask
    rectangle, so clipping the rasterizer to it cannot change a pixel.
12. **The event loop now reports the half of the frame the renderer cannot
    see** (section 7.20). `other` — the interval minus acquire/render/present —
    is the largest term on every 120 Hz screen and mixes GPUI's layout and
    prepaint with the pacer's idle wait. `gpui-mobile` measures the tick inside
    `request_frame()` and the gap between ticks and logs both, plus a cadence
    split (on time / one vsync late / not requested), every two seconds, so the
    same device log says whether the budget went to the client, to the loop or
    to waiting.
13. **The pacer now uses the panel's real rate** (section 7.21). The 16.667 ms
    constant was also the unit of the watchdog and of the loop's backstop: on
    this 120 Hz panel a dropped callback took four vsyncs to recover and the
    clock fallback would have capped the loop at 60. The choreographer's frame
    times are sampled into the actual interval and adopted by the pacer.
14. **Rounded solid quads have their own pipeline, and the client caches its
    per-frame work** (section 7.22). `fs_quad_rounded` is the zero-border
    reduction of `fs_quad` for solid backgrounds with no border (`qcr`), and
    the renderer now reuses its scratch buffers, dedupes pipeline/bind-group
    state inside a pass and skips unchanged uniform writes. On the client,
    modal panels keep a constant width while appearing (no per-frame re-wrap),
    the mobile top bar keeps a constant height during the slide, `HexColor` /
    `TextField` / theme-editor rows cache parsed values, the message list
    memoizes wrapped widths, row ids and time labels, and the chat-list
    subtitle is cached per chat. No device measurement for this batch yet.

Recommended order: measure (section 7) → kill the path pass / MSAA cost
(section 4) → fix per-frame client waste and virtualization (section 5) →
tune the frame pipeline (section 3).

---

## 2. Architecture in one page

```
android_main (src/client/mobile.rs:90)
  └─ gpui_mobile::android::jni::run_event_loop          (gpui-mobile)
       ├─ frame_source: demand → AChoreographer → take_frame   (1 frame per vsync)
       ├─ platform.flush_main_thread_tasks()
       └─ win.request_frame() → GPUI frame callback
            └─ MainView::render (src/client/frames/main/render.rs:67)
                 ├─ clone config + theme, lock net, sync dialogs (per frame)
                 ├─ build one Div tree for the whole window
                 └─ request_animation_frame() while a tween runs
            └─ PlatformWindow::draw(scene) → WgpuRenderer::draw
                 ├─ get_current_texture / present (Mailbox, max 2 in flight)
                 └─ record_frame
                      ├─ upload every instance array + build bind groups
                      ├─ main pass: clear, quads, shadows, sprites
                      └─ path pass (only if canvas paths exist):
                           full-window MSAA target → resolve → composite
```

There is one view (`MainView`) for the entire client. Every `cx.notify()`
anywhere repaints every panel; the only per-widget cache is GPUI's text layout
cache and the image/glyph atlases.

### Frame timing primitives

- Animations are advanced from `render` and keep the clock alive by calling
  `window.request_animation_frame()` (`src/client/frames/main/render.rs:856`;
  per-widget canvases such as the upload ring call it from their paint
  closure while a tween runs).
- `animation.rs` is a pure tween; no timers, no independent clock.
- On Android the platform layer turns that request into one `AChoreographer`
  callback and draws exactly one frame per callback
  (`gpui-mobile/src/android/frame_source.rs:200-225`,
  `gpui-mobile/src/frame_pacer.rs:88-133`).

---

## 3. Android frame pipeline

### 3.1 What works

- Frames are demand-driven. An idle window does not repaint.
  (`frame_source.rs:203-208`, `window.rs:1760-1768`)
- One vsync callback is posted per wanted frame; repeated `cx.notify()` inside
  one interval collapses into one frame (`frame_pacer.rs:88-110`).
- Input and lifecycle events wake the loop even while it blocks
  (`frame_source.rs:179-185`, `251-270`).
- A frame that overruns the interval is served immediately instead of waiting
  for a vsync it already missed (`frame_pacer.rs:88-100`).
- The renderer is taken out of the window lock while drawing, so
  `get_current_texture` cannot deadlock the layout thread (`window.rs:754-772`).

### 3.2 Findings

**P1. The vsync callback is posted after the frame, not pipelined.**
`MainView::render` calls `request_animation_frame` before the draw; the pacer
then posts the next choreographer callback (`frame_source.rs:203-208`). The
next frame can only start after that callback arrives, and the present happens
after it. On a healthy 60 Hz device the cadence still lands on one frame per
vsync, but every hitch pushes demand past the interval and the loop falls back
to back-to-back drawing (`frame_pacer.rs:92-100`), which fights the swapchain
instead of absorbing the hitch. Fix: keep one callback armed while demand
exists (post the next callback before rendering the current frame) and use the
real display interval instead of the hardcoded 60 Hz
(`frame_source.rs:61`). **[measure first]**

**P2. Presentation is hardcoded to `Mailbox` with 2 frames in flight.**
`gpui-mobile/src/android/window.rs:1217-1223` requests `PresentMode::Mailbox`;
`gpui-pre-wgpu/src/wgpu_renderer.rs` falls back to `Fifo` when the surface does
not support it and sets `desired_maximum_frame_latency: 2` (wgpu then asks for
`latency + 1 = 3` swapchain images). Measured on a realme 8i (Mali-G57 MC2,
Vulkan), a release build during a drawer animation reports
`acquire=0.15ms render=1.1-1.9ms present=20-27ms interval=36-38ms` — about
27 fps. The whole stall is in `vkQueuePresentKHR`, while the CPU encodes the
frame in under 2 ms. Switching Android to `Fifo` moved the stall to
`acquire=14-24ms render=1.1ms present=1.0ms interval=35ms other=13ms`, still ~28 fps: the
pacer waits for `AChoreographer` and the swapchain then waits for a free image,
so it looked like the loop paid two display intervals per frame
(2 × 16.7 ≈ 33 ms). The user sees this as 100-150 ms of latency: at 35 ms per
frame the three- or four-image pipeline is about three frames deep. Asking for a
fourth image (`desired_maximum_frame_latency = 3`) did not lift the wait — the
depth of the Android buffer queue, not the swapchain image count, is what runs
out. The "two vsyncs" reading did not survive the first trace: the gaps are not
quantised to the panel's 8.3/16.7 ms grid (section 7.1).

**Measured outcome (build `470ef04`).** The device Vulkan surface advertises
only `present modes=[Mailbox, Fifo]`, so the renderer's `Immediate` preference
falls back to `Fifo` and nothing changes. The new probe numbers point away from
the swapchain anyway: after draining every queued submission
(`probe_drain = 102-109 ms` — a three-deep queue at ~35 ms per frame), one frame
still costs `probe_gpu = 34-37 ms`, which is *exactly* the observed
`interval = 35.0-35.6 ms` (`fps = 28.6 = 1000/35`), while the CPU still encodes
it in `render = 1.1 ms` and `present` takes 1 ms. The loop is therefore not
paying two vsyncs: it is waiting for a GPU that needs ~35 ms per frame. Fixing
the present mode or the image count cannot help; the frame itself has to get
cheaper. Confirm with a GPU trace (section 7) before changing renderer
behaviour.


**P3. The window is always opaque, but the renderer clears to transparent.**
`jni.rs:774` and `host.rs:322` open the window with `transparent = false`;
`AndroidWindow::background_appearance` is always `Opaque` and the setter is a
no-op (`window.rs:1456-1466`). Meanwhile `WgpuRenderer::draw` clears to
`wgpu::Color::TRANSPARENT` (`wgpu_renderer.rs:1224-1230`) and paints a
transparent root (`themes/Tamuco_Dark.json:4`). Consequences: every frame blends
the full window over nothing, and uncovered pixels are undefined on some
drivers. Fix: clear to the theme background colour and force the root background
opaque on Android; keep the transparent path for desktop blur only.
**Partly done (§7.17):** when the first draw of the frame is a plain opaque quad
covering the window — which is what the client paints — the pass clears to that
colour and the quad is not drawn, so the full-window fill is gone. The theme's
`alpha 0` root still needs the client-side fix above to get there on screens
where the root is translucent.

**P4. Resize is a blocking, destructive operation.**
`WgpuRenderer::update_drawable_size` calls `device.poll(Wait)` and destroys and
recreates the path/MSAA textures (`wgpu_renderer.rs:1047-1071`,
`gpui-mobile/src/android/window.rs:643-680`). Any surface resize during an
animation (rotation, IME show/hide with `adjustResize`) produces a visible
hitch. Keep it, but avoid resizing the surface for the keyboard when the client
already shrinks its root by `keyboard_height`
(`src/client/frames/main/render.rs:232-233`, `src/client/keyboard.rs:28`).

**P5. No frame timing.** ~~There is no instrumentation for render start, render
duration, present duration, or dropped vsyncs.~~ Fixed: the renderer logs a
two-second frame summary (`acquire`/`render`/`present`/`other`, `interval`, the
drained `probe_drain`/`probe_gpu`, and `probe_scene` composition) and section 7
has the Perfetto recipe. Only the 5 s heartbeat (`jni.rs:656-666`) is unchanged.

---

## 4. Renderer cost model (`gpui-pre-wgpu`)

Per frame, `record_frame` does all of this unconditionally:

1. `write_instances` copies and uploads every primitive array (quads, shadows,
   underlines, monochrome/subpixel/polychrome sprites)
   (`wgpu_renderer.rs:1651-1688`).
2. Creates a new bind group per array (`wgpu_renderer.rs:1977-1997`), plus one
   per atlas texture and per path batch
   (`wgpu_renderer.rs:1690-1758`, `1843-1853`).
3. Writes the globals/gamma uniform buffers (3 `write_buffer` calls,
   `wgpu_renderer.rs:1480-1494`).
4. Opens the main render pass with `LoadOp::Clear` of the whole surface
   (`wgpu_renderer.rs:1534-1547`).
5. Draws batched primitives; **each path batch forces the main pass to end and
   restart with `LoadOp::Load`** (`wgpu_renderer.rs:1563-1597`).

### 4.1 The path pass is the dominant fixed cost

When any `Path` primitive exists:

- A **full-window intermediate texture** is allocated and kept
  (`wgpu_renderer.rs:1408-1439`, `960-993`).
- A **full-window 4x MSAA texture** is allocated for it
  (`wgpu_renderer.rs:995-1021`) because `RenderingParameters` always picks the
  highest supported sample count from `[4, 2, 1]`
  (`wgpu_renderer.rs:2610-2614`). There is no public switch and no env
  override.
- The path pass **clears the whole MSAA texture to transparent** and resolves
  the whole thing into the intermediate texture every frame
  (`wgpu_renderer.rs:1899-1929`).
- The resolved texture is then blended back per path bounds
  (`wgpu_renderer.rs:1817-1857`).

At 1080x2400 (2.59 M px), RGBA8:

| step | traffic |
| --- | --- |
| 4x MSAA clear | ~41.5 MB |
| resolve (read 4x, write 1x) | ~52 MB |
| main pass store + reload around the path pass | ~21 MB |
| path sprite composite (union of path bounds) | small |

≈ 100 MB per frame, every frame that contains one canvas icon, one spinner, the
drawer arrow, the server pencil, a dialog chevron, or an audio slider. Budget
phones have roughly 5-10 GB/s of achievable GPU bandwidth, so this pass alone
can eat 10-20 ms. This matches the symptom: desktop fine, Android animations
not.

The client uses `canvas`/`PathBuilder` in (paths after the `frames/` module
split):

- `src/client/widgets/icons.rs:16,48,78` — back arrow (drawer card, chat
  header), "more" dots, pencil
- `src/client/frames/servers.rs:266,297` — server list pencil, QR glyph
- `src/client/frames/server_dialog/widgets.rs:22` — disclosure chevron
- `src/client/frames/account_transfer.rs:322` — account-transfer QR code
- `src/client/frames/menu/updates.rs:164` — update download arrow
- `src/client/frames/settings/memory.rs:746,774` — memory page icons
- `src/client/frames/chat/messages.rs:779` — pending spinner
- `src/client/frames/chat/composer.rs:380,412,629` — send plane, attach clip,
  upload progress ring
- `src/client/frames/chat/attachments.rs:798,977,1149,1238` — audio transport
  button, seek slider (path thumb), download ring
- `src/client/frames/media_viewer/controls.rs:66,274,313` — close/play/volume/
  rotate icons, video timeline slider

Two more canvases paint nothing and emit no path vertices: the mobile chat-list
drawer swipe surface (`chatlist.rs:224`) and the message selection listener
(`chat/messages.rs:1400`) only register window gesture listeners.

The drawer and the server/settings dialogs are exactly the screens whose
appearance animations the user reports as slow, and each contains at least one
of these.

Caveat (as of that measurement): the account, chat and recovery dialogs
contained no canvas at all, and the empty chat list contained none either, so
their appearance animations cannot be explained by this pass. That is evidence for a second, path-independent cost
(section 3.2: vsync/present, or otherwise unknown GPU work). The instrumentation
in section 7 must separate the two before we decide how far to go with the patch.

Fixes, in increasing effort:

1. Vendor `gpui-pre-wgpu` via `[patch.crates-io]` and make the path sample
   count configurable (env or `cfg(target_os = "android")`), defaulting to 2x or
   1x on Android. This does not change the client code and is reversible.
   **Done in this tree:** see `vendor/gpui-pre-wgpu/TAMUCO_PATCHES.md`.
2. In the same patch, add a "direct paths" mode for `sample_count == 1`: draw
   path vertices into the main pass instead of an intermediate texture. This
   removes the pass break and the full-window clear/resolve entirely, at the
   cost of aliased path edges. **Done in this tree**: Android defaults to
   `sample_count = 1`, `direct_paths = true`; desktop keeps upstream
   behaviour. `GPUI_PATH_SAMPLES` and `GPUI_PATHS_DIRECT` override both for
   experiments. The analytic-coverage shader already antialiases edges, so
   "aliased" here means "1x analytic AA" rather than "hard edges".
3. Stop using canvas for assets that are visible during animation. The three
   stress icons (drawer arrow, pencil, eye) can be small pre-rasterised images;
   the hand-drawn source stays in the repo/generator. This is the only fix that
   needs no third-party patch. Ask before changing the icon pipeline.

### 4.2 What is *not* expensive

- Rounded corners, borders, backgrounds: quads, one instanced draw
  (`div.rs` paints borders with `outline()`; no paths).
- `.opacity()`: it only multiplies primitive colours
  (`gpui-pre/src/window.rs:4461-4477`); there is **no offscreen layer**.
- Text shaping: two-generation `LineLayoutCache` keyed by text + font + runs
  (`gpui-pre/src/text_system/line_layout.rs:478-595`), so a layout survives one
  frame boundary and static text is not reshaped per frame. It does **not**
  help when the *wrap width* changes every frame (a tweened panel width), which
  is why panels now keep a constant width during their appear animation (§7.22,
  C1).
- Avatar decoding: cached with a 2 s TTL (`src/client/avatar.rs:25-92`);
  `path_exists` uses the shared TTL cache (`src/client/path_cache.rs`).
- Images referenced by path (`img(path)`) are resolved and cached by GPUI; the
  per-frame cost is a cache lookup.
- Glyph atlas uploads happen on first use only
  (`wgpu_atlas.rs:74-80,268-296`).

---

## 5. Client per-frame work

`MainView::render` is the whole client. Everything below runs on every frame,
including every animation frame.

### 5.1 Guaranteed per-frame work

| work | location | cost |
| --- | --- | --- |
| deep clone of `ClientConfig` (servers, profile, warnings) | `frames/main/render.rs:85` | allocations |
| deep clone of `Theme` | `frames/main/render.rs:86` | small |
| `adopt_server_metadata`: clone servers again + `net.metadata()` per server | `frames/main/render.rs:84`, `frames/main/state.rs:334` | locks, clones |
| `sync_recovery`: clone all registration requests | `frames/main/render.rs:111`, `frames/main/state.rs:383` | lock, clone |
| `sync_chat_dialog` per frame | `frames/main/render.rs:120`, `frames/main/chat_dialog_actions.rs:267` | lock, clones |
| `net.chats` / `net.messages` / `history_status` | `frames/main/render.rs:139-168` | locks, `Arc` |
| `net.ensure_history` (lock check) | `frames/main/render.rs:192` | lock |
| `chat::sync_upload_animations` (all attachments) | `frames/main/render.rs:202-207`, `frames/chat/composer.rs:103` | scan |
| `audio_player.sync()` | `frames/main/render.rs:209-211` | platform query |
| chat list build (only visible rows now) | `chatlist.rs:17-104` | layout + paint |
| message list build (only visible rows now) | `chat.rs:51-119` → `chat/messages.rs:51` | layout + paint |
| both mobile panes mounted during the slide | `frames/main/render.rs:242-248, 300-358` | 2x tree |

The clones and locks are microseconds each on a phone. They are not the reason
an empty client stutters, but they are easy to remove and they add up on the
hot path. Recommended: keep the config in an `Arc` global (clone is a refcount
bump), run `adopt_server_metadata` only when the server list or metadata
changed, and cache `net.statuses()` for the duration of one frame.

### 5.2 Lists were not virtualized (fixed)

- Chat list: `chatlist.rs` used to build a row for every chat on every frame.
  With a few hundred chats this was thousands of elements per frame, each
  re-checking avatar paths and cached attachment files.
- Message list: `chat.rs` used to build every loaded message and every pending
  message. History pages are 32 messages (`MAX_CHAT_HISTORY_MESSAGES`), but
  `store_history` prepends pages and keeps everything, so a user who scrolled
  up for a while accumulated thousands of rows, all laid out and painted every
  frame.

**Fixed.** Both lists now use GPUI's windowed `List` element. `MainView` keeps
one `ListState` per list and reconciles the cached row count on each frame:
- a chat switch resets the list and re-engages tail following;
- an appended message (or outbox row) is a `splice` at the end;
- a prepended history page is a `splice` at index 1 (right after the history
  control), which shifts the scroll anchor by the inserted count so the reader
  stays on the same message;
- the message list's scroll handler reports when the history control is
  visible, which triggers the next page request.

Only rows in the viewport plus the list's overdraw are built and laid out, so
frame cost no longer grows with loaded history. Retained history is capped per
chat (64 pages / 2048 messages, §7.23): a long scroll-up stops at the newest
window instead of growing memory without bound.

### 5.3 Mobile transition mounts both panes

`frames/main/render.rs:242-248, 300-358` intentionally keeps the chat list
mounted under the chat pane while the slide runs, so the reveal does not show a
blank frame. That doubles layout and paint during the exact 200 ms the user is
watching. A cheap
alternative is to draw a filled `chat_list` rectangle behind the sliding pane
and keep the list unmounted; the animation is short enough that the lack of
detail is invisible, and the cost halves. Discuss before changing behaviour.

### 5.4 Window background alpha 0

`themes/Tamuco_Dark.json:4` has `"window_background": "#31333800"` and
`frames/main/render.rs:360-366` paints it over the whole window on everything
but Android. On desktop that is a blur experiment; on Android there is no blur,
so the window is transparent. Besides the visual bug, the full-screen quad is
blended instead of replacing. Android should ignore the alpha channel of
`window_background` (or fall back to `colors.chat`).

### 5.5 Startup and configuration

- Themes/config are loaded once (`src/client/app.rs:64-91`); not a per-frame
  problem.
- The theme editor writes the theme file on every edit
  (`src/client/frames/main/settings_actions.rs:188-207`, `apply_theme_edit`;
  editor state in `frames/settings/theme.rs`) and calls `cx.set_global` +
  `cx.notify`. That is an edit-time cost, not animation. The per-frame part of
  the editor was reduced in §7.22 (C2): `ColorRow` precomputes its label and
  field id and the swatch re-parses only when the row text changes.
- `open_main_window` passes `window_background` from the config
  (`app.rs:117`), but the Android backend ignores it (always opaque). Hide the
  control on Android is already done
  (`frames/settings/appearance.rs:40-42`, desktop-gated `window_background_section`);
  also make the Android startup force the opaque background.

### 5.6 Unconditional 500 ms full refresh

`refresh_statuses` (`frames/main/render.rs`) spawns a loop that calls
`cx.refresh()` every 500 ms and never stops:

```rust
loop {
    cx.refresh();
    cx.background_executor().timer(Duration::from_millis(500)).await;
}
```

`cx.refresh()` becomes `Effect::RefreshWindows` (`gpui-pre/src/app.rs:1421`),
which sets `window.refreshing = true` for every window
(`gpui-pre/src/app.rs:2283-2289`). `View::render`'s cache check rejects reuse
while `refreshing` is set (`gpui-pre/src/view.rs:558`), so each tick is a full,
uncached `MainView::render` + layout + prepaint.

This existed to notice background worker updates (statuses, recovery state), but
it was both a periodic multi-millisecond hitch and the reason the client never
reached an idle state where it draws nothing.

**Fixed in this tree:** `NetState` carries a monotonic `revision: AtomicU64`
(`src/client/net.rs`), bumped by every mutator the UI paints (statuses,
metadata, registration, chats, messages, previews, chat-create outcomes,
uploads, downloads, plugin state). `refresh_statuses` captures the `Arc<NetState>`,
skips the forced refresh while a tween is running (those frames read fresh net
state in `render` anyway), and refreshes only when the revision moved between
polls. An unchanged client draws nothing at all; a changed one repaints within
500 ms. Unit test `mutators_bump_the_ui_revision` (`net/tests.rs`) proves the
mutators move the counter.

---

## 6. A budget for one animation frame at 1080x2400

Numbers are estimates to guide work, not measurements.

| stage | desktop | budget Android | notes |
| --- | --- | --- | --- |
| client layout + paint | 1-3 ms | 3-8 ms | grows with loaded rows |
| scene upload + bind groups | <0.5 ms | 1-2 ms | 6+ arrays, 6+ bind groups |
| main pass (quads, text sprites) | 1 ms | 2-4 ms | overdraw of the whole screen |
| path pass (if any canvas) | 1-2 ms | **10-25 ms** | 4x MSAA + full resolve |
| present / swapchain | 0 ms | 0-16 ms | Mailbox vs FIFO |
| total | ~3-6 ms | 16-55 ms | 60 Hz budget is 16.7 ms |

That is why the same code is smooth on Windows and not on Android.

---

## 7. Measurement plan (do this first)

Static analysis cannot separate "client CPU" from "GPU" from "vsync". Add these
three measurements before changing behaviour:

1. **Frame interval and render duration (client, no third-party patch).**
   In `MainView::render`, when a tween is running, record
   `Instant::now()` at entry/exit, keep a 1 s ring, and `log::info!` the count,
   average, p95, and max once per second. On Android this goes to logcat. This
   answers: are animation frames 16.7 ms or 30-50 ms, and how much of that is
   client CPU?
2. **Scene primitive counts.** `probe_scene` in the renderer's frame summary
   prints per-kind instance counts and covered device pixels for the probed
   frame, so a slow `probe_gpu` is attributed to quads/shadows/paths/sprites
   rather than to "the scene".
3. **GPU/present cost.** Vendor `gpui-pre-wgpu` and add wall-clock timing around
   `render_frame` (CPU encode), `queue.submit`, and `queue.present`. If
   `submit + present` tracks the frame interval, it is GPU/swapchain; if the
   encode time tracks it, it is CPU. For a true GPU time, `PERFETTO` /
   `adb shell atrace gfx` around the app also works without code changes.

Sketch for (1), kept out of the hot path by only sampling while a tween runs:

```rust
// MainView fields
frame_stats: FrameStats, // last_frame_at, last_report_at, count, sum_us, max_us

// start of MainView::render, after `let now = Instant::now();`
let animating = self.chat_slide.is_animating(now)
    || self.overlay_anim.is_animating(now)
    || self.menu_anim.is_animating(now);
if animating {
    self.frame_stats.record(now);
}
// ... at the end, next to request_animation_frame()
if animating && self.frame_stats.last_report_at.elapsed().as_secs() >= 1 {
    let s = self.frame_stats.take_report();
    log::info!("anim frames: n={} avg={:.1}ms p_max={:.1}ms", s.n, s.avg_ms, s.max_ms);
}
```

The same block measured around the draw (or in a vendored renderer around
`render_frame`/`submit`/`present`) separates client CPU from GPU/wait.

Useful commands (user runs them, no GUI automation):

```
adb logcat -s tamuco:V gpui_mobile:V
adb shell dumpsys SurfaceFlinger --list
adb shell dumpsys SurfaceFlinger --latency <surface-name>
```

`--latency` prints three timestamps per frame — desired present, actual
present, buffer ready. `ready -> actual` is the real end-to-end latency and
`desired - ready` is how early the client finished, so one command already
shows whether the frames are late *and* how deep the queue is.

### Attributing the GPU cost (`GPUI_SKIP`)

`probe_scene` names what is in the frame; `GPUI_SKIP` removes one kind so the
next `probe_gpu` difference is that kind's cost. On a release APK the list
comes from a file, because the app cannot be given an environment variable:

```
adb shell "echo shadows > /sdcard/Android/data/dev.tamuco.client/files/gpui_skip"
# relaunch the app, animate the drawer, read logcat for probe_gpu
adb shell rm /sdcard/Android/data/dev.tamuco.client/files/gpui_skip   # back to normal
```

Kinds: `quads` (every fill, including full-window scrims), `shadows`, `paths`,
`sprites` (text and icons). The creation line reports `skip=…`, so a log whose
numbers look too good can be traced back to the skip list that produced it.

### Perfetto timeline

`docs/perfetto-android.cfg` records 20 s of `sched`, CPU/GPU clocks, dma-fence
signals and the SurfaceFlinger frame timeline, for release builds with no app
changes:

```
adb push docs\perfetto-android.cfg /data/local/tmp/tamuco-perfetto.cfg
adb shell perfetto --txt -c /data/local/tmp/tamuco-perfetto.cfg -o /data/misc/perfetto-traces/tamuco.pftrace
adb pull /data/misc/perfetto-traces/tamuco.pftrace target\perfetto\tamuco.pftrace
```

Start the recording first, then animate on the phone for the whole 20 s. Open
the pulled file in <https://ui.perfetto.dev>, or query it offline:

```python
from perfetto.trace_processor import TraceProcessor

tp = TraceProcessor(trace="target/perfetto/tamuco.pftrace")
for row in tp.query("""
    select ts, dur, layer_name, present_type, jank_type, on_time_finish
    from actual_frame_timeline_slice
    where layer_name like '%amuco%'
    order by ts desc limit 20
"""):
    print(row)
```

What each track answers:

| track | question |
| --- | --- |
| `actual_frame_timeline_slice` (`present_type`, `jank_type`, `on_time_finish`) | is the frame presented at its expected vsync, and is the deadline missed by the app or by SurfaceFlinger? |
| `fence/fence_signaled` | when the buffer written by the GPU becomes usable: consistently late = GPU bound |
| `power/gpu_frequency` | is the GPU at its top clock or down-clocked (DVFS/thermal)? |
| `sched/sched_switch` on the `gpui-android` thread | is the main thread blocked in `acquire`, and for how long per frame? |

Success criteria: an empty chat list with the drawer sliding must hold 60 fps
(16.7 ms p95) and a dialog opening must not exceed one dropped frame.

### 7.1 First trace: what it showed

One 20 s capture from a `v8a` release build (`target/perfetto/tamuco.pftrace`,
17.75 s of app frames, 352 `AcquireNextImageKHR`/`QueuePresentKHR` pairs) on the
realme 8i. Queries below are reproducible with `perfetto.trace_processor`.

**Frame cadence.** Inter-frame gap p50 31.8 ms, p90 45.0 ms, with a mode at
35 ms. Animated stretches run at 22-35 ms per frame (~28 fps); 130-500 ms gaps
are idle periods with no frame demand (not stalls). The panel switches between
an 8.3 ms and a 16.7 ms vsync period.

**The app is not CPU bound.** Inside a 32 ms inter-frame gap the `android_main`
thread is in `Running` for p50 7.0 ms / p90 16.1 ms, and the renderer's own
submit (`render`) is 1.1 ms. Nothing on the CPU path is saturated.

**The vsync wake is lost.** This is the one clean, fixable defect the trace
shows. `gpui-vsync` (`AChoreographer` callback → `frame_source::on_vsync` →
`ALooper_wake`) ends only 41 of the 1397 runnable transitions of `android_main`
over the capture. On 94 of the 301 sleeps longer than 15 ms the
`AChoreographer_frameCallback` slice fires 1.3-7.0 ms *inside* the sleep and the
thread still does not wake: median callback → next
`AcquireNextImageKHR` is 22.4 ms (p90 31.0 ms). Those sleeps mostly end on a
`sched_waking` from the Mali driver thread (`mali-cmar-backe`: 192 of 301),
i.e. the loop redraws when the device side releases it, not when it asked for
the frame.

**Device side backpressure exists too.** 43 of 352 `AcquireNextImageKHR` block,
avg 19.2 ms, max 45.4 ms (`waitForBufferRelease` has the same durations, it is
the body of the acquire). The swapchain has 4 images, `QueuedBuffer` runs 1-4
(avg 2.05) and SurfaceFlinger latched this layer with an unsignaled present
fence 295 times, so the GPU/compositor is at or past the frame budget during
those windows. The app's drained GPU probe agrees: `probe_gpu` 34-37 ms for one
frame with an otherwise empty queue.

**What the trace cannot answer on this SoC.** `power/gpu_frequency` produces no
data, there are no `mali/*` ftrace events, and the frame timeline only covers
the splash reveal (34 frames, ~116 fps), so neither the GPU clock nor
SurfaceFlinger's per-frame jank classification is available for our frames.
`actual_frame_timeline_slice.layer_name` is NULL because
`android.surfaceflinger.layers` was not in the config.

Read together: the frame is late mostly because the loop asks for a frame, is
told a vsync passed, and then sleeps about 20 ms past it; the GPU is close to
the budget but not the only limit (most acquires are sub-millisecond). The next
step is to fix the wake path and instrument the remaining wait, not to optimize
CPU work.

> **Correction (section 7.2).** The "lost wake" reading above is wrong: in
> steady state the loop is not waiting for a vsync at all, so there is nothing
> to wake. The 20 ms sleep is `get_current_texture` inside the renderer, and a
> callback arriving in the middle of it is simply the *next* frame's callback.
> The observation (the thread sleeps ~20 ms and ends on `mali-cmar-backe`) is
> right; the cause is the swapchain, not the choreographer.

### 7.2 Second measurement: three separate ceilings

Same build, four runs on the realme 8i, `probe_scene` added so the drained
`probe_gpu` gets a cause:

| scene | quads / covered px | `probe_gpu` | `interval` |
| --- | --- | --- | --- |
| almost empty chat list | 9 / 5.0M | 13.9-15.3 ms | 34.8-35.9 ms |
| theme editor (19 colour rows) | 100-204 / 20-25M | 34-38 ms | 34.8-35.9 ms |

Shadows are absent (`s0/0.0M`), paths are absent (`p0/0.0M/0v`), text is tiny
(`m≈400/0.3M`). The two points fit `t ≈ 7.5 ms + 1.29 ms` per million shaded
pixels on a 2.475M-pixel screen, i.e. roughly 0.8 Gpx/s of blended fill.

**a) Pixel count: the client paints eight to ten screens per frame.**
`probe_scene` counts one quad per painted fill, one per *visible border*, and
clips both to their content mask (which is why the empty list matches the
widget tree exactly). A border in `gpui-pre` is not a strip: `style.rs:744-756`
paints a second quad over the whole element with `border_widths` and a
transparent background, so `border_r_1()` on a full-height panel costs a
panel-sized quad for a 2.5-device-pixel line. The measured layers:

- root background, 2.475M on every screen, always covered by the top bar and
  the mounted pane (`frames/main/render.rs:360-366` before the fix);
  **gone** (§7.3);
- chat rows repaint the panel colour under themselves, 19 × 1080 × 115 ≈ 2.36M
  (`chatlist.rs`); **gone** (§7.3);
- panel and drawer edges as full-element border quads, 2.1-2.3M each; **cut to
  their ring** by `prepare_quads` (border-only quads, §7.4 renderer) and the
  drawer edge is a 1 px child line (§7.3);
- drawer scrim and settings scrim dimmed the whole screen including the area an
  opaque panel then covers; **both are now strips outside the panel** (§7.3).
  The dialog strips were later reverted to a full-window scrim: the strip is
  computed from the panel width, so a panel that is taller than the window or
  that animates in left the margins and the area above/below it undimmed, which
  read as a bright band on the left. One blended quad per open modal is exact;
  the scrim is an absolute child painted under the opaque panel, so the covered
  part is overdrawn but never visible (§8 regression note);
- on mobile, both panes stay mounted for the 200 ms slide, adding a whole chat
  screen (`frames/main/render.rs:242-248`); **still open** (P3).

`.occlude()` does not help: `div.rs:763-769` sets `HitboxBehavior::BlockMouse`,
which feeds `hit_test` only (`window.rs:1172-1182`). And `content_mask` is a
shader discard applied *after* the full quad is rasterized
(`shaders.wgsl:560,567`), so a masked-out row still shades its pixels — the
renderer never sets a scissor.

**b) Shading: one pipeline, blending always on, instance read per pixel.**
There is a single quad pipeline and it is created with `blend: Some(...)`
unconditionally (`wgpu_renderer.rs:1065-1076`), so every fill is a
read-modify-write of the framebuffer. `fs_quad` (`shaders.wgsl:571`) re-reads
the 160-byte instance record for fields the vertex stage could have forwarded
and then runs corner, border and background branches for a flat fill. A
`fs_quad_solid` with `blend: None` for provably plain quads (solid, alpha 1, no
radius, no border, mask covering the bounds) is exact by construction.

**c) The loop: the pacer stops pacing when a frame is late.**
`frame_pacer.rs:88-110`: if `now - last_frame_at >= 16.667 ms`, the frame is
marked due *immediately* and no vsync callback is posted. At a 35 ms interval
that branch is taken every time, so the pacer never waits for a vsync and the
swapchain alone sets the cadence. `last_frame_at` is stamped at `take_frame`
(`:120-133`), i.e. before the draw, so the loop asks for an image ~7 ms after a
vsync — exactly when the compositor has just latched the previous frame. The
wait itself is inside `wgpu`'s `get_current_texture` and has two blocking
halves: `Device::wait_for_fence` on the submission that last used the acquire
semaphore (`wgpu-hal/…/native.rs:447-467`, invisible to the Perfetto
`AcquireNextImageKHR` slice) and the blocking `vkAcquireNextImageKHR`
(`:471-499`). `desired_maximum_frame_latency` does **not** bound frames in
flight: the Vulkan backend uses it for `min_image_count` and nothing else
(`:168-171,214`), so `3` means four images and a deeper queue.

That explains the arithmetic that the trace mixed up: `interval ≈ 14 (GPU) +
20 (acquire) + 1.1 + 1.1`, a serialised chain, not two vsyncs and not a lost
wake. On the empty screen 14 ms fits inside one 60 Hz interval and the frame
rate is still 28 fps, so the pixel cost and the pipeline both have to go.

At the measured fill rate, a 16.7 ms budget allows ~7M shaded pixels — about
three screens — so the current 20-25M has to fall by ~3x *and* the 7.5 ms
area-independent part has to shrink for the theme screen to reach 60 fps.

### 7.3 Changes made from this data

- The Android root background is gone (`frames/main/render.rs:360-366`, desktop
  only now): the top bar and
  the mounted pane paint every pixel of the window, so the root quad was
  2.475M pixels of pure overdraw on every screen.
- Chat rows paint a background only when selected (`chatlist.rs`); the panel
  behind them already does.
- The chat-list and drawer edges are 1 px child lines instead of
  `border_r_1()` (`chatlist.rs:180-185`, `menu/drawer.rs:50-53`), removing two
  full-height border quads.
- The drawer scrim starts at the panel's right edge (`menu/drawer.rs:77-86`), so
  it no longer darkens the 908 device pixels the opaque panel covers.
- Every dialog and the settings page now dim only the strip outside their
  opaque centered panel (inset by the corner radius), matching the drawer
  (`settings/page.rs`, `servers.rs`, `account_dialog.rs`,
  `server_dialog/render.rs`, `recovery_dialog.rs`, `chat_dialog.rs`).

Expected: the empty screen drops from ~5.0M to ~2.5M shaded pixels (about
3 ms), a populated list by another 2.36M, the drawer by ~2M, and each open
dialog/theme screen by the panel's area of blended pixels. All of it is
visually identical; the remaining overdraw (the body still mounted under the
full-screen settings page, both panes during the slide, borders on rounded
dialogs) needs either a design decision (full-screen settings page) or the
renderer changes in (b).

### 7.4 Round two: frame pacing and plain-quad shading

Measured on the build above: simple dialogs became visibly smoother, the theme
editor stayed heavy. Two changes went in after that.

**Frame pacing (`vendor/gpui-mobile`).** `schedule` used to serve a frame
immediately once the previous one had overrun the interval, so at a 35 ms
interval the pacer never posted an `AChoreographer` callback and the loop
entered `get_current_texture` ~7 ms *after* a vsync. Now every demand after the
first frame posts one callback and the frame is served on it; the loop reaches
the swapchain at the vsync that releases the buffer. `poll_timeout` returns two
intervals while a callback is posted (a lost wake costs 34 ms, not 1 s) and a
callback that survives two intervals is re-posted once with a warning. Expected
outcome: `acquire` falls from ~20 ms towards 0 and `interval` from 35 ms towards
16.7 ms wherever the frame itself fits the budget. Where the frame does not fit
(the theme page), the cadence stays GPU-bound; that is a fill-rate problem, not
a pacing one.

**Renderer.** `prepare_quads` now sorts every quad into three classes by shape
alone: plain opaque (flat colour, alpha 1, no border, no radius), plain
translucent (the same with alpha < 1) and complex. The first two are drawn by
`vs_quad_solid`/`fs_quad_solid`, which convert the colour once per instance and
return it from the fragment stage; for both classes `fs_quad` would return the
same `blend_color(solid, 1.0)`. Plain quads also get `bounds ∩ content_mask`,
which is exact for a filled axis-aligned rectangle, and a quad fully inside a
*later* plain opaque quad's clipped rect is skipped: that later `over` replaces
every one of its pixels. Borders stay on the general path on purpose: the shader
antialiases the inner and outer border edges with a one-pixel ramp, so replacing
a 1 px border with four skinny rectangles would visibly harden those edges.

`probe_scene` now splits the quad area into `qo` (plain opaque), `qb` (plain
translucent) and `qc` (complex, i.e. rounded, bordered, gradient or patterned),
so a slow frame names the scrim (`qb`) or the borders (`qc`) instead of leaving
them inside one number. The next measurement on the theme page should be read as
`q…,qo…,qb…,qc…` plus the six `probe quad` lines and `probe_gpu`. `qc` is
further split into `qcr`/`qcb`/`qcg` in §7.11, which also adds a repeatable probe
mode.

### 7.5 Round three: masks as scissors

The `content_mask` of a primitive is a `discard` in the fragment shader: the
rasterizer still runs every fragment of the full bounds, and only then the
shader throws most of them away. For a scrolled page that is the dominant waste
— on the theme screen the panel background is a 984x3661 quad of which about
2.2M of 3.6M pixels are outside the viewport — so `prepare_quads` now also
returns each quad's mask rectangle and the draw loop sets it as the run's
scissor.

`scissor_for` expands the mask to whole pixels outwards (`floor` the origin,
`ceil` the far edge) and clamps it to the target, so the scissor is a superset of
the pixels the shader keeps; a run whose mask misses the target entirely is
skipped, because every one of its fragments would be discarded. Runs now split
on `(QuadKind, scissor)` instead of `QuadKind` alone, which costs an extra draw
call only where neighbouring quads sit in different scroll views.

`probe_scene` gained `qx`: the quad area clipped to the target but *not* to the
mask. `q` is the area after masks, so `qx - q` is exactly the area the scissor
removes from rasterization; when it is small, the remaining cost is real
shading rather than clipped-away geometry.

### 7.6 Round four: chat media, typography and input wrapping

The budget in §6 assumes the chat list paints text and rounded pills only; a
message with a photo broke it. `media_tile` drew the *downloaded original* with
`img(path)`, so a multi-megapixel JPEG became a full-resolution texture that was
sampled again for every `ObjectFit::Cover` paint. Two photos in view roughly
halved the frame rate on the reference phone, which is the shape of a large
texture upload plus an oversized sample per frame, not of extra geometry (the
tile itself is one quad).

- `thumbnail::chat_image` now keeps a process-global cache of downscaled images
  (`chat:<sha256>`, longest side 512 px, 64 entries, FIFO eviction). The decode
  runs on a detached worker thread; the UI thread only does a hash lookup and
  two short locks. Until the worker finishes, the message keeps drawing the small
  JPEG preview embedded in the message, so no frame waits on it. Failures are
  remembered, so a corrupt file is not re-decoded every 500 ms poll.
- Media tiles are sized by `media_dimensions(width, height, max_width)`, which
  scales uniformly and preserves the source aspect ratio exactly. The previous
  independent `clamp(120..320)` / `clamp(80..320)` could distort it. On a phone
  the tile plus the message-list padding stays under 75% of the chat pane; the
  320 px cap remains for wide desktop panes.
- Bubble padding moved from the bubble to its children: text keeps
  `spacing - 2` horizontally and `small_spacing - 2` vertically, each attachment
  sits in a 2 px inset, so the visible gap to the border shrank by 2 px without
  changing the outer bubble geometry.
- The Android message font is `font_size * 0.85` (floored at 14 px) and the
  bubble width ratio gets a `0.8` floor on phones. Existing installs keep
  `ui_scale = 1.35` in their config, so lowering `DEFAULT_UI_SCALE` would never
  reach them; the multiplier is applied at render time instead.

The multi-line message field is now measured by the text system
(`StyledText` / `WrappedLineLayout`): previously it split the value on `\n` only,
so a long message was measured as a single row, the caret sat at the wrong x,
and a click mapped to the wrong character. Rendering, the caret, the selection
and pointer hit-testing now read the same wrapped layout. Shift+Enter still
inserts a hard break (`handle_edit_key`) and plain Enter still sends.

### 7.7 Round five: bubble width, attachment gaps and overlay state

A wrapped paragraph always reports its wrap width through
`WrappedLineLayout::size()`, so a message whose last word moved to the next line
still got a full-width bubble and left a gap after every shorter row. The text
in `message_row` / `pending_row` is now shaped by the same
`WindowTextSystem::shape_text` the renderer uses, with the row ends taken from
`layout.runs[..].glyphs[..].position.x` and the wrap width re-fitted two to
three times until it converges. The bubble gets that measured width plus its
padding, so a text-only bubble hugs its longest row; media still sets a floor
and keeps the text wrap independent.

Attachments of one message now share one 2 px inset container with a 2 px gap,
instead of each tile carrying its own 2 px padding. The gap between two images
therefore equals the gap from the bubble edge to the first thumbnail. All photo
and video tiles are fitted to the message's widest natural tile
(`attachment_content_width`) at the exact source aspect ratio, so a narrow image
in a mixed message grows to the shared right edge instead of leaving a hole; a
portrait may not exceed twice its width and never shrinks below its standalone
thumbnail size.

The active-chat header is 3 px shorter (`chat_header_height - 3`) and sizes its
avatar from the new height. The message placeholder is centred vertically in the
multi-line field. The top bar's minimize/maximize/compact/close cluster is
compiled out on Android with `#[cfg]` rather than hidden at runtime, since the
phone has no OS window even when the shell switches to the desktop layout in
landscape.

Overlay close animations share one `overlay_anim`. Closing a server dialog while
the servers page stayed open animated the shared tween to 0, leaving the page
rendered at `appear = 0` behind a full-screen `occlude()` backdrop until an
unrelated action re-opened it. A separate `closing_anim` now fades only the
snapshot in `closing_overlay`, `overlay_anim` stays at 1 while any page remains
mounted and is retargeted to 0 otherwise, and `dialog_cancel` returns keyboard
focus.

Android landscape IME: `Theme.NoTitleBar.Fullscreen` defeats `adjustResize`, so
the platform panned the whole surface and the top bar left the screen. The
manifest now uses `adjustNothing` and the activity keeps measuring the IME
inset, so only `content_height = viewport - keyboard_height` shrinks; the top
bar and chat header stay put while the list and the input row lift.

Video previews from phones had always been empty (`Attachments::Video.preview`
came from `ffmpeg`, which Android does not ship), so every upload rendered as a
plain `.MP4` label with 0x0 dimensions and 0 duration. `thumbnail::video_details`
now extracts the first frame and duration through the platform
`MediaMetadataRetriever` over JNI on Android, while desktop keeps the ffmpeg
path; one decode now feeds both the embedded preview and the upload-tray square
thumbnail.

### 7.8 Round six: grouped messages, compact header, per-tile media sizing

- The active-chat header no longer subtracts 3 px from the theme metric. It uses
  80% of `chat_header_height` (floored at 24 px), and its avatar is
  `height - 14`. On the reference phone (`ui_scale = 1.35`) the bar drops from
  about 67 px to about 56 px without shrinking the title or member count.
- Consecutive messages from one author within five minutes form a run: only the
  first row paints the nick (own rows say "Вы") and the round member avatar,
  right-aligned for own messages and left-aligned for others, with the first
  letter of the nick as the fallback. Later rows keep an empty avatar slot, so
  their bubbles stay on the same edge; that column is part of the bubble width
  calculation so long text still wraps inside the pane.
- The equal-width attachment strategy from 7.7 is repealed. It widened every
  tile to the widest tile in the message, which made portraits and screenshots
  enormous and produced the wrong horizontal size. Each photo/video is now
  measured on its own with `media_dimensions(width, height, max_width)`;
  `attachment_content_width` only supplies the bubble's width hint. File and
  audio tiles use `min(fixed_width, max_width)` and no longer inherit a photo's
  width.
- The audio tile is a compact vertical mini-player: transport, name and size on
  the first row, a full-width seek bar, then elapsed/total time. Tapping the row
  plays or toggles instead of opening the file manager.
- `thumbnail::chat_image` now encodes the 512 px downscale as JPEG (quality 85)
  instead of PNG, keys the LRU cache with the digest itself, moves cache hits to
  the back so scrolling back does not evict visible photos, and scales the decode
  pool with the device cores (2-4) instead of a fixed two. While a decode is
  pending, the tile asked for one more frame (`chat_image_pending` +
  `request_animation_frame`) because the worker has no way to wake the view.
  *Superseded by 7.12:* that loop repainted the whole window at vsync for the
  entire decode wave; the idle poll now repaints once per finished decode.
- Android CI pays one Gradle configuration/startup instead of three in
  `build.yml`: ABI splits emit the two per-ABI APKs and the universal APK from a
  single `assembleRelease`, and the `cargo-ndk` binary is cached by version.
  `gradle/actions/setup-gradle` persists the Gradle User Home (wrapper,
  dependency metadata, build cache) in both `build.yml` and `release.yml`; the
  encrypted configuration cache needs the repository secret
  `GRADLE_ENCRYPTION_KEY` (`openssl rand -base64 16`), and in `release.yml` it
  rarely hits because `-PversionCode` changes on every run.

### 7.9 Round seven: fullscreen media viewer

Tapping a photo or video in a chat used to reveal the downloaded file in the
file manager, and videos always opened an external window. Photos and videos now
open `media_viewer` as an in-app overlay: the current chat's media is collected
in message order (confirmed messages, then the outbox), the chosen attachment
becomes the start index, and Left/Right (or the centred overlay arrows) walk the
list. The overlay paints a 90% black backdrop and fits the media with its exact
aspect ratio inside the available pane.

- Photos draw the existing 512 px `thumbnail::chat_image` entry and fall back to
  the JPEG preview embedded in the message; opening the viewer never samples the
  multi-megapixel original, and the same cache serves the chat tile.
- Android videos use the platform `MediaPlayer` view already wrapped by
  `gpui-mobile`, positioned at the computed media rectangle every frame. Desktop
  pipes `ffmpeg` RGBA frames (longest side 640 px, 12 fps) through a background
  JPEG encoder and starts `ffplay` for the audio, so the video plays in the same
  overlay instead of a separate player window.
- Video controls are canvas-painted: play/pause, a full-width seek timeline with
  elapsed/total time, and a mute toggle. Space toggles playback, `M` mutes, and
  `Escape` closes. The overlay owns keyboard focus while it is open, and opening
  it hides the software keyboard.
- Opening (and each step to) an item queues its download if it is not cached, so
  the viewer shows the preview immediately and swaps in the original when it
  arrives. Chat tiles therefore no longer reveal downloaded files; audio, generic
  files and URL-only photos keep their existing behaviour.

### 7.10 Round eight: instant history, stable video surface, message metadata

- The chat list and the newest messages of every chat are now cached locally:
  `cache/chats/<host_port>/chats.bin` and one postcard file per chat. The newest
  300 messages per chat are enough for an instant first paint; older pages are
  fetched again on scroll. `NetState::new` loads the files without marking the
  history as loaded, so the newest page is still refreshed after reconnect and
  the `sent_at` dedupe merges both. Saves run on the worker threads and are
  written through `<file>.tmp` + rename, so the UI never blocks on disk and a
  crash cannot leave a half-written cache.
- Editing a server's address or account wipes that server's cache directory, so
  another identity's messages cannot appear after the change.
- A file sent from this device is copied into `cache/<sha256>` on a detached
  thread. After a restart `cached_file` finds the permanent copy and the sender
  no longer waits for the same bytes to download from the server. The staging
  name ends in `.upload-part`, which is not a valid digest, so a half-written
  copy is never served.
- Message grouping used the millisecond `sent_at` against a 300-second constant,
  i.e. the run broke after 300 ms. The window is now `5 * 60 * 1_000` ms, so a
  nick and avatar appear once per author run and again after a real pause.
- Every confirmed bubble ends with a small muted `HH:MM:SS` in the bottom-right.
  The system time zone is resolved once (`OnceLock`) instead of once per row and
  the bubble reserves room for `00:00:00`, so short messages and media-only
  bubbles keep the label at the edge.
- Downloaded videos use `thumbnail::video_chat_image`, which extracts the first
  frame through the platform retriever (Android) or `ffmpeg` and shares the
  digest cache with photos, so a video tile replaces its `.MP4` label without
  decoding the whole container. In the fullscreen viewer an Android platform
  surface owns its rectangle: the GPUI layer paints only black behind it (no
  thumbnail and no extension label), and the native view is re-positioned only
  when the rectangle actually moves by more than 0.5 px. Calling `show_surface`
  every frame made the surface chase the GL layer and flicker.

### 7.11 Round nine: quad attribution and repeatable GPU samples

The deferred `fs_quad` specialization needs to know *which* complex branch
covers the pixels, not just how many there are, and one `probe_gpu` sample per
window cannot tell a 34 ms frame from a 34 ms median. Both are instrumentation
only; nothing in the draw path changed.

`QuadClass` now separates `Rounded` (solid, no border) and `Bordered` from the
old lumped `Complex`, with `Gradient` for non-solid fills. `quad_class` decides
in that order, and `is_complex()` still returns exactly `Rounded | Bordered |
Gradient`, so `prepare_quads` routes the same quads to `QuadKind::General` and
the plain pipelines are untouched. `probe_scene` prints the new sub-areas as
`qcr`, `qcb`, `qcg`; they add up to `qc`, which keeps its old meaning. A theme
page whose cost is mostly `qcb` would justify a `BorderSolid` pipeline; one
dominated by `qcr` would justify `RoundedSolid`; a large `qcg` means the gradient
branch is not worth splitting.

`GPUI_FRAME_PROBE=repeat` probes every 30 frames instead of once per window, and
`repeat:N` every `N` frames. The probe drains the queue and waits for the
submission, so it stalls the frame it measures; repeating it trades a few
stalled frames for a distribution, and each two-second summary prints the latest
sample. A malformed or zero period falls back to 30 rather than probing every
frame. With this, `probe_gpu` and the `qcr`/`qcb`/`qcg` split can be compared
across `GPUI_SKIP=quads` runs without a rebuild per hypothesis.

### 7.12 Round ten: wake image swaps from the poll, not from paint

Three separate per-frame costs showed up once the chat was full of downloaded
photos. Decoding, the atlas and the texture upload were already correct: a cached
thumbnail is a hash-map hit, a repaint at a new tile size reuses the uploaded
tile, and only the first appearance uploads. The costs were on the client side.

- **The pending-thumbnail loop repainted at vsync.** `media_tile` called
  `window.request_animation_frame()` on every paint while `chat_image_pending`
  was true. The predicate also covers decodes still waiting for a pool slot, so a
  burst of album photos kept the whole window dirty for the entire decode wave,
  rebuilding every visible row each frame. The worker now bumps
  `thumbnail::chat_image_revision()` (and tracks `chat_decode_active()`) when it
  finishes; `refresh_statuses` compares that counter in the same tick as the net
  revision and repaints once per completion. The tick shortens from 500 ms to
  100 ms while a decode is queued, so the swap still lands quickly, but the
  repaint happens on completion rather than every vsync. A `Drop` guard bumps the
  counters even if a worker panics.
- **The embedded preview was resolved before the thumbnail lookup.** Every
  repaint formatted a preview cache key and took its global mutex for each
  visible photo, even when the 512 px thumbnail was ready and the preview would
  never be drawn. `MediaTile` now carries an unresolved `PreviewSource`; the
  preview lookup runs only when the chat thumbnail is missing.
- **Download chunks were written while holding the UI-visible lock.** The
  transport thread kept `downloads` locked through `open`, `seek` and
  `write_all`; a paint that called `is_downloading`/`download_progress` could
  wait for a flash write. `receive_download_chunk` now validates and claims the
  chunk (`received`/`in_flight`) under the lock, writes the bytes without it, and
  re-locks only to book the byte count and finish the job.
- **Each visible media tile looked the digest up twice per repaint.**
  `media_tile` resolved `cached_file` for the thumbnail and `attachment_view`
  resolved it again for the failure label; the lookup touches the path cache
  and, on a miss, the sender's local-file map. `attachment_view` now resolves it
  once and hands the path to the tile, and `download_progress` is only queried
  while `is_downloading` is true instead of scanning the job list for every tile
  on every frame.

Remaining known non-frame costs at the time of this round: the app-level image
asset cache retained every decoded thumbnail until `remove_asset`, so atlas tiles
and the atlas texture count grew monotonically for the session even when the
64-entry `ChatImages` LRU evicted (fixed in §7.14); and the first paint of a new
thumbnail still pays one `queue.write_texture` (plus an atlas allocation) on the
next frame, which is inherent to decoding it once.

### 7.13 Round eleven: what a still image costs per frame (static analysis)

Round ten removed the *client-side* work around a thumbnail: one decode, one
upload, one hash-map hit, one deferred preview lookup, one path-cache hit. A
repaint of an unchanged photo therefore does no I/O and no decoding, and
re-touching any of that cannot move `probe_gpu`. What is left is the draw itself,
and it is paid by every frame that paints the tile — scrolling, typing, an
animation, the 100 ms decode poll. This is why "the image is already decoded" and
"the frame still drops" are both true.

The cost has five parts, ordered by size on a MediaTek/Mali device: shaded
pixels, per-fragment shader work on those pixels, per-batch driver state, and
the memory that outlives the frame.

**a) An image tile is the largest single blended fill in the chat.**
`media_tile` caps a photo at `MEDIA_THUMBNAIL_SIZE = 320` logical px on its
longest side (`frames/chat/attachments.rs:28,597-606`), and the single-tile and
album layouts never exceed that
(`attachments.rs:193-215`), so one tile is at most `320 * 320 = 0.102` logical
Mpx. Device pixels scale that by `ui_scale^2`, so the same tile is 0.19 Mpx at
1.35x and 0.77 Mpx at 2.75x. At the fill rate measured in §7.2 (`1.29 ms` per
shaded Mpx) one photo is 0.24 ms or 1.0 ms respectively, and a viewport with
four to eight photos is 1-8 ms on top of the 5.0M-px baseline. Nothing else in
the chat draws that much per primitive: text is `m≈400/0.3M` for a whole screen.
This is the number to read first, not to guess at: `probe_scene`'s
`c<count>/<Mpx>M` is exactly the polychrome sprite count and covered area, so
`GPUI_FRAME_PROBE=repeat` on the same chat with and without the images brackets
the cost in one run each.

**b) `fs_poly_sprite` re-reads the whole instance record for every covered
pixel** (`vendor/gpui-pre-wgpu/src/shaders.wgsl:1322-1339`):

```wgsl
let sample = textureSample(t_sprite, s_sprite, input.tile_position);
if (any(input.clip_distances < vec4<f32>(0.0))) { return vec4<f32>(0.0); }
let sprite = load_poly_sprite(input.sprite_id);          // 96-byte storage read
let distance = quad_sdf(input.position.xy, sprite.bounds, sprite.corner_radii);
...
return blend_color(color, sprite.opacity * saturate(0.5 - distance));
```

The instance is 96 bytes (`PolychromeSprite`: `order`+`pad`+32-byte `AtlasTile`+
`grayscale`+`opacity`+`bounds`+`content_mask`+`corner_radii`,
`gpui-pre/src/scene.rs:749-758`), and all but the tile are constant across the
quad. `sprite_id` is a flat varying, so a compiler *may* hoist the load, but it
is an aliasing storage-buffer read and Mali does not treat it as uniform. This is
the exact defect §7.4 already fixed for plain quads with `fs_quad_solid`
(`shaders.wgsl:564-590`: forward the colour as a flat varying, `blend: None`).
Images are the one primitive where the per-pixel version is most expensive,
because they cover the most pixels. The fix is the same shape and is exact:
forward `bounds`, `corner_radii`, `opacity` and `grayscale` from the vertex stage
as flat varyings and drop `load_poly_sprite` from the fragment stage. (Landed
that way in §7.14: `grayscale` rides along as a flat varying instead of splitting
the pipeline in two, because the branch is not the expensive part.)

**c) The corner SDF and the mask test run on every fragment even when they
cannot change the result.** `quad_sdf` is only needed when a corner radius is
non-zero, and `clip_distances` only when `bounds` is not fully inside
`content_mask` (masks are rectangular, `gpui-pre/src/window.rs:2453-2461`). A
`poly_sprites_plain` variant that skips both covers the fullscreen viewer photo
and any unrounded preview; it is selected per sub-range on the CPU, so it needs
no `Scene` change. It cannot be selected in `BatchIterator`
(`gpui-pre/src/scene.rs:430-446` splits polychrome batches by `texture_id` only),
so the split belongs in `record_frame` where the batch is already iterated.

**d) Per-batch driver state, and the atlas pages behind it.** `draw_sprites`
(`vendor/gpui-pre-wgpu/src/wgpu_renderer.rs:2442-2469`) sets the pipeline and
three bind groups for every batch, and a batch exists per `(order, texture page)`
(`scene.rs:151-163,430-446`). Non-overlapping tiles share an `order`
(`bounds_tree.rs:116-135` only raises the order above *intersecting* bounds), so
photos in one cluster usually collapse into one batch per atlas page rather than
one per photo; the count is the number of distinct pages, plus one for each
overlay drawn on top of a tile. Caching the last pipeline/texture bind group in
the pass loop is still free correctness-wise (invalidated by the scissor reset
after a quad batch and by the path-pass pass break). Separately,
`write_instance_binding` creates seven `wgpu::BindGroup`s per frame
(`wgpu_renderer.rs:2636-2707`) on top of rewriting every instance array; a
dynamic-offset instance binding would collapse that, but it is **[measure]** —
descriptor creation is cheap on some Mali drivers and not on others.

**e) The atlas and the asset cache never shrink.** `ChatImages` evicts at 64
entries (`thumbnail/chat_image.rs:123-133`) but eviction only drops the
`Arc<Image>` from the hash map; nothing calls `Image::remove_asset` or
`Window::drop_image`. So `App::loading_assets` keeps one `Arc<RenderImage>`
(512x512x4 = up to 1 MB) per image ever shown, `WgpuAtlas::tiles_by_key` keeps
its tile, and a new 1024x1024 page (4 MB) is created for every four 512x512
thumbnails. That is not a per-frame CPU cost, but it is ~2 MB of resident memory
per photo on a 4 GB device, which is exactly the kind of growth that ends in a
low-memory kill or a slow `write_texture` on a fragmented heap. It is also the
only item here that is unbounded in a session.

What is *not* a cause, and should not be re-opened: the JPEG decode and its
worker pool, the one-time `queue.write_texture`, the `AtlasKey::Image` hash-map
lookup (one hit per paint, `window.rs:5327-5338`), the deferred preview lookup,
`cached_file`/`path_cache`, and the `ChatImages` LRU scan (64 short-string
compares per visible image). All are O(1)-ish and already landed in §7.12.

Measurement recipe for the next device round, in this order:

1. The same photo-heavy chat, `GPUI_FRAME_PROBE=repeat`, read
   `c<count>/<Mpx>M` and the `probe_gpu` distribution; confirm the `c` Mpx times
   1.29 ms predicts the delta over a text-only chat.
2. `GPUI_SKIP=sprites` on that frame: removes images *and* text, so it brackets
   the sprite total, not the image share; the `c` counter from run 1 is the
   attribution.
3. Only then A/B the shader:texture variant. `probe_gpu` is the judge; `qcr`/
   `qcb`/`qcg` do not apply to sprites, so there is no per-branch split for
   them yet — splitting `c` into rounded/plain counters with the patch would
   make the win visible in a single frame summary.

### 7.14 Round twelve: what landed (exact, no device needed)

Three changes, all invisible on screen by construction:

1. **`fs_poly_sprite` no longer re-reads the instance** (`vendor/gpui-pre-wgpu/
   src/shaders.wgsl`). `bounds`, `corner_radii`, `opacity` and `grayscale` are
   flat varyings written once per vertex; the fragment stage calls
   `quad_sdf_flat` instead of `load_poly_sprite`. Exact because every forwarded
   value is a per-instance constant that the fragment previously read from the
   same 96-byte record.
2. **Clip before sample, SDF only near the edge.** The mask test now precedes
   the texture read and uses `textureSampleLevel(..., 0.0)`; the atlas has one
   mip level, so this selects the same texel as implicit derivatives and skips
   the fetch for fragments a content mask discards (partially scrolled tiles).
   Pixels at least `max_corner_radius + 1` inside every edge return
   `blend_color(color, opacity)` directly, because their signed distance is at
   most -1, so `saturate(0.5 - distance)` is exactly 1. That is the common case
   for a photo and skips the whole SDF.
3. **Eviction reaches the GPU.** `ChatImages` now records the images it drops
   at the 64-entry limit, and `MainView::render` drains that queue:
   `get_render_image` (cached, no I/O) → `Window::drop_image` (frees the atlas
   tile) → `Image::remove_asset` (frees the decoded `RenderImage`). The queue is
   needed because eviction runs on a decode worker, which has no window/app
   access. The LRU is touched by both layout and paint, so an on-screen photo is
   never the evicted one; a photo scrolled back after eviction simply decodes
   again.

Considered and not taken:

- `poly_sprites_plain` (skip SDF and mask test entirely). The interior fast path
  above already removes the SDF for ~90% of a tile's fragments; the remaining
  win is the one-pixel AA band, and it would add a second pipeline plus a
  per-sub-range split in `record_frame`.
- `blend: None` for opaque sprites. Exact only with hard-edged corners
  (`discard` instead of the AA ramp); chat tiles are rounded by
  `theme.metrics.corner_radius`, so the AA loss would be visible. The windows
  that would qualify (unrounded fullscreen viewer) are too small to pay for a
  third pipeline.
- Lazy pipeline/bind-group rebinding and dynamic-offset instance bindings.
  Still **[measure]**: both are CPU/driver costs, and the frame is GPU-fill-bound
  (§7.2); `write_instance_binding`'s seven descriptors per frame need a device
  A/B before complicating the layouts.

### 7.15 Round thirteen: an opaque image cuts the fills under it

The per-fragment work was no longer the whole image cost. A photo is drawn over
its own bubble background, and the bubble is drawn over the chat background: at
320 logical px and 2.75x that is 0.77M device pixels painted three times, even
though the last paint is an opaque image. The two earlier fills are dead
overdraw, and at the measured rate (§7.2) each is up to ~1 ms per photo.

The cut is the same machinery as the quad cover (§7.4), extended to sprites:

- **Opacity is known exactly, not assumed** (`vendor/gpui-pre-wgpu/src/
  wgpu_atlas.rs`). `WgpuAtlasTextures::insert` already walks every uploaded
  pixel to swizzle it, so it also scans the alpha byte and records the tile in
  an `opaque_tiles: HashSet<(u32, u32)>` keyed by texture index and tile id when
  every texel is `0xFF`. `WgpuAtlas::tile_is_opaque(tile)` answers the renderer.
  The entry is dropped with the tile in `remove` and with the storage in
  `clear`/`handle_device_lost`, so a reused etagere slot cannot inherit a stale
  hint. Scanning instead of trusting the source matters: chat thumbnails are our
  own opaque encode, but the `preview.resolve()` fallback and uploaded PNG/WebP
  previews can carry alpha, and one translucent texel must keep the fill below.
- **The covered rectangle is the sprite's full-opacity interior**
  (`sprite_interior` in `wgpu_renderer.rs`): bounds inset by the largest corner
  radius plus one pixel, intersected with the sprite's content mask, only when
  `opacity == 1`. That is exactly the region where `fs_poly_sprite` returns
  `blend_color(color, 1)` with an opaque sample: the shader's interior fast path
  starts at `max_corner_radius + 1` inside every edge, and the one-pixel inset
  leaves the AA ramp and the rounded corners to the blended draw. A faded sprite
  (`opacity < 1`) or a translucent tile never reaches alpha 1, so it covers
  nothing.
- **The cut is per quad, against the largest later sprite cover.** The reverse
  pass that already computes the largest opaque quad after each quad now also
  sweeps the sprite covers by draw order (`order >= quad.order`; a quad sorts
  before a sprite of the same order). Flat (hard-edged) quads pick the bigger of
  the two covers, as before. `General` (rounded/bordered/gradient) quads, which
  the flat cut intentionally leaves whole, now lose only the sprite rectangle:
  each band keeps the original bounds, radii, border widths and gradient and
  changes its content mask, which the mask→scissor path turns into one scissor
  per band. The dropped rectangle is a subset of pixels a later sprite paints
  with alpha exactly 1, so the seam is painted over and nothing else can change.
- `GPUI_SKIP=sprites` skips the covers as well: with sprites gone, the cut
  rectangles would have no painter.

Instrumentation: `probe_scene` appends `sq<count>/<Mpx>M`, the area opaque image
sprites claim (clipped to the target). `c` stays the whole sprite footprint, so
`sq` is the share that can no longer double as dead fill; the actual saving is
confirmed by `probe_gpu` before/after on the same photo chat.

Expected: on a photo bubble the rounded bubble fill is cut from its interior to
four bands, removing up to ~0.7M shaded pixels per photo (the chat background
under the bubble was already cut by the opaque-bubble cover in §7.4). No visual
change by construction. Unit tests: `sprite_interior_stays_inside_the_opaque_
part_of_the_sprite` samples the cover edges at quarter-pixel steps and checks the
shader's full-opacity condition, `an_opaque_sprite_cuts_the_fills_under_it`
checks the band partition and the draw-order rule for rounded and flat quads,
and `opacity_scan_reads_the_alpha_byte_of_every_pixel` covers the upload scan.

Considered and not taken: treating a sprite as a cover before its upload is
flushed (the flag is written by `insert`, so there is no window), and assuming
opacity from the client (the atlas fallbacks above make that a visible bug).

### 7.16 Round fourteen: `fs_quad` reads no instance record

After the image path (§7.14-7.15) the largest remaining per-fragment cost was
the primitive that covers the rest of the screen: `fs_quad`. Every rounded,
bordered or gradient quad — the settings/theme page is almost all of them —
called `load_quad(input.quad_id)`, a 160-byte storage read (a ten-texel fetch on
WebGL2), before it could colour a single pixel, and then ran the border/dash
branches off that record.

The fields it uses are constant over the primitive, so the vertex stage forwards
them and `quad_id` leaves the interface (`shaders.wgsl`):

- `bounds` (origin and size), `corner_radii` and `border_widths` as three flat
  `vec4`s;
- one `vec4` with the background tag, colour space, gradient angle/pattern
  height and border style (the small integers convert exactly through `f32`);
- one `vec2` with the two gradient colour stop percentages.

The fragment stage rebuilds the few fields `gradient_color` needs and calls it
unchanged, so the arithmetic that produces a colour is identical; only where its
inputs come from changed. Ten varying locations are used in total (WebGL2
guarantees 15) and `naga` validates both shader variants in the crate's tests.

The same round extends the cover cut to rounded/bordered/gradient quads: §7.15
let them lose their interior to an opaque sprite, and they now also lose the
pixels a later opaque *quad* repaints. The rule is the same "larger of the two
covers" as for flat quads (`bigger_cover`); every band keeps the original
bounds, radii, border widths and gradient, and only the content mask changes.
Exact: the cover rect is a later fully opaque fill, so it repaints every dropped
pixel, including the ones on the border ring and on the antialiasing ramp.

Expected: the theme/settings page draws most of its pixels through `qcr`/`qcb`/
`qcg`, so removing a per-fragment memory read and its dependency should be the
largest remaining shader-side win there; the 3-6 ms estimate in the roadmap
predates this round, and `probe_gpu` is still the judge. The General-cover cut
removes stacked rounded panels' interiors, a smaller but device-independent win.
Tests: `an_opaque_quad_cuts_the_interior_of_a_rounded_quad` checks the band
partition, the preserved geometry and the draw-order rule, and
`storage_buffer_shader_is_valid_wgsl` /
`webgl_shader_is_valid_wgsl_without_storage_buffers` validate the rewritten
shader; the crate's suite is 55 tests.

Considered and not taken: splitting the pipeline into `RoundedSolid` /
`BorderSolid` / `Gradient` in the same round. With the record load gone, what
remains is a few uniform branches whose cost is not separable from the fill
itself, so the split needs a device A/B first.

### 7.17 Round fifteen: the bottom fill is the pass clear

The device logs after §7.16 put the frame's remaining cost where the fill is, not
in the shader: `render` is ~1 ms of CPU submit, `probe_gpu` is 4-7 ms for a photo
chat, and the largest quad of *every* screen is the root background —
`1080x2292@0,0 alpha=1.00`, 2.47M device px. In the photo chat it is the whole
`qo2/2.7M` bucket and ~70% of `qx5.4M`. It is drawn first, it is a plain opaque
fill (`fs_quad_solid`, blending disabled), and everything above it repaints most
of it, so the fill is pure cost.

The render pass already has a `LoadOp::Clear`, so the frame now clears to that
quad's colour instead of drawing it:

- `root_fill(scene, target)` accepts the first batch only when it is
  `Quads(0..)`. Batches sort by `(order, kind)` with shadows before quads, so
  that is the proof that no shadow, path or sprite is drawn first. The quad
  itself must be `QuadClass::Plain` (solid tag, alpha 1, no border, no radius)
  and both its bounds and its content mask must contain the whole target.
- `write_instances` then drops every instance of `scene.quads[0]` and hands the
  pass the colour. Note the root quad was already being cut into bands by the
  flat cover rule (§7.4) around the largest later cover, so it was drawn as a
  clipped piece (e.g. 1080x2092); the clear removes all of it and the covers
  still repaint their pixels afterwards.

Exact by construction: `fs_quad_solid` writes `hsla_to_rgba(solid)` to every
pixel of such a quad (`blend_color` multiplies by alpha 1), and outside its
content mask it writes nothing. So `Clear(colour)` + the rest of the scene paints
the same bytes as `Clear(transparent)` + the quad + the rest. The colour itself
is computed with `Rgba::from(Hsla)`, the same `f32` operations in the same order
as the WGSL `hsla_to_rgba` (the only difference is `m + c` vs `c + m`, and IEEE
addition is commutative), and then passed as `byte / 255` where the byte is that
float rounded to unorm with ties to even. The driver's conversion of `byte / 255`
back to unorm is exact, so it cannot pick a neighbouring byte; the pass value is
bit-identical to the fragment's.

Gates: only `Rgba8Unorm`/`Bgra8Unorm` targets (an sRGB target would run the
clear value through a second encode) and not `GPUI_SKIP=quads` (the diagnostic
frame keeps the transparent clear so the other primitives still show). The
headless renderer goes through `record_frame` too and gets the same replacement,
which is equally exact there.

Instrumentation: `probe_scene` appends `qf<0|1>/<Mpx>M`, the target area the
clear replaces. It is still counted in `qx`, so compare `qx - qf` with the
previous build to see the removed fill; the device verdict is `probe_gpu` before
and after on the same screen. Expected: up to 2.47M shaded px removed from every
frame, i.e. the full-window fill, which at the measured 1.29 ms/Mpx is ~3 ms.

Tests: `a_full_window_fill_can_become_the_clear` (covers, mask, rounding, border,
translucency, and a shadow drawn before it all keep the draw),
`the_clear_colour_is_the_solid_pipeline_output` (the shader's formula and the
unorm rounding), and `dropping_the_root_fill_keeps_the_other_ranges_in_order`
(the range shift for the remaining batches). Crate suite: 58 tests.

Considered and not taken: also dropping later fully transparent quads. The
`alpha=0.00` quads in the same logs are bordered quads whose content mask is
already empty (the bottom bar of the chat list, clipped by the pane), so they
produce no instance and no pixels; nothing to save.

### 7.18 Round sixteen: a bordered panel covers what is under it

The one screen still short of 120 fps is the settings/theme page, and its scene
is the reason: a still-mounted body, a full-window 50% scrim (`a = 0.5 *
appear`) and the settings panel, which on a phone is almost the whole window.
The panels are `bg(chat_list).rounded(corner_radius).border_1()`
(`settings/page.rs:65-76` and the five dialogs), i.e. `QuadClass::Bordered`.

`opaque_rect` — the function that turns a quad into "cover" evidence for the cut
in `prepare_quads` — refused every bordered quad, because "reasoning about which
part of that ring is fully opaque is not worth it". That reasoning was too
cautious. `fs_quad` paints the background first and the ring over it, and its
interior fast path is literally `return blend_color(background_color, 1.0)`
(`shaders.wgsl:787-789`). So an opaque solid background makes the *whole* quad
opaque, border or no border, dashed or not: a dash gap shows the background, an
alpha-bordered ring blends over the background, and the border only grows
inwards from the same antialiased outer edge that the existing `radius + 1`
inset already excludes.

The check is therefore gone, and the effect on the settings screen is the two
largest remaining fills:

- the body under the panel (a plain opaque fill, culled entirely inside the
  panel);
- the scrim inside the panel (a flat translucent quad, so its four bands around
  the panel interior are drawn and the interior is not blended at all).

The panel itself is unchanged: it is still drawn whole, and its border and
rounded corners are painted exactly as before. On 1080x2292 with a
near-full-window panel this is ~2.4M device px of fill and ~2.4M of blend
removed, ~6 ms at the measured rate — more than the gap between 100 and 120 fps.
On a partially-appeared panel nothing changes: the panel's alpha is animated
through its background, so `opaque_rect` still sees `a < 1` and the body and
scrim keep their pixels.

Tests: `a_bordered_panel_hides_the_fills_under_it` (the real scene shape: body,
scrim, rounded bordered panel; four bands for both fills with the exact
remaining area, the panel whole, a transparent border and a dashed border still
covering, and a 90%-alpha panel not covering), and
`opaque_rects_are_conservative` now asserts the bordered interior and that the
background alpha is what decides. Crate suite: 59 tests.

### 7.19 Round seventeen: sprite batches obey their content mask

Section 7.5 gave every quad batch a real scissor: the content mask is a pixel
rectangle, the fragment stage keeps exactly the pixels inside it, so the
rasterizer can be stopped on that rectangle without changing a single pixel. The
sprite batches were left out. `draw_sprites` set the pipeline and the three bind
groups and then issued one `draw` over the whole instance range, so an image
whose `content_mask` clips it to a scroll viewport — every photo in a chat, every
avatar in the list — was sampled over its full bounds and then discarded by
`any(input.clip_distances < 0.0)` in the fragment stage.

Image pixels are the most expensive fragments in the frame (a texture fetch plus
the alignment/gamma/grayscale work), so on a scrolled chat a half-visible photo
was paying for the invisible half. Now:

- `InstanceBindings` carries the content mask of every mono, subpixel and
  polychrome sprite, in instance order (`sprite_masks`);
- `scissor_runs(masks, range, target)` groups contiguous instances with the same
  `scissor_for(mask)` into runs; a mask that misses the target becomes an empty
  run and is skipped;
- `draw_sprites` sets one scissor per run, so a batch whose sprites share a
  viewport mask — the normal case — is still a single draw, and resets the
  rectangle to the full target afterwards because `Surfaces` and any later batch
  expect it.

Exact by the same argument as §7.5: `scissor_for` expands the mask outwards to
whole pixels (a partially covered pixel still runs its fragment) and clamps it to
the target, so the scissor is a superset of what the shader keeps, and the
shader's own mask test is unchanged. Nothing about the geometry, the rounded
corner SDF or the sampling changes.

Test: `sprite_runs_split_on_the_shared_scissor` (shared masks merge into one run,
a different mask splits it, a fully clipped sprite becomes an empty run, and a
subrange only covers its own instances). Crate suite: 60 tests.

---

### 7.20 Round eighteen: the loop reports what the renderer cannot see

The renderer's two-second summary accounts for every millisecond of a frame
except one block: `other = interval - (acquire + render + present)`. On the
120 Hz panel that block is 7.3-14.4 ms per frame — larger than everything the
renderer measures — and it mixes three different owners:

- GPUI's layout, prepaint and paint: the client's real per-frame work;
- the loop's own work between frames (`poll_events`, main-thread tasks, input);
- the pacer waiting for the next vsync, which is idle time and not a cost until
  it pushes the frame past the interval.

From inside `WgpuRenderer::draw` those cannot be told apart, because the frame
starts before `draw` is called: `Window::draw` lays out and paints first, then
hands the finished scene to the renderer.

`gpui-mobile` now measures the other side of that boundary. `frame_report.rs`
records, for every frame the loop draws:

- `tick`, the wall time inside `request_frame()` — layout, prepaint, paint,
  acquire, encode, present and the callbacks the draw raises;
- `gap`, the time from the end of the previous tick to the start of this one —
  the vsync wait plus the loop's own work;
- `wait`, the part of the gap spent blocked in `poll_events`;
- `work`, the rest of the gap — the loop's bookkeeping and input handling
  between two ticks;

and logs a two-second summary (`frames= tick= tick_max= gap= gap_max= wait=
wait_max= work= work_max= cadence=`), the same window the renderer's summary
uses, so the two lines describe the same stretch of time:

```text
layout + prepaint + paint = tick - (acquire + render + present)
```

A screen that misses its vsync now says which side it lost the frame on: a
`tick` over the interval is the client, a `gap` one interval too long is the
wait, and a `tick` whose measured parts do not add up is the renderer.

The mean gap alone cannot separate a met deadline from a missed one — 5 ms is
one skipped vsync at 120 Hz and 2.5 idle intervals at 60 — so every frame is
also classified by its `tick + gap` (start to start) against the pacer's
interval: `cadence=on/late/idle`, where `on` is one interval, `late` is one
extra vsync, and `idle` is a frame the app did not request per interval. An
`idle`-heavy window is why `fps` from the renderer's summary can read 84 on a
screen that is drawing every frame it asks for.

First read from the test device (startup, then a settled chat list):

| term | ms per frame |
| --- | --- |
| `tick` | 6.51 |
| — `acquire` | 0.10 |
| — `render` | 1.07 |
| — `present` | 0.90 |
| — layout + prepaint + paint | 4.44 |
| `gap` | 5.36 |
| interval | 11.92 |

The client's own work is the largest term inside the vsync, twice the
renderer's; the second window also logged `gap_max=469.06ms`, half a second in
which the app wanted no frame, which is exactly the case the cadence split
exists for. At 84 fps mean that window was not missing 30% of its deadlines —
that number has to be read next to `cadence`.

The gap itself was still two things in one number: the vsync block inside
`poll_events` and the loop's own work around it. `wait=` and `work=` now split
it (`work = gap - wait`, with the wait clamped at the gap), so a gap wider than
the interval can be read as a late wake-up or as loop overhead without a
profiler.

Tests: `frame_report`'s eight tests pin the arithmetic and the classification —
the first frame has no gap, a long tick shortens the gap instead of making it
negative, the wait is split out and clamped at the gap, a wait before the first
frame is dropped, a 1.6-interval frame is `late`, a 2.5-interval one is `idle`,
the window closes at two seconds, the totals reset, and the printed line. They
run without a device: `rustc --edition 2024 --test src/frame_report.rs`.

---

### 7.21 Round nineteen: the pacer learns the panel's rate

`REFRESH_INTERVAL` was a hardcoded 16.667 ms, and it was never only the clock
fallback's spacing: it is the unit of the lost-callback watchdog (`two
intervals`) and of the loop's backstop sleep (`two intervals`). On a 120 Hz
panel that made the watchdog wait four vsyncs before recovering a dropped
callback, and it would have capped the clock fallback at 60.

The choreographer already knows the rate: `AChoreographer` hands each callback
its frame time, and consecutive callbacks are some number of refresh intervals
apart. The first version averaged those deltas (EMA, weight 1/8, ~66 ms to
settle at 120 Hz), and the first device log showed why that cannot work:

```text
frame_source: display refresh 8.36 ms (119.6 Hz)
frame_source: display refresh 33.11 ms (30.2 Hz)
frame_source: display refresh 8.33 ms (120.0 Hz)
frame_source: display refresh 16.67 ms (60.0 Hz)
frame_source: display refresh 25.08 ms (39.9 Hz)
```

Our own posts are what move that clock, and a post always lands on a frame
boundary, so the deltas are whole multiples of the panel's interval — 8.3,
16.7, 25.0, 33.3 ms here. Their average measures how fast the app happened to
draw, not the panel. The one sample that is always one vsync is the smallest,
so `RefreshSamples` keeps the last eight deltas and the pacer adopts their
minimum. Eight is long enough for a real rate change to rotate the old minimum
out (66 ms at 120 Hz) and short enough not to lag a display switch. A delta
outside 4-50 ms is the app idling between animations or a rate the fallback
could not follow: the window is cleared rather than averaged across the gap. A
rate change is logged once, so a device log says what the pacer believes:

```text
frame_source: display refresh 8.36 ms (119.6 Hz)
```

Exact by construction — the interval feeds two timers and both want the
display's real rate. Tests: `a_skipped_vsync_does_not_slow_the_estimate`
(deltas of 1, 2 and 3 vsyncs estimate 8.3 ms),
`a_slower_panel_rotates_the_old_minimum_out`, `an_idle_gap_forgets_the_samples`
and `a_faster_panel_tightens_the_backstop_and_the_watchdog`. `gpui-mobile`
keeps them runnable without a device: `rustc --edition 2024 --test
src/frame_pacer.rs` (17 tests).

---

### 7.22 Round twenty: renderer fast path and client caches (December 2026)

One batch across the vendored renderer and the client hot path. Neither half
changes what is on screen: the renderer work is a new pipeline plus exact CPU
cleanup, the client work removes per-frame allocations, per-frame re-layouts
and repeated formatting. **No device measurement is attached to this round yet**
(see the limits at the end); the next step is the same `probe_gpu` / `tick`
round as §7.20-7.21.

#### a) Renderer (`vendor/gpui-pre-wgpu`)

Full diff notes live in `vendor/gpui-pre-wgpu/TAMUCO_PATCHES.md`
("Rounded solid pipeline and per-frame CPU cleanup"). Summary:

- **`quads_rounded` pipeline.** New `QuadRoundedVarying`, `vs_quad_rounded`
  and `fs_quad_rounded` (`src/shaders.wgsl`), used by
  `QuadKind::RoundedSolid`. `prepare_quads` routes `QuadClass::Rounded` here
  when the quad has a solid background, **all border widths zero**, at least
  one non-zero corner radius and any alpha (translucent boards and the AA ramp
  still blend through the normal blend state). The fragment stage is the
  zero-border reduction of `fs_quad`: same `outer_sdf`, same inner SDF cases,
  same `border_sdf < 0.5` mix, the dash branch omitted because it is provably a
  no-op for zero border widths. Bordered and gradient/pattern quads stay
  `General`.
- **Batching consequence.** `RoundedSolid` and `General` are different
  pipelines, so interleaved rounded-solid and general quads sharing a scissor
  now form separate draw runs instead of one `fs_quad` run. `PassState` still
  dedupes the pipeline/bind groups where consecutive runs share them.
- **Interior fast path only for large quads.** `fs_quad_rounded` clips first,
  then returns the interior colour when the fragment is `max_corner_radius + 1`
  inside every edge. The test can only hold for a quad larger than
  `2 * (max_corner_radius + 1)` in both axes, so small pills and buttons
  (height ≤ 2r + 2) correctly take the general corner SDF; they are not
  accelerated by the shortcut, only by the cheaper pipeline.
- **`quad_sdf_impl` without `sqrt` on interior points.** The
  `corner_radius == 0` case and an interior point (both components inside the
  inset quad) now return `max(p) - radius` directly. This also applies to the
  sprites and shadows that share `quad_sdf_impl`.
- **Sampling.** `fs_mono_sprite` clips against `clip_distances` before sampling
  and uses `textureSampleLevel(..., 0.0)`; `fs_path` samples its single-mip
  intermediate with `textureSampleLevel(..., 0.0)` as well (level 0 is what the
  implicit sample chose; no derivatives in non-uniform control flow).
- **Per-frame CPU cleanup** (`src/wgpu_renderer.rs`):
  - `FrameScratch` on `WgpuRendererCore` reuses the working arrays, cover
    vectors, quad/sprite masks and path vertices across frames;
    `WgpuRendererCore::recycle` returns the frame's buffers from
    `InstanceBindings`.
  - `subtract` returns `SmallVec<[Bounds<ScaledPixels>; 4]>` (four bands at
    most), removing the per-quad `Vec` allocation (`wgpu_renderer.rs:4020-4024`).
  - `scene.batches()` is collected once per frame into a
    `SmallVec<[PrimitiveBatch; 16]>` shared by bind-group preparation, the
    batch loop and the root-fill test.
  - `PassState` skips repeated `set_pipeline` / `set_bind_group` calls inside a
    render pass and holds `Arc<wgpu::BindGroup>` per slot compared with
    `Arc::ptr_eq`, so a transient bind group (a path batch's vertex binding or
    the path intermediate texture) stays alive until replaced and a cached
    address can never be reused for a different group.
  - `draw_sprites` walks scissor runs inline (no `Vec` per sprite batch).
  - `render_frame` compares `GlobalParams`/`GammaParams` bytes with the last
    written ones and skips the three `queue.write_buffer` calls when viewport,
    alpha mode and gamma are unchanged.
  - `empty_instance_bind_group` is created lazily and dropped when the
    instance buffer grows, so it never pins a replaced 2 MiB buffer.

Tests: crate suite `cargo test --features test-support` in the vendored crate —
62 passed on a Windows host. New tests
`prepare_quads_routes_rounded_solids_to_the_rounded_pipeline` and
`rounded_solid_bands_keep_their_original_bounds`; the existing naga validation
tests compile the new entry points. The headless pixel-equivalence tests are
`cfg(target_os = "linux")` and did **not** run here — a follow-up on Linux
should compare a `RoundedSolid` scene against the same scene forced to
`General` (alpha 1.0 and 0.5, a partial content mask, an overlapping later
opaque quad, and a small pill that takes the general SDF path). Probe stays
opt-in: `GPUI_FRAME_PROBE=once|repeat[:N]`, same counters (`qcr`/`qcb`/`qcg`,
`qf`, `sq`, `probe_gpu`).

#### b) Client (`src/client`)

281 library tests pass; `cargo check --all-features` with `-D warnings` exits 0.
Fourteen new unit tests cover the caches and invariants below.

- **C3 — value caching in hot widgets.** `HexColor` (`theme.rs:292-330`) keeps
  the hex text and the parsed `Rgba` side by side (`as_str` / `is_valid` /
  `rgba`), so painting never re-parses a colour; serde still reads and writes a
  plain hex string (`#[serde(from = "String", into = "String")]`).
  `TextField` holds a `Copy` `FieldStyle` of six `Rgba` values
  (`widgets/text_input/field.rs:80-104`) instead of cloning the `Theme` per
  field per frame, and builds a caret element id only when the field is focused
  (`field.rs:564-592`, `text_input/layout.rs:56-69`).
- **C2 — theme editor rows.** `ColorRow` precomputes its `label` and
  `field_id` (`frames/settings/theme.rs:31-36`); the swatch colour is cached
  per row and re-parsed only when the row text changes
  (`theme.rs:79-90`, test `swatch_cache_follows_the_row_text`).
- **C1 — appear animations no longer tween the panel width.** Animating the
  width changed `wrap_width` on every frame and missed the `LineLayoutCache`
  for all text inside the panel. The panels now keep a constant width and
  animate opacity plus a 14 px translate: `frames/settings/page.rs:44-71`,
  `frames/chat_info.rs:117-144`, `frames/account_dialog.rs:48-73`,
  `frames/account_transfer.rs:102-130`, `frames/chat_dialog.rs:101-264`,
  `frames/recovery_dialog.rs:27-35`, `frames/server_dialog/render.rs:22-30`,
  `frames/servers.rs:24-32` (`settings_overlay`). All nine use the same shape:
  `let panel_width = (...)`, fixed `.w(px(panel_width))`, `.opacity(appear)`
  and `.mt(px((1.0 - appear) * 14.0))`, with the panel width computed outside
  the tween. Verification: `grep` over `src/client` finds no remaining
  `0.92 + 0.08 * appear` (or any other width scaling by `appear`); library
  tests 281 passed and `cargo check --all-features` under `-D warnings` exits 0
  (reported for the follow-up; not re-run by the docs pass).
- **C6 — mobile slide: constant geometry, offsets only.** The bar is no longer
  shrunk with the tween (`frames/main/render.rs`), so the body is not re-laid
  out on intermediate frames. First version (§7.22): constant-height bar dropped
  at `chat_slide >= 1.0` (approved trade-off: the bar disappeared at the end of
  the slide instead of shrinking smoothly). **Revised in §7.25**, removing the
  trade-off: the chat pane is mounted at the root with a constant
  `content_height` and only `top = chat_pane_top(H, slide)` /
  `left = chat_pane_left(width, slide)` move; the top bar keeps a constant slot
  height and its content is translated up by `topbar_exit_offset(H, slide)`
  and clipped by `overflow_hidden`, so the visible strip shrinks to zero as
  the pane rises. No width or height is tweened and the message list is never
  re-laid out on an animation frame; helpers and unit tests live in
  `frames/main/render.rs`.
- **C4/C7 — message list per-frame allocations.** The row closure takes `Arc`
  snapshots of the pending queue, chats and audio state (`message_list`,
  `frames/chat/messages.rs:51-90`), so cloning a handle replaces copying the
  vectors per row (the pending snapshot itself is still one
  `pending_messages` copy plus filter/collect per frame). `WrappedWidthCache`
  is bucketed by a hash of the identity and lookup takes borrowed fields, so a
  cache hit allocates no `SharedString` (`messages.rs:380-540`); the run list
  fingerprint is computed once when the runs are built (`runs_fingerprint`,
  `messages.rs:534`); row element ids (fade, text, spinner) are memoized in a
  256-entry thread-local cache (`row_element_id`, `messages.rs:254-290`);
  `message_time_label` is memoized per `sent_at` with a fixed system time zone
  (`messages.rs:893-935`); one `SharedString` text payload is shared by the
  styled text, the copy payload and the selection element (`messages.rs:1387`).
- **C5 — chat-list subtitle and account identity.**
  `NetState::chat_subtitle(Option<usize>, Uuid) -> Arc<str>`
  (`net/chats.rs:801-840`) memoizes `author: preview` in a 4096-entry
  thread-local cache (`SUBTITLE_CACHE`, cleared when full) keyed by server
  index and chat; an entry is reused only while its source message still
  matches (same `uuid`/`sent_at` and `Arc::ptr_eq` on author, content and
  attachments), and `None` (no server) short-circuits to «Нет сообщений».
  `chatlist.rs` memoizes the account identity and falls back to the shared
  `config.profile` when no servers are configured (`account_identity`,
  `chatlist.rs:388-418`, tests
  `account_identity_falls_back_to_the_shared_profile_without_servers`,
  `account_identity_prefers_the_server_profile_override`).
  Test: `chat_subtitle_is_reused_until_the_preview_changes` (`net/tests.rs`).
- **C8 — upload animation probe order.** `sync_upload_animations`
  (`frames/chat/composer.rs:103-124`) checks `net.upload_progress` first with a
  single lock and only then `is_uploaded` / `upload_error`; the invariant is
  that progress, uploaded and error are mutually exclusive, so a queued upload
  (the common animating case) costs one lock and allocates no key.

New tests worth naming: `wrapped_width_cache_reuses_a_key_and_stays_bounded`,
`wrapped_width_cache_separates_identities_that_share_a_bucket`,
`wrapped_width_cache_clear_drops_buckets_and_count`,
`row_element_ids_are_stable_across_frames`,
`row_element_id_cache_stays_bounded`,
`message_time_label_is_memoized_consistently` (`frames/chat/tests.rs`).

**Limits of verification.** No device numbers for this batch: the renderer's
headless pixel tests did not run on Windows and the client caches have no
per-frame cost measurement on the phone. What is certain by construction is the
pixel output (the rounded pipeline is the zero-border reduction of `fs_quad`,
and the CPU changes only reuse or skip work) and the invariant tests. What
needs a device round: `probe_gpu` and `probe_scene` (`qc`, the `qcr`/`qcb`/`qcg`
split, `qf`) before and after on the theme page and a dialog, `tick` from §7.20
during an appear animation and the mobile slide, and `cadence` to confirm the
animations did not turn idle frames into late ones.

### 7.23 Round twenty-one: retained history cap and net snapshots (January 2027)

No UI/frame files were touched in this round; the remaining wiring for the UI
team is listed at the end.

- **P4 — history cap.** `HISTORY_RETAINED_PAGES = 64` pages
  (`HISTORY_RETAINED_MESSAGES = 2048` messages) per chat in `net.rs`.
  `store_history` trims the merged page set to the newest window,
  `store_message` evicts the oldest entry when a live message lands on a full
  window, and `load_chat_cache` trims an oversized cache file on load. The
  pagination cursor stays `messages.first().sent_at`: below the cap it is the
  oldest retained message and contiguous with the server's older pages, and at
  the cap `request_older_history`/`retry_history` refuse instead of fetching a
  page that would only be dropped again. Because the trim always removes a
  prefix older than every previously retained message,
  `sync_message_list`'s `partition_point(|m| sent_at < old_first)` prepend
  count stays exact and the list keeps its shape; a live message at the cap
  keeps the array length, so the row count does not change either.
  `ChatHistoryStatus` gained `capped: bool`; `has_more` clears when the cap
  blocks further pages. **Stale page errors at the cap:** `retry_history` clears
  `state.error` before it refuses at the cap, and `store_message` clears it
  **unconditionally** once the retained window reaches the cap — not only when a
  message was evicted or `has_more` was still set, because a late
  `fail_history` can arrive after the cap flags already settled. `history_footer`
  prioritises Failed over Capped, so a failed page left behind would keep a
  «Повторить» control whose click is a no-op. **Revision bumps on refusal:**
  `request_older_history` and `retry_history` call `bump_revision()` when their
  cap refusal actually changes state (cleared error, or a `capped`/`has_more`
  flip) and do not bump when it changes nothing; the caller may skip
  `cx.notify()` on a `false` return, so the idle 500 ms revision poll repaints
  the cleared footer. Tests:
  `trim_retained_history_keeps_the_newest_entries`,
  `history_pages_prepend_under_the_cap_and_keep_the_cursor`,
  `history_retention_caps_the_newest_pages_and_stops_paging`,
  `history_retention_trims_a_partial_page_at_the_cap`,
  `live_message_at_the_retention_cap_evicts_the_oldest`,
  `failed_older_page_error_is_cleared_at_the_retention_cap`,
  `retry_history_at_the_cap_clears_a_late_failed_page`,
  `cap_refusals_bump_the_revision_only_when_state_changes`,
  `live_message_filling_the_cap_clears_a_late_failure`,
  `live_messages_at_the_cap_set_flags_without_prior_history_state`,
  `chat_cache_load_trims_to_the_retention_cap`.
- **P3 — net snapshots.** `NetState::statuses()` returns a cached
  `Arc<[ServerStatus]>` invalidated by `status_revision` (bumped by
  `start_attempt`, `set_runtime` on an actual status change, `update_server`,
  `add_server` — the latter **while still holding `runtimes`**, so a concurrent
  `statuses()` cannot snapshot the new runtime list under the old revision), so
  repeated reads per frame no longer lock `runtimes` or allocate.
  `metadata_revision()` lets the UI skip `adopt_server_metadata`; `set_metadata`
  compares the whole `ServerMetadata` with derived `PartialEq` (keeps every
  current and future field in the comparison) and skips both revision bumps when
  a reconnect advertises identical metadata.
  `registration_requests()` returns a shared `Arc<Vec<RegistrationRequest>>`.
  Tests: `statuses_snapshot_is_cached_until_a_status_changes`,
  `metadata_revision_moves_only_when_metadata_changes`,
  `registration_requests_snapshot_is_shared_until_it_changes`.
- **Deferred to the UI/platform team (not touched here):**
  - `frames/main/state.rs::adopt_server_metadata`: gate on
    `net.metadata_revision()` (store an `Option<u64>` on `MainView`; capture
    the revision at entry, run the scan, store the captured pre-scan revision
    afterwards).
  - `frames/main/render.rs::render`: hoist `let statuses = net.statuses();`
    before the overlay block and pass `&statuses` to both
    `servers::settings_overlay` calls (lines 453 and 564).
  - `frames/chat/messages.rs::history_control`: show a "newest part of
    history" hint when `history.capped` is set instead of «Начало истории».
  - `Arc` config/theme globals in `client/app.rs` + `frames/main/render.rs`
    (see §8 P3).
- Validation: `RUSTFLAGS="-D warnings" cargo check --all-features` exits 0;
  `cargo test --features client,desktop` passed (306 lib tests, including 39
  in `net::tests` with 9 new ones); `rustfmt --edition 2024` on the touched
  files. Five follow-up cap-error tests listed above
  (`failed_older_page_error_is_cleared_at_the_retention_cap`,
  `retry_history_at_the_cap_clears_a_late_failed_page`,
  `cap_refusals_bump_the_revision_only_when_state_changes`,
  `live_message_filling_the_cap_clears_a_late_failure`,
  `live_messages_at_the_cap_set_flags_without_prior_history_state`) landed
  after that run — `net::tests` holds 44 tests now; they are not part of the
  306/39 numbers, and the suite was not re-run by the docs pass.

**Cross-reference (updated in §7.24):** three of the four UI follow-ups listed
above landed in the next batch — the `metadata_revision` gate in
`adopt_server_metadata`, the hoisted `net.statuses()` snapshot in
`frames/main/render.rs` and the "newest part of history" hint for `history.capped`
in `history_control`. The `Arc` config/theme globals in `client/app.rs` +
`frames/main/render.rs` remain deferred (see §8 P3).

### 7.24 Round twenty-two: theme v2 UI, icon set, renderer follow-ups (January 2027)

One UI batch (theme v2, UI kit, vector icons, full-screen migration, the UI
half of the P3 items) plus the two renderer follow-ups that §8 had left open
(`BorderSolid` pipeline, one instance bind group per frame). The UI half is
visual by design and **has no device measurement attached** — see the limits at
the end. Full contract of the theme/kit/icon layer: [`docs/UI_KIT.md`](UI_KIT.md).

#### a) Renderer (`vendor/gpui-pre-wgpu`) — follow-ups to §7.22

Full diff notes: `vendor/gpui-pre-wgpu/TAMUCO_PATCHES.md`, section "Bordered
solid pipeline, and one instance bind group per frame".

- **`BorderSolid` pipeline (the remaining `fs_quad` split).** `fs_quad`'s body
  from the `unrounded` test onward is extracted into one shared
  `quad_shape_color(...)` helper (corner/border SDF, ring, dash branch,
  `over`/`mix`, `blend_color`); `fs_quad` keeps `gradient_color` and calls the
  helper, so the two pipelines cannot drift. New `QuadBorderedVarying` /
  `vs_quad_bordered` / `fs_quad_bordered` (7 varyings instead of 10),
  `WgpuPipelines::quads_bordered`, `QuadKind::BorderSolid`; `prepare_quads` maps
  `QuadClass::Bordered` here and keeps `QuadClass::Gradient` on `General`.
  `qcb` in `probe_scene` now reports the `quads_bordered` area, `qcg` stays
  `fs_quad`. This is the pipeline that covers the settings panel's
  `bg(panel).rounded_border_1()` quad (its opaque background means `border_hole`
  does not cut it to a ring).
- **One instance bind group for the whole buffer.** The per-frame
  `create_bind_group` calls (six primitive arrays plus one path batcher, and one
  more for the path intermediate texture in non-direct path mode) are gone.
  `instance_slot(..)` rounds each allocation offset up to
  `lcm(alignment, stride)` so a draw addresses its range with
  `first_instance = offset / stride` against a whole-buffer binding;
  `WgpuResources::instance_data_bind_group` is created lazily per allocation
  and nulled by `grow_instance_data`, `path_intermediate_bind_group` is cached
  next to the view. Binding 1 is now the same `Arc` for every draw, so
  `PassState` sets it once per render pass. **Dynamic offsets were rejected on
  purpose** (wgpu 30 requires a fixed binding size with `has_dynamic_offset`, so
  a whole-buffer binding cannot be shifted; absolute indexing costs no memory
  and no group).
- **Binding size alignment.** Because the group covers the whole buffer, its
  effective size is the buffer size, which wgpu-core rejects unless it is a
  multiple of 4 (`UnalignedEffectiveBufferBindingSizeForStorage`).
  `storage_instance_buffer_limit` and `clamp_storage_instance_buffer_size`
  therefore round the storage limit and the clamped (non-power-of-two) capacity
  **down** to a multiple of 4; the 16-byte minimum slot still fits for any limit
  >= 16.
- **Deferred:** a `Gradient` pipeline. `gradient_color` is the expensive part of
  a gradient fragment and cannot be removed by a split; a `QuadClass::GradientFlat`
  + `fs_quad_gradient` follow-up is planned but should land only when `qcg` from
  `GPUI_FRAME_PROBE=repeat` justifies a fifth pipeline.
- **Tests:** crate suite `cargo test --features test-support` in the vendored
  crate — 67 passed (was 62). New:
  `prepare_quads_routes_solid_borders_to_the_bordered_pipeline`,
  `border_solid_bands_keep_their_original_geometry`,
  `shader_record_strides_match_rust_record_sizes`,
  `instance_slots_are_stride_aligned_and_disjoint`,
  `storage_instance_buffer_limit_rounds_down_to_binding_alignment`. The headless
  pixel-equivalence tests are `cfg(target_os = "linux")` and did **not** run on
  this Windows host (still open, see §8).

#### b) Theme v2 (`src/client/theme.rs`, `src/client/frames/settings/*`)

- **Tokens.** `ThemeColors` now has 32 tokens: the 19 legacy names plus 13
  semantic ones (`surface`, `surface_alt`, `border`, `accent_pressed`,
  `accent_soft`, `on_accent`, `message_own_text`, `overlay_scrim`, `focus_ring`,
  `danger_soft`, `success_soft`, `warning_soft`, `shadow`). `entries()` returns
  the stable grouped order (`COLOR_GROUPS`), `color_mut(index)` /
  `color_index(key)` / `color_label(key)` address it; `rgba_values()` and
  `same_colors()` compare parsed colours.
- **Styles.** `ThemeStyle` = `Calm` / `Glass` / `Compact` (persisted in the
  theme file, lenient deserialize unknown → `Calm` + load warning). Style-aware
  helpers on `Theme`: `panel_bg()`, `overlay()`, `border()`, `shadow()`,
  `radius()`, `control_radius()`, `control_height()`, `surface_alpha()`,
  `focus_ring()`, `is_glass()`, `is_compact()`. `apply_style` installs the new
  style's metric defaults only while the current metrics still match a style
  default, so editor-customized metrics survive a style switch.
- **Presets and accents.** `ThemePreset` (5: `SlateDark` default, `Midnight`,
  `Graphite`, `PaperLight`, `MistLight`) and `AccentChoice` (7: `Slate`,
  `Teal`, `Violet`, `Rose`, `Amber`, `Green`, `Sky`), each with a dark and a
  light 8-slot `AccentPalette`. `Theme::apply_accent` / `apply_preset` keep the
  theme's polarity and the selected style.
- **Legacy handling.** Missing v2 tokens are derived from the file's own
  colours (`ThemeColorsRaw`), and the exact stock `"Tamuco Dark"` file of earlier
  releases is migrated once to `Tamuco Slate` (atomic save); a customized legacy
  file is never rewritten. New tests in `theme.rs` cover derivation, presets'
  contrast (light and dark), accent families, style persistence, metric
  preservation across style changes and the legacy migration cases.
- **Theme editor (`frames/settings/theme.rs`, `appearance.rs`).** Presets, style
  `SegmentedControl`, accent chips and the three metric sliders mutate the draft
  and resync cached data; painting parses no hex string and formats no number.
  Sliders preview live (`on_change` → `MainView::preview_theme_edit`, in-memory
  only) and persist once on release (`on_commit` → `commit_theme_edit` →
  `apply_theme_edit` → `persist()`, which writes only when the pretty JSON
  changed). `persist` / `sync_from_preview` adopt the preview into `base`
  (valid rows applied, invalid rows keep their previous colour); `apply_style`
  and `apply_accent` sync typed rows first, so hex edits survive a resync.

#### c) UI kit and full-screen migration (`src/client/widgets/kit/**`, `frames/**`)

- **`KitStyle`** (`kit/mod.rs`) is a `Copy` snapshot of the tokens the kit paints
  with (all `Rgba`, already style-adjusted `panel`/`border`/`overlay`, the
  resolved metrics and `glass`/`compact` flags). Screens build it once per frame
  and pass it to the `with_kit` / `from_kit` / `from_kit_variant` constructors;
  no widget clones `Theme` or parses a hex string.
- **Components:** `Button` (4 variants, 3 sizes, disabled, leading/trailing),
  `IconButton`, `Card`, `ListRow`, `Badge`/`BadgeTone`, `SectionHeader` +
  `section_caption`, `divider`/`Divider`, `SettingRow`, `Chip`,
  `SegmentedControl<T>`, `Switch`, `Checkbox`, `Slider`, `ProgressBar`,
  `Spinner` (reserved) and `Modal`. Helper wrappers `change_handler` /
  `slider_change` / `commit_handler` bind `cx.weak_entity()` view methods.
- **`Modal`** owns the full-window scrim (`theme.overlay()` faded by `appear`)
  and a centered scrollable panel of a **constant** `panel_width`; the appear
  animation is opacity plus `.mt(px((1.0 - appear) * 14.0))` only, which is the
  §7.22 (C1) rule expressed once in the kit. The panel stops left mouse-down
  propagation so `on_backdrop` only sees presses outside it. Caller supplies
  both element ids (`scroll_id`, `close_id`).
- **`Slider`** keeps its drag state in a thread-local `Weak` map keyed by
  `ElementId`, paints track/fill/thumb with `paint_quad` (no path pass), and
  splits live preview (`on_change` on press and every drag sample) from
  persistence (`on_commit` once on mouse up, pointer loss or touch end/cancel).
  Either callback alone installs the drag listeners, so a commit-only slider is
  live.
- **Migration:** every screen, dialog, menu, chat and media-viewer render module
  now imports `widgets::kit` and/or `widgets::icons` — settings pages
  (`settings/{page,appearance,memory,plugins}.rs`), dialogs/overlays
  (`servers.rs`, `account_dialog.rs`, `account_transfer.rs`,
  `recovery_dialog.rs`, `chat_dialog.rs`, `chat_info.rs`,
  `server_dialog/{render,widgets}.rs`), drawer (`menu/{drawer,rows,account,updates}.rs`),
  chat (`chat.rs`, `chat/{messages,attachments}.rs`, `chatlist.rs`),
  `compact.rs`, `main/render.rs`, `widgets/topbar.rs`,
  `media_viewer/controls.rs`. `chat_info` keeps its own scrolling panel rather
  than `Modal` but applies the same constant-width appear shape, the overlay
  token and `.occlude()` before its backdrop handler.

#### d) Vector icon set (`src/client/widgets/icons.rs`)

- `Icon` enum with 31 glyphs (`ALL: [Icon; 31]`, `strum::EnumCount` /
  `VariantArray`); `icon(glyph, color: Rgba, size: f32)` paints on a 24×24 design
  grid as `paint_quad` shapes and `PathBuilder` meshes inside one `canvas` —
  no glyph fonts, no Unicode symbols, no div-built icons, no image assets.
  Stroke `2.0` grid units with a `1.6` px floor; chevrons `2.6`.
- Quad-only glyphs cost 1–3 `paint_quad` calls; outline/filled glyphs tessellate
  a fresh path each frame (no per-glyph cache yet — noted as a possible later
  optimisation). Nothing allocates in layout, reads the theme or builds a `Vec`
  in the paint closure.
- `paint` has no wildcard arm and the unit test `registry_matches_the_enum`
  compares `ALL` with `Icon::COUNT` / `Icon::VARIANTS`, so the enum and the
  registry cannot drift. Non-icon canvases stayed where they are: QR, sliders
  and timeline/seek bars, upload/audio progress rings, the pending spinner,
  caret/selection, and the drawer-swipe and viewer-pan gesture zones.

#### e) P3/P4 items closed in this batch

- `frames/main/state.rs::adopt_server_metadata` gates on
  `net.metadata_revision()` (`MainView::metadata_revision: Option<u64>`): the
  revision is captured at entry, returned early on a match, and the captured
  pre-scan revision is stored after the scan so metadata that lands mid-scan is
  picked up on the next frame. The per-frame config scan no longer runs when
  nothing changed.
- `frames/main/render.rs::render` hoists `let statuses = net.statuses();` once
  before the overlay block and passes `&statuses` to both
  `servers::settings_overlay` calls (was two `&net.statuses()` temporaries).
- `frames/chat/messages.rs::history_control` paints «Показана последняя часть
  истории» when `history.capped` is set instead of falling through to «Начало
  истории».
- `frames/main/state.rs::sync_recovery` reads the shared
  `net.registration_requests()` `Arc` snapshot instead of cloning the list.
- Still deferred: `Arc` config/theme globals in `client/app.rs` +
  `frames/main/render.rs` (§8 P3); `frames/main/render.rs` still clones
  `ClientConfig` and `Theme` per frame.

**Cross-reference (updated in §7.25):** the theme editor's appearance grid,
the Glass opacity/matte parameters and the animation waves (including the
revised mobile pane/top-bar transition that replaces the C6 trade-off) landed
as a follow-up UI batch; see §7.25.

**Limits of verification.** No device numbers for this batch: the theme/kit/icon
changes are visual and their cost is unit-tested (`KitStyle` snapshot matches
the theme tokens, `Theme` contrast/style/preset tests, icon registry test) but
not profiled on the phone, and the renderer's Linux pixel-equivalence tests did
not run on this Windows host. What needs a device round: a visual pass over the
three styles, five presets and seven accents on desktop and Android; `probe_gpu`
/ `probe_scene` (`qcb` now on the bordered pipeline, `qf`, `qcg`, `sq`) before
and after on the theme page; `tick` during an appear animation and the mobile
slide; `cadence` to confirm nothing turned idle frames into late ones; and a
Linux run of the headless `RoundedSolid` / `BorderSolid` byte-equivalence
tests.

### 7.25 Round twenty-three: appearance grid, Glass parameters, animation waves (January 2027)

A follow-up UI batch on top of §7.24 (plus a separate attach-sheet/media
library feature landing concurrently, not covered here — see §7.26). It is
**not profiled on a device**; the limits are at the end. Contract details for the kit and
theme tokens live in [`docs/UI_KIT.md`](UI_KIT.md).

#### a) Kit and appearance page (`widgets/kit/**`, `frames/settings/appearance.rs`, `frames/settings/theme.rs`)

- **`LabelAlign { Center, Start }`** (`widgets/kit/mod.rs`; `Center` is the
  default). `Button::label_align` and `SegmentedControl::label_align` set it;
  `Start` left-aligns the label with symmetric horizontal padding
  (`px(kit.small_spacing)`) and truncates inside a flex-1 wrapper. Applies to
  the style and window-background `SegmentedControl`s and the reset button.
- **Fixed widths.** `Card::width`, `Chip::width` (fixed px, left-aligned
  content, chip truncates) and `Slider::value_width` (fixed, right-aligned
  value column so growing numbers never shift a slider header). The Appearance
  page derives one static column width per edit session:
  `grid_column_width(content_width, gap) = floor((content_width - gap) / 2)`
  (`.max(1.0)`), computed from the modal's inner width (`panel_width - 2 *
  (kit.spacing + 4.0) - 2.0`, `frames/settings/page.rs`) and the frozen tile
  gap. Preset `Card`s and accent `Chip`s form an equal-width two-column grid;
  the window background appears as a full-width `SegmentedControl` with
  `LabelAlign::Start`; chat-info members render as full-width left-aligned
  `ListRow`s.
- **`KitStyle::with_layout_of(layout)`** copies `spacing`, `small_spacing`,
  `control_height` and the three font sizes from `layout`, keeping colours,
  radius and style flags live.
- **Theme editor frozen layout.** `ThemeEditDraft` keeps
  `layout: KitStyle`, captured in `new` from `KitStyle::from_theme(&base.clone().scaled(scale))`;
  `freeze_layout(live)` returns `live.with_layout_of(&self.layout)` and the
  appearance body lays out with it. Dragging density/font (or switching style)
  previews the live theme in the rest of the app but never reflows the editor
  above the finger; the frozen layout is set at draft creation, so a style
  switch does not change the editor's own layout metrics until the page is
  reopened. Only colours/radius/style flags stay live. No per-frame relayout:
  preview edits repaint with the same geometry.
- Tests (from source, not re-run by this docs pass):
  `layout_snapshot_freezes_spacing_and_fonts_but_keeps_colors_and_radius`
  (`widgets/kit/mod.rs`),
  `layout_kit_stays_frozen_while_preview_metrics_change`
  (`frames/settings/theme.rs`).

#### b) Glass theme parameters (`src/client/theme.rs`, `frames/settings/{theme,appearance}.rs`, `frames/main/settings_actions.rs`)

- **Fields.** `Theme` gained `glass_opacity` (`0.40..=1.0`, default `0.80`)
  and `glass_matte` (`0.0..=1.0`, default `0.50`). `ThemeRaw` keeps both
  optional: files written before them load with the style's defaults (Glass
  `0.80` / `0.50`, Calm/Compact `1.0` / `0.0`). `Theme::normalize` clamps both
  (non-finite -> style default). `apply_style` installs the new style's values
  (re-applying Glass keeps the user's values) and neutralizes them on
  Calm/Compact; `apply_preset` reinstalls the selected style's defaults, like
  the metrics.
- **Tokens.** `surface_alpha()` = `glass_opacity` for Glass (`1.0` otherwise);
  new `matte()`, `frost()` (near-white on dark themes, cool haze on light),
  private `frosted()` (mix toward `frost()` by `matte * 0.30`, alpha kept),
  and `surface_alt()`; `panel_bg()` = frosted `surface` with alpha multiplied
  by `surface_alpha()`; Glass `overlay()` = `scrim.a * (0.60 + 0.40 *
  surface_alpha)`; Glass `border()` = 30 % toward `text_primary`, then mix
  toward `frost()` by `matte * 0.35` and alpha `+ matte * 0.20`; `shadow()`
  alpha scaled by `1.0 - 0.40 * matte`. `KitStyle::from_theme` uses these
  helpers and carries a `frost` tint.
- **No blur, no grain.** `gpui-pre` 0.3.12 has no blur API and no image
  tiling/repeat; matte is a milky tint + lighter border sheen + softened
  shadow, not a shader. A Glass panel stays one plain quad (no extra pass), so
  the cost is token arithmetic, not fill rate.
- **Editor.** Cached labels `glass_opacity_label` / `glass_matte_label` in
  whole percents (`"80 %"`) refreshed by `refresh_glass_labels`;
  `set_glass_opacity_fraction` / `set_glass_matte_fraction` store whole
  percents; `sync_from_preview` copies both and `persist` includes them; the
  «Стекло» section with sliders «Прозрачность» / «Матовость» renders only for
  `ThemeStyle::Glass`. Actions `set_theme_glass_opacity` /
  `set_theme_glass_matte` (`frames/main/settings_actions.rs`) follow the
  preview/commit contract (`preview_theme_edit` -> `commit_theme_edit`).
- **Known scope:** surfaces painted from raw tokens (chat background
  `colors.chat`, top bar `colors.top_bar`, desktop root
  `colors.window_background`, message bubbles, raw `colors.surface_alt` reads)
  are not affected by `glass_opacity` / `glass_matte` / style.
- Tests (source): `glass_params_default_per_style_and_round_trip`,
  `theme_without_glass_fields_gets_style_defaults`,
  `apply_style_resets_or_neutralizes_glass_params`,
  `glass_opacity_and_matte_drive_the_theme_tokens` (`theme.rs`);
  `glass_kit_tokens_follow_opacity_and_matte` (`widgets/kit/mod.rs`);
  `glass_sliders_map_fractions_labels_and_follow_style`,
  `persist_writes_glass_parameter_changes` (`frames/settings/theme.rs`).

#### c) Animation waves 1 and 2

- **Mobile pane and top bar (revises §7.22 C6).** The chat pane is mounted at
  the root as an absolute wrapper with `w_full`, `h(content_height)` and
  `overflow_hidden`; its child keeps the full `content_height` and is placed
  with `top(chat_pane_top(theme.metrics.top_bar_height, slide))` and
  `left(chat_pane_left(layout.width, slide))`, carries `.occlude()` and the
  `dismiss_text_input` mouse-down handler (it left the body). The app top bar
  keeps a constant `top_bar_height` slot (`overflow_hidden`) with its content
  translated by `topbar_exit_offset(bar_height, slide)`; the bar is mounted
  while `chat_slide < 1.0 || chat_closing`. No width/height tween; the message
  list is not re-laid out. Helpers + tests
  `mobile_chat_pane_glides_up_in_step_with_the_top_bar` and
  `mobile_chat_pane_offsets_clamp_out_of_range_slides` in
  `frames/main/render.rs`.
- **Single animation clock.** `MainView::is_animating(now)`
  (`frames/main/state.rs`) is the one source `render` uses for
  `window.request_animation_frame()`; it now includes
  `server_dialog.advanced_anim`, `settings::memory::cache_menu_animating(now)`
  (only while the Memory page is shown), `chat_info.tab_anim`,
  `kit::controls::toggles_animating(now)` and `MediaViewer::is_animating(now)`
  on top of the existing tweens.
- **Media viewer entrance and controls** (`frames/media_viewer.rs`,
  `frames/media_viewer/render.rs`, `frames/main/media.rs`). The media block
  rises `VIEWER_APPEAR_SLIDE = 12 px` while fading (`viewer_appear_offset`),
  chrome/close-button/counter/rotate controls fade with `appear`, and the
  video control bar fades with `appear * controls_anim`. `controls_anim` is a
  140 ms EaseOutCubic tween (show / auto-hide) retargeted once per frame by
  `MediaViewer::sync_controls_anim` from `sync_media_viewer`; closing
  reverses the entrance. The Android native surface path still receives the
  fitted media rect unchanged (the entrance offset is on the GPUI layer).
- **Server dialog «Advanced»** (`frames/server_dialog/draft.rs`,
  `render.rs`, `frames/main/server_edit.rs`). `advanced_anim` is a 150 ms
  EaseOutCubic tween with `.opacity(advanced)` and
  `.mt((1.0 - advanced) * 8.0)`; the section stays mounted while open or
  `advanced > 0.001`; a dialog opened with it expanded starts settled at `1.0`.
- **Memory cache server dropdown** (`frames/settings/memory.rs`). Thread-local
  `CACHE_MENU_TWEEN`, 140 ms EaseOutCubic, opacity + `mt((1 - p) * 6.0)`,
  retargeted once per frame from `MainView::render` via
  `sync_cache_menu_anim`; mounted while open or `p > 0.001`.
- **Chat-info tabs** (`frames/chat_info.rs`, `frames/main/chat_info_actions.rs`).
  `SegmentedControl::selection_position(f32)` is opt-in: one absolute pill at
  relative `left`/`w` from `segment_indicator(position, option_count)` over
  gap-less flex cells, label colours lerped by `mix` weight; without it the
  default instant per-segment highlight is unchanged.
  `ChatInfoDraft::start_tab_transition` runs a 200 ms EaseInOutCubic crossfade
  + 28 px horizontal slide (`TAB_TRANSITION`, `tab_slide_offset`, `tab_fade`,
  `tab_indicator_position`); the outgoing page is rendered passive (no
  handlers) with `.occlude()`; a rapid reverse rewinds from the current
  progress; subpages jump instantly (`jump_to_page`). The two tab pages keep
  separate `ScrollHandle`s and ids (`chat-info-body-info` /
  `chat-info-body-notifications`). Tests:
  `tab_slide_moves_layers_in_opposite_directions`,
  `tab_fade_crossfades_the_two_layers`,
  `tab_indicator_follows_the_transition_progress`,
  `tab_index_maps_only_the_two_tab_pages`.
- **Switch / Checkbox** (`widgets/kit/controls.rs`). Thread-local `TOGGLE_ANIMS`
  keyed by `ElementId`, 150 ms EaseOutCubic: switch knob moves via relative
  `left` offset and colour mixes, checkbox fills/borders mix and its dot fades
  (`opacity(fraction)`); first appearance starts settled; stale entries are
  pruned after 2 s in `toggles_animating(now)`. Tests:
  `switch_knob_travels_between_the_track_ends`,
  `toggle_animation_settles_at_its_target`.
- **No reduced-motion mechanism** exists in the client; the transitions run
  unconditionally.

#### d) Verification limits

No device or profiler round was run for this batch and the docs pass did not
run `cargo test`. The last reported library test count before this batch was
**352** (an unverified figure carried from the working session; the attach-sheet
media library backend lands concurrently and will change it — that follow-up
batch is covered in §7.26). The new tests
named above are unit invariants (geometry offsets, indicator/fade/strip math,
tween settle/prune, glass token formulas); visual feel, per-frame cost and
touch behaviour on the phone are **not verified on device**. What needs a
device round: `probe_gpu`/`probe_scene` and `cadence` before/after on the
appearance page in Glass (opacity/matte extremes) and during the mobile pane
slide, viewer open/close, tab crossfade and modal reveals; plus a visual pass
over the frozen-layout editor, the tab pill, toggles and the viewer entrance.

### 7.26 Round twenty-four: device media library and attachment sheet (January 2027)

New feature on top of §7.25: the composer's attach button opens a docked
attachment bottom sheet backed by a device media library instead of the system
picker. Backend `src/client/media_library.rs` (`media_library/android.rs` JNI to
`android/app/src/main/java/dev/gpui/mobile/GpuiMediaLibrary.java`,
`media_library/desktop.rs` folder scan), UI
`src/client/frames/chat/attach_sheet.rs`, wiring in
`frames/main/{messaging,editing,keys,render,navigation,state}.rs`. It is **not
profiled on a device** and the docs pass did not run `cargo test`; the limits
are at the end. UI contract details are in [`docs/UI_KIT.md`](UI_KIT.md) §5.

#### a) Media library state (`src/client/media_library.rs`)

- **Snapshots and revisions.** Same pattern as `net/cache.rs`: every mutation
  bumps a monotonic `revision` (`AtomicU64`, published under the state mutex)
  and invalidates the cached snapshot of that tab; `snapshot(tab)` returns an
  `Arc<LibrarySnapshot>` that the render thread keeps across frames with one
  refcount bump. Tabs keep their listing state separately, so switching tabs
  returns to the loaded pages without a re-scan (`open_tab` only loads Idle /
  Failed / NeedsPermission tabs).
- **Paging.** `PAGE_SIZE = 60`. Android queries MediaStore for one row more than
  the page (`has_more` without a second query; `consumed` advances the offset
  even over malformed rows, so a paging loop cannot repeat forever). The sort
  order is `DATE_ADDED DESC, _ID DESC` (`GpuiMediaLibrary.query`): `DATE_ADDED`
  has second resolution, and OFFSET paging over an unstable order of equal rows
  can skip or duplicate entries, so `_ID` is the tie-breaker; `LIMIT/OFFSET` is
  appended to the order and a provider that rejects it falls back to cursor
  skipping. Desktop scans the whole tab once (`LoadResult::CompleteList`) and
  `load_more` reveals the next 60 from a buffered `VecDeque` synchronously.
- **Worker threads and generation discard.** `open_tab`, `refresh` and
  `load_more` spawn a detached `tamuco-media-<tab>` thread; each tab carries a
  `generation` incremented by every reset, and a result for an older generation
  is dropped (`stale_generation_is_ignored_after_refresh`), so a refresh or tab
  switch cannot be overwritten by a late page. Permission requests run on
  `tamuco-media-perm`, opening app settings on `tamuco-media-settings`. A
  failed thread spawn marks the tab `Failed` instead of leaving it in
  `Loading`.
- **JNI / filesystem off the UI thread.** Listing, permission checks/requests,
  thumbnail decodes and content-URI copies all run on worker threads;
  `import_to_cache` is documented blocking and called from
  `Context::background_spawn` (`submit_attach_sheet`). `queryTab` rows are
  read inside a JNI local frame per row (`with_local_frame(8, ...)`), so a
  page of 60 rows does not pin 60 local references until the native call
  returns. The render thread only locks for the snapshot lookup, a thumbnail
  hash lookup or a short state probe (`is_loading`, `is_active`).
- **Thumbnails.** Memory LRU of 96 decoded images (`THUMBNAIL_CACHE_LIMIT`,
  least-recently-drawn evicted first, like `thumbnail::chat_image`), failed ids
  remembered up to 128 (`THUMBNAIL_FAILURE_LIMIT`) so a corrupt file is not
  retried every paint, and a decode pool clamped to 2..=4 workers from
  `available_parallelism` (`THUMBNAIL_DECODE_MIN`/`MAX`) so one grid frame
  cannot start one decode per tile. Each finished decode bumps
  `thumbnail_revision()` through a `Drop` guard (a panic cannot leave the pool
  looking busy); `thumbnail_pending` tells a tile whether to wait or show the
  failed ink. On Android the Java side writes 256 px JPEG-quality-85 thumbs
  into `getCacheDir()/media-thumbs/<hex>.jpg` (key validated as hex) and prunes
  the directory to 512 files (`THUMB_CACHE_LIMIT`, directory listing checked
  every 32nd write) — bounded independently of the Rust LRU. Evicted or
  cleared images go to an eviction queue and are released on the UI thread by
  `release_evicted_thumbnails(window, cx)` once per frame in
  `MainView::render` (`get_render_image` → `drop_image` → `remove_asset`), next
  to `thumbnail::release_evicted_chat_images`. The queue itself is bounded
  (`THUMBNAIL_EVICTED_LIMIT = THUMBNAIL_CACHE_LIMIT` = 96; when nobody drains
  it, the oldest pending image is dropped), and `forget` hands its image to
  the same queue as `clear`, so forgetting a thumbnail still releases its atlas
  tile on the UI thread.
- **Desktop scan limits** (`media_library/desktop.rs`): depth 6
  (`MAX_SCAN_DEPTH`), 20 000 visited entries (`MAX_SCAN_VISITED`), 5 000
  collected items (`MAX_SCAN_ITEMS`). Hidden names, `SKIPPED_DIRS`
  (`$RECYCLE.BIN`, `System Volume Information`, `node_modules`, `__pycache__`),
  symlinks, directory reparse points on Windows (`FILE_ATTRIBUTE_REPARSE_POINT`
  junctions/mount points — `is_skipped_link(is_dir, is_symlink,
  reparse_attribute) = is_symlink || (is_dir && reparse_attribute)`),
  partial-download extensions (`tmp`, `part`, `crdownload`, `download`) and
  empty files are skipped. The reparse check applies only to directories:
  OneDrive Files On-Demand cloud-placeholder *files* carry the reparse
  attribute but are ordinary readable files, so they stay visible, while
  placeholder directories remain skipped because `std` metadata cannot
  distinguish reparse tags
  (`file_reparse_points_stay_visible_while_directory_links_are_skipped`).
  Roots:
  Pictures/Videos/Music/Downloads/Documents (plus OneDrive variants on Windows,
  XDG user dirs on Linux), capped at 16. Item ids are a FNV-1a hash of the
  absolute path; `duration_ms` is `None` during the scan (probed after
  selection, not by spawning ffprobe per entry). Desktop images are downscaled
  to 256 px JPEG 85 on the worker; video frames come from
  `thumbnail::video_details` (ffmpeg). A source file larger than
  `MAX_THUMBNAIL_SOURCE_BYTES` = 64 MiB (or empty) is refused before it is
  read on the decode worker (`thumbnail_source_size`), so one huge image cannot
  dominate RAM.
- **Import limits.** `import_to_cache` rejects entries larger than
  `MAX_FILE_SIZE` (1 GiB) up front (fail-fast, before any copy);
  `import_selection` also rejects empty files, checks `MAX_FILE_SIZE` on the
  resolved path and fails the whole batch on the first error so a half-prepared
  selection never reaches the composer. Android copies the content URI via
  `GpuiPathPicker.importUri` into `cache/gpui-import-<uuid>/<display_name>`;
  desktop returns the original path unchanged
  (`desktop_import_returns_the_original_path`). `importUri` enforces the
  1 GiB limit on the bytes actually streamed (`MAX_IMPORT_BYTES`; the
  provider's `SIZE` column is advisory) and deletes the partial file and its
  `gpui-import-<uuid>` directory on any error. After the copy
  `validate_imported` checks that the real path is a non-empty regular file
  within the limit and discards it on failure.
  `media_library::discard_imported` is the containment helper for cleanup: it
  only removes an immediate child of the app cache directory whose name starts
  with `gpui-import-`, comparing the canonicalized parent with the canonical
  cache root, so symlinks, `..` segments and paths outside the cache are
  no-ops. The UI calls it through `discard_unused_imports` on every failure
  path (import error, rejected caption merge, queue failure) and when the
  sheet is closed/cancelled while the worker is still copying.
- **Android permissions.** `READ_MEDIA_IMAGES` + `READ_MEDIA_VIDEO` for the
  Media tab, `READ_MEDIA_AUDIO` for Music, nothing for Files on API 33+;
  `READ_EXTERNAL_STORAGE` (`maxSdkVersion="32"` in the manifest) on API ≤ 32.
  The per-tab `PermissionState` (`Unknown`/`Granted`/`Requestable`/`Denied`) is
  cached state, never a JNI call from the render thread
  (`permission_state_mapping_distinguishes_requestable_and_denied`); a
  permission dialog is shown from a worker (`GpuiPermissions` +
  `GpuiPermissionActivity`) and a grant reloads only the current tab when it
  was the one waiting (`permission_grant_for_a_background_tab_does_not_steal_the_current_tab`).
  Requests are single-flight: `GpuiPermissions.requestViaActivity` holds
  `REQUEST_LOCK`, installs one `GpuiPermissionActivity.Request` with a single
  `deliver(...)` outcome, launches the helper Activity on the UI thread
  (`activity.runOnUiThread`; callers are JNI workers, and awaiting the latch on
  the main thread is rejected with `IllegalStateException`), waits with a
  5-minute timeout (`REQUEST_TIMEOUT_MS`), and clears the static request in
  `finally` on every path (grant, denial, exception, interrupt, timeout). On
  the Rust side the per-tab `requesting` UI guard is cleared on every outcome
  too: `apply_permission_result` disarms `RequestingGuard`, and a panic
  (`catch_unwind` → denial) or a failed worker spawn runs
  `abort_permission_request`, leaving the tab `Denied` with «Разрешить доступ»
  usable again (`abort_permission_request_clears_the_requesting_guard`). A
  `SecurityException` from MediaStore never turns into an empty `Ready`/
  `Granted` library: `queryTab` returns `null` (also when `queryRows` receives
  a null `Cursor` from a provider that failed without throwing; a non-null
  empty cursor still yields an empty `Ready` page), `load_page` re-checks the
  permission and reports `NeedsPermission` when it was revoked (otherwise
  `Failed`), and `apply_load_result` never upgrades the permission state on a
  `Failed` page (`security_revocation_maps_to_needs_permission_not_ready`).
  If `GpuiPermissionActivity.install` refuses a request, `GpuiPermissions`
  fills the result array with `PackageManager.PERMISSION_DENIED` explicitly
  (zero-filled ints would read as `PERMISSION_GRANTED`).
  `refresh()` clears the failed-thumbnail cache so a retry re-decodes.
- **Polling.** `refresh_statuses` (`frames/main/render.rs`) also watches
  `media_library::revision()` and `media_library::thumbnail_revision()`; the
  tick shortens to 100 ms while `media_library::is_active()` (listing, page,
  permission request or a running thumbnail decode) and repaints only when one
  of the revisions moved. `MainView::is_animating` includes
  `attach_sheet_anim` and `attach_sheet_drag.is_dragging()`, so the sheet uses
  the same single `request_animation_frame` gate as everything else.

#### b) Attachment bottom sheet (`frames/chat/attach_sheet.rs`)

- **Geometry invariants** (pure helpers with unit tests): docked height is 55 %
  of `content_height` (`SHEET_HEIGHT_RATIO`), top corners rounded
  (`kit.radius`), bottom flush (`SHEET_OVERHANG = 2` px clipped by the root
  wrapper), mobile full width, desktop centered between 24 px margins capped at
  720 px. `sheet_top(content_height, progress)` only translates the
  fixed-height panel (`sheet_slides_from_below_the_bottom_edge`).
- **Animation invariants**: `SHEET_OPEN` 220 ms EaseOutCubic, `SHEET_CLOSE`
  190 ms EaseInOutCubic, `SHEET_SETTLE` 200 ms EaseOutCubic. One tween
  (`attach_sheet_anim`) drives only the panel `top` and the backdrop alpha;
  height and width are constant, so the grid is not re-laid out on animation
  frames. The draft stays mounted through the closing slide and unmounts when
  the tween settles; closing bumps the draft `generation` so a late import
  result is discarded.
- **Gesture invariants** (`SheetDrag`, `sheet_swipe_*`, `handle_attach_sheet_pan`):
  swipe-down claims only while the grid is at its top (`offset().y <= 0.5`) and
  the pan is predominantly vertical and past `SWIPE_SLOP = 8` px
  (`SWIPE_AXIS_RATIO = 1.0`); the release settles by fling velocity
  (`FLING_VELOCITY = 700` px/s over a `VELOCITY_WINDOW = 100` ms sample window,
  stale samples ignored) or by the 0.2 s projection crossing 0.5. The pan is
  read from the capture-phase axis-locked `ScrollEvent` stream, so a claimed
  drag stops the grid from scrolling. Backdrop tap, Esc / Android Back close;
  Enter sends; the sheet owns the keyboard while mounted
  (`frames/main/keys.rs`). A chat switch or losing the selected chat drops the
  sheet immediately (`frames/main/navigation.rs`, `render.rs`).
- **Render-path cost**: `media_library::snapshot` returns the cached `Arc`;
  `tile_labels` memoizes badge, extension label and element id per item id in a
  512-entry thread-local map (`LABEL_CACHE_CAPACITY`, borrowed lookup, cleared
  at the cap); a cache hit also checks the item's size, duration, kind and
  source name, so a renamed item is re-labelled on the next frame
  (`tile_labels_follow_a_renamed_item`); external-file chips are built only when the selection contains
  external entries; `SELECTION_NUMBERS`/`SELECTION_COUNTS` are pre-formatted
  string arrays. `release_evicted_thumbnails` frees evicted atlas tiles once per
  frame. Auto-load triggers at `AUTO_LOAD_MARGIN = 96` px from the grid end and
  waits for a real layout measurement (`max_offset > 0`).
- **Selection and send invariants**: selection is capped at
  `MAX_MESSAGE_ATTACHMENTS` (8), keeps insertion order and survives tab
  switches (`selection_toggles_in_order_and_caps_at_eight`); external paths
  dedupe and respect the cap (`external_paths_dedupe_and_respect_the_limit`).
  A library item and an «Обзор…» path for the same file are one entry
  (`SheetSelection::same_entry` compares `MediaSource::LocalPath` with an
  external path via `comparable_path` — `canonicalize` when the file exists,
  lexical cleanup otherwise; a `ContentUri` entry never matches an external
  path) (`library_and_browse_paths_for_the_same_file_dedupe`). The caption is
  `EditTarget::AttachCaption` with `CAPTION_LIMIT = 1024` chars
  (`frames/main/editing.rs`), its own cursor, and is dropped with the draft.
  `merge_caption` appends within `MAX_CHATMESSAGE_SIZE` bytes, cutting the
  caption at a UTF-8 boundary and reporting `truncated`, or returning
  `CaptionMerge::Rejected` when even the separator newline plus one character
  does not fit (the sheet stays open with its caption and selection).
  `send_enabled(selected, importing, session_ready)` gates the Send button;
  after the background import the uploads are queued, the caption is merged
  into the composer draft and `message_auto_submit` is set, so
  `maybe_auto_submit` (top of `MainView::render`) sends the message once every
  attachment is stored; an upload error, chat switch, back-to-list or the send
  itself clears the flag. A truncated caption sets `message_error` and keeps
  `message_auto_submit = !truncated` false, so the composed message stays in
  the composer for a manual send and the warning is not cleared by the
  auto-submit path. Cache copies made by `import_selection` are removed via
  `discard_unused_imports` on every failure path and for a result whose sheet
  generation is no longer live (sheet closed/cancelled mid-import).

#### c) Verification limits

No device round and no profiler capture were run for this batch; the docs pass
did not run `cargo test`. Unit tests exist in `media_library.rs`
(`open_tab_loads_once_and_snapshots_are_cached`,
`load_more_pages_android_and_deduplicates`,
`desktop_complete_list_is_split_into_pages`,
`stale_generation_is_ignored_after_refresh`,
`failed_page_keeps_existing_items_and_reports_the_error`,
`permission_flow_tracks_requestable_denied_and_reloads_when_granted`,
`permission_grant_for_a_background_tab_does_not_steal_the_current_tab`,
`desktop_scan_classifies_filters_and_skips_hidden_and_junk`,
`desktop_import_returns_the_original_path`,
`desktop_thumbnail_is_decoded_on_a_worker_and_reported_by_revision`,
`decode_pool_stays_within_bounds`,
`discard_imported_removes_only_cache_import_directories`,
`abort_permission_request_clears_the_requesting_guard`,
`security_revocation_maps_to_needs_permission_not_ready`,
`forgetting_a_thumbnail_hands_it_to_the_eviction_queue`,
`eviction_queue_is_bounded`,
`imported_file_validation_checks_size_and_kind`) and `attach_sheet.rs` (sheet
geometry, swipe claim/progress/projection/velocity/settle, selection order and
cap, external path dedupe, memoized tile labels,
`caption_merge_appends_and_keeps_existing_draft`,
`caption_merge_truncates_on_a_utf8_boundary`,
`caption_merge_rejects_when_the_draft_leaves_no_room`,
`tile_labels_follow_a_renamed_item`,
`library_and_browse_paths_for_the_same_file_dedupe`,
`permission_copy_follows_the_tab_and_state`,
`discarding_imports_keeps_source_files`), plus desktop
`thumbnail_source_skips_empty_and_oversized_files` and
`file_reparse_points_stay_visible_while_directory_links_are_skipped`. The last
library test count reported by the implementers after the review fixes was
**398 passed** (earlier figures for this batch were 397 and 382) — reported by
the implementers, not re-run by this docs pass. Unverified on device: MediaStore
query behaviour across API levels and providers, thumbnail decode time and
memory of the 96-entry LRU on a real photo library, the Android permission
prompt flow, the sheet's touch feel and keyboard/IME interaction, and
`probe_gpu`/`cadence` before/after with the sheet open.

---

## 8. Prioritized roadmap

**P0 — instrumentation (small, safe).** Section 7.
- **Done:** in-app frame summary (`acquire`/`render`/`present`/`other`,
  `interval`, drained `probe_drain`/`probe_gpu`), Perfetto capture config and
  recipe, first release trace read end to end (section 7.1).
- **Done (§7.20):** the event loop's own numbers. `gpui-mobile`'s
  `frame_report.rs` measures the tick (`request_frame()`: layout, prepaint,
  paint, acquire, encode, present) and the gap between ticks (vsync wait,
  `poll_events`, tasks, input) and logs both every two seconds, so `other` is
  now split into what the client did and what the loop did. A cadence split
  (on time / one vsync late / not requested) keeps an idle window from reading
  as a missed deadline. The timeout handed to `ALooper_pollOnce` turned out to
  be the wrong number to want: it is the *upper bound* on the wait, while the
  measured gap is the wait itself.
- **Done:** `probe_scene` in the frame summary — per-kind instance counts and
  covered device pixels (quads, shadows with their blur margin, paths with
  vertex count, mono/subpixel/polychrome sprites) for the same frame that
  `probe_gpu` timed, so a slow frame is attributed by category instead of by a
  rebuild per hypothesis.

**P1 — remove the path-pass fixed cost (biggest deterministic win).**
- Vendor `gpui-pre-wgpu` via `[patch.crates-io]`; add a path sample-count
  override and default it to 1-2 on Android; optionally add direct-to-main-pass
  paths for sample count 1.
- Expected: removes 10-25 ms/frame on every frame with an icon; makes drawer
  and dialog animations GPU-light even before touching the client.
- **DONE:** `vendor/gpui-pre-wgpu` (see `TAMUCO_PATCHES.md`). Android now
  defaults to 1x direct paths, so frames with canvases no longer allocate or
  touch the full-window intermediate/MSAA targets.
- **Measured after the patch:** `probe_gpu` is still 34-37 ms for one drained
  frame on an empty chat list, so the direct-path change did not remove the
  dominant cost — it removed a cost that was never the top one on this scene.
  Whatever costs 34 ms is in the main pass and covers the whole window, which is
  what `probe_scene` now reports (candidates: full-window translucent quads,
  blurred shadows, the root clear with an inherited alpha).
- **Next (renderer, section 7.2b):** `fs_quad_solid` with `blend: None` for
  provably plain quads, a real scissor for content-masked batches, and culling
  of opaque quads fully covered by a later opaque one. All three are exact by
  construction and worth an estimated 10-15 ms on the theme screen; verify with
  `probe_gpu` and the `probe quad` lines rather than by eye.
  **Done:** plain quads, plain translucent quads (blend, cheap shader) and
  opaque-cover culling are in (§7.4); the content mask is now a real scissor
  (§7.5), so a complex quad in a scroll view no longer rasterizes its full
  bounds.
  **Done (§7.19):** the sprite batches use their content mask as a scissor too,
  so a photo clipped by its viewport is only sampled where it is visible.
  **Done:** border-only quads are cut to their ring (`border_hole` + band loop
  in `prepare_quads`), so the settings panel border and rounded button borders
  no longer rasterize their interiors (`vendor/gpui-pre-wgpu`, landed with the
  crate's own test-suite build fixes).
- **Next (renderer, measured candidates):** `fs_quad` used to re-read the
  160-byte instance per covered pixel. **Done (§7.16):** `bounds`, radii, border
  widths, background tag/colour space/angle, border style and the stop
  percentages travel as flat varyings, so `load_quad` has left the fragment
  stage. **Next:** split the pipeline by what the fragment stage must do
  (`RoundedSolid`, `BorderSolid`, `Gradient`); the remaining estimate is 3-6 ms
  on the theme page, ~0 on the empty list.
  **Done (§7.22):** `RoundedSolid` is its own `quads_rounded` pipeline
  (`vs_quad_rounded` / `fs_quad_rounded`, the zero-border reduction of
  `fs_quad`), and `quad_sdf_impl` skips the `sqrt` on interior points.
  **Done (§7.24):** `BorderSolid` is its own `quads_bordered` pipeline
  (`vs_quad_bordered` / `fs_quad_bordered`, sharing `quad_shape_color` with
  `fs_quad`); `prepare_quads` routes `QuadClass::Bordered` there. `Gradient`
  stays on `General` and is **deferred** on purpose (`gradient_color` cannot be
  removed by a split; a `QuadClass::GradientFlat` + `fs_quad_gradient`
  follow-up is planned and should land only when `qcg` from
  `GPUI_FRAME_PROBE=repeat` justifies a fifth pipeline — see
  `vendor/gpui-pre-wgpu/TAMUCO_PATCHES.md`). The on-device A/B for the
  remaining `qcg` area is still `[measure]` (see the verification limits in
  §7.22 and §7.24).
  **Instrumented:** `GPUI_FRAME_PROBE=repeat` (every 30 frames, or `repeat:N`)
  gives `probe_gpu` a distribution instead of one sample per window, and
  `probe_scene` splits `qc` into `qcr`/`qcb`/`qcg` so the branch that covers the
  pixels is visible (§7.11). **Deferred: `[measure]` — the remaining branches
  need on-device `probe_gpu` A/B to justify the pipeline split.**
- **Done (§7.17):** the bottom-most full-window opaque fill *is* the pass clear
  now. The client's root background used to be the largest quad of every screen
  (1080x2292 = 2.47M device px, ~70% of a photo chat's `qx`) and is now not
  drawn: `root_fill` proves it is first, plain and covering, and `clear_color`
  reproduces the shader's bytes exactly. `qf` in `probe_scene` reports the
  replaced area; compare `qx - qf` against the previous build.

**P1.5 — sprite fill: the image path (renderer, exact; sections 7.13-7.15).**
- **Done:** polychrome sprite parameters (`bounds`, `corner_radii`, `opacity`,
  `grayscale`) are flat varyings and `load_poly_sprite` is gone from
  `fs_poly_sprite`; the mask test now precedes the sample and interior fragments
  skip the whole SDF (§7.14). Exact by construction, no client change, and the
  biggest per-pixel win for the primitive that covers the most pixels. The
  mono/subpixel fragments already forward their per-instance data; no follow-up
  needed.
- **Done:** an image tile whose uploaded pixels are all opaque is a cover for
  the quads under it (§7.15): `WgpuAtlas` records the flag during the upload
  swizzle, `sprite_interior` returns the rectangle the sprite paints with alpha
  exactly 1, and `prepare_quads` cuts flat quads and the interior of
  rounded/bordered ones around the biggest later sprite cover. `probe_scene`'s
  new `sq` shows the sprite area that no longer double-paints.
- **Done:** `ChatImages` records the images it evicts and `MainView::render`
  drains them through `get_render_image` → `drop_image` → `remove_asset`, so the
  atlas tile and the decoded `RenderImage` are freed with the cache entry. This
  was the only unbounded growth in the session.
- **Dropped:** `poly_sprites_plain` — the SDF is now only evaluated in the
  one-pixel AA band, so a second pipeline would buy almost nothing (§7.14).
- **Dropped:** `blend: None` for opaque sprites — only exact with hard-edged
  corners, and chat tiles are rounded.
- **Done (§7.22):** pipeline and bind-group state deduped inside a render pass
  (`PassState`, `Arc<BindGroup>` slots compared by pointer), `FrameScratch`
  buffer reuse, single `scene.batches()` collection per frame, no per-quad
  `Vec` in `subtract`, and the `GlobalParams`/`GammaParams` writes skipped when
  unchanged.
- **Done (§7.24):** the per-frame `create_bind_group` calls are gone — one
  `instance_data_bind_group` covers the whole instance buffer and each draw
  addresses its range with absolute indexing (`first_instance = offset / stride`,
  `instance_slot` rounds the offset up to `lcm(alignment, stride)`), plus one
  cached `path_intermediate_bind_group`. The storage limit and the clamped
  capacity are rounded **down** to a multiple of 4 so the whole-buffer binding
  passes wgpu-core's `UnalignedEffectiveBufferBindingSizeForStorage` check
  (`storage_instance_buffer_limit_rounds_down_to_binding_alignment`). A
  dynamic-offset binding was the plan here and was **rejected**: in wgpu 30 a
  binding group with `has_dynamic_offset` must declare a fixed binding size, so
  a whole-buffer binding cannot be shifted by an offset. This is a driver-side
  cost on a GPU-fill-bound frame, so it shows in `render=` / CPU profiles rather
  than in `probe_gpu` — on-device numbers are still `[measure]`.

**P2 — frame pipeline: two independent ceilings (section 7.2).**
- **Measured:** the pacer is *not* capped at 60 Hz. The hardcoded
  `REFRESH_INTERVAL = 16.667 ms` is only the "frame overran the interval, serve
  it now" threshold, not a cap.
- **Corrected:** `acquire ≈ 20 ms` on almost every frame (the earlier trace
  showed only 43/352 because it slices `vkAcquireNextImageKHR`, not the
  `Device::wait_for_fence` that precedes it). The wait is inside
  `get_current_texture`, at the end of the tick, ~7 ms after the vsync that
  could have released a buffer. The "lost vsync wake" reading in 7.1 is
  withdrawn: the main thread is in the driver wait, not in `ALooper_pollOnce`.
- **Corrected:** at `interval = 35 ms` the pacer always takes its "serve the
  overrun immediately" branch (`frame_pacer.rs:92-97`) and never waits for a
  vsync, so the swapchain alone sets the cadence: `interval ≈ 14 (GPU) +
  20 (acquire) + 2`.
- **Corrected:** `desired_maximum_frame_latency` maps to `min_image_count` and
  nothing else in wgpu-hal, so 3 buys four images and a deeper queue, not a
  frames-in-flight cap.
- **Done:** FIFO moved the 20-27 ms stall out of `present` (now ~1.1 ms);
  `PresentMode::Immediate` is still preferred where advertised (this device
  offers only `[Mailbox, Fifo]`, so it stays on FIFO).
- Next, one build each: `latency 3 → 2`; a pacer that gates the frame at the
  vsync even when it is late; an `acquire` split into fence and image in the
  two-second summary so the wait has an owner.
  **Done:** the vsync-gated pacer, the 2-interval backstop and the lost-callback
  watchdog are in the vendored `gpui-mobile` (§7.4).
- Still open: pipeline the vsync callback (arm the next one while demand
  exists) instead of posting it from inside the frame. Platform agent verdict:
  this is the only real cadence win left on the platform side — it removes the
  up-to-one-vsync tail (p95 `interval` 50 → 33-35 ms), median `interval` and
  `acquire` are unchanged (GPU-bound). Ship with a watchdog fix (the 33.3 ms
  threshold would misfire below a 35 ms draw) and a `!had_pending` gate, plus
  pacer tests. **Deferred: needs on-device verification of the tail, so it was
  not landed without a device.**
- **Done (§7.21):** the real refresh rate. The choreographer's frame times are
  sampled and the smallest of the last eight deltas (the only one that is one
  vsync) is adopted by the pacer through `set_interval`, so the watchdog and
  the clock fallback count in the panel's interval (8.3 ms here, not 16.7).
  Averaging the deltas did not survive the first device log: it printed 30, 40,
  60 and 120 Hz within a second because a skipped vsync is a second delta.
  Out-of-range gaps clear the window instead of dragging it.
  `AndroidDisplay::refresh_interval()` still returns `None`: the pacer reads
  the observed rate directly, so a second source would only be able to
  disagree with it. `HIGH_FRAME_RATE` stays in `window.rs`: it is the *request*
  to the platform (`ANativeWindow_setFrameRate`), which is a different job from
  measuring what the panel actually delivers.
- Still open: split `draw` into acquire/render/present so frame N+1's acquire
  starts right after N's present — the actual owner of the 20 ms `acquire`
  (renderer lane, dead end to touch from the platform side).

**P3 — client constant costs (small, safe).**
- Replace the 500 ms `cx.refresh()` loop with change detection (section 5.6).
  **Done:** `NetState` gained a monotonic `revision: AtomicU64`
  (`src/client/net.rs`), bumped by every mutator the UI paints (statuses,
  metadata, registration, chats, messages, previews, chat-create outcomes,
  uploads, downloads, plugin state) and read by `refresh_statuses`
  (`src/client/frames/main/render.rs`), which now refreshes only when the
  revision moved. This also stops defeating the `view.rs` element cache
  (`gpui-pre/src/view.rs:552-558`), so the client is truly idle. Test on
  device: idle 10 s, count renders = 0. Unit test
  `mutators_bump_the_ui_revision` (`net/tests.rs`) proves the mutators move
  the counter.
- Run `adopt_server_metadata` without cloning the server list each frame.
  **Done.**
- `Arc` config/theme globals; stop cloning `ClientConfig` every frame.
  **Deferred (UI/platform):** `frames/main/render.rs:85-86` still deep-clones
  `ClientConfig` and `Theme` per frame; both are owned GPUI globals set in
  `client/app.rs:116-117` (`cx.set_global`). Recommended: introduce a
  `SharedConfig(Arc<ClientConfig>)` global (derefs to `ClientConfig`, clone is
  a refcount bump) and migrate the `cx.global_mut::<ClientConfig>()` callers
  (~10 files) to `Arc::make_mut`; hold the theme as `Arc<Theme>` or replace it
  only on `set_global(theme.scaled(..))`. This cannot be done from
  config/net code without touching `app.rs` and `frames/**`.
- Run `adopt_server_metadata` only on change; cache `net.statuses()` per frame.
  **Net half done (§7.23):** `NetState` gained `metadata_revision` (bumped by
  `set_metadata` only when the advertised metadata actually differs, by
  `update_server`/`add_server`, and by `rename_server` only when a name toggles
  between the `host:port` placeholder and a custom name) and
  `status_revision()` for the cached `statuses() -> Arc<[ServerStatus]>`; a
  reconnect that advertises identical metadata no longer bumps `revision`
  either. `registration_requests()` returns a shared
  `Arc<Vec<RegistrationRequest>>` snapshot instead of cloning every frame.
  **UI half done (§7.24):** `MainView` holds `metadata_revision: Option<u64>`;
  `frames/main/state.rs::adopt_server_metadata` captures
  `let revision = net.metadata_revision()` at entry, returns when
  `Some(revision)` already matches, runs the scan and stores the captured
  (pre-scan) revision at the end. `frames/main/render.rs::render` hoists
  `let statuses = net.statuses();` once before the overlay block and passes
  `&statuses` to both `servers::settings_overlay` calls.
  `frames/main/state.rs::sync_recovery` reads the shared
  `net.registration_requests()` `Arc` instead of cloning the list.
  The net side also uses derived `ServerMetadata` equality for the
  no-change check and bumps `status_revision` under the `runtimes` lock in
  `add_server` (§7.23).
- Force an opaque Android root; drop the alpha-0 background from the Android
  theme path. **Done:** Android clamps the root fill to alpha 1; the theme file
  is left alone on desktop.
- **Done:** the Android root fill itself is gone — the top bar and the mounted
  pane cover the window (section 7.3).
- **Done:** chat rows no longer repaint the panel colour; the list panel and
  drawer use a 1 px child line instead of `border_r_1()`; the drawer scrim
  starts at the panel edge (section 7.3).
- Next: the settings page is drawn over a still-mounted body plus a full-screen
  scrim plus its own border quad. Either draw the scrim only on the strip the
  panel does not cover, or make the page a full-screen frame on mobile (design
  decision, ~7M px).
  **Done (exact, mirror of the drawer):** every dialog/settings scrim is now a
  single absolute strip outside the opaque centered panel, inset by the corner
  radius, with the scroll container keeping its full hit area. Files:
  `settings/page.rs`, `servers.rs`, `account_dialog.rs`, `server_dialog/render.rs`,
  `recovery_dialog.rs`, `chat_dialog.rs`. The body is still mounted under the
  overlay; only the full-screen blend is gone.
  **Reverted to a full-window scrim:** the strip was computed from
  `(window_width - panel_width) / 2`, but the panel height is content-driven and
  the panel animates in, so above/below the panel and the left margin were never
  dimmed (the user saw a bright 1 px-ish band and bright top/bottom margins).
  Layout now paints one `size_full()` scrim child under the opaque panel in all
  six files; the overdraw is one quad per open modal and it is correct. The
  `eefcfe9` micro-optimisation is the regression this replaced.
  **Done without touching layout (§7.18):** the renderer now cuts the body and
  the scrim around an opaque *bordered* panel, so the client keeps the correct
  full-window scrim and the overlap is no longer painted. The renderer computes
  the cut from the panel quad it is about to draw, so an animated or
  content-sized panel cannot be measured wrong, which is what broke the strip
  version.
- Next: both mobile panes during the 200 ms slide — a flat placeholder instead
  of the list once the chat pane covers it.
  **Next (exact):** unmount the covered chat list once the chat pane's offset
  ≥ width, replacing it with a flat `chat_list`-coloured panel
  (`render.rs:179-182, 256-283`); keep the list mounted until the tween is 1.0.
- **Done (renderer):** border-only quads are cut to their ring inside
  `prepare_quads` (`vendor/gpui-pre-wgpu`, `border_hole` + band loop); the
  settings panel border and rounded button borders stop rasterizing their
  interiors. Upstream `gpui-pre` already splits border-only quads into strips
  at paint time (`window.rs:4886-4923, 4966-4987`), so both layers are exact.
- **Done (client CPU):** message row re-shaping — `wrapped_text_width` used to
  call `shape_text` up to 4× per visible row per frame; converged widths are
  now memoized in a bounded thread-local cache keyed by
  `(text, font size, wrap width, resolved font)` (`frames/chat/messages.rs`).
  The text system's own `LineLayoutCache` is two-generation (current and
  previous frame), so a rebuilt row misses it on a cycle longer than one frame
  and a changed wrap width misses it outright; the measured geometry cache is
  what keeps the same strings from being reshaped on every frame of scrolling,
  typing or animation. §7.22 (C4) extends the cache lookup so a hit allocates
  no `SharedString`, and hashes the shaping-relevant run fields once
  (`runs_fingerprint`) instead of per lookup.
- **Done (§7.22) — client caches (C1-C8):** appear animations keep a constant
  panel width (opacity + translate only) in `settings/page.rs`, `chat_info.rs`,
  `account_dialog.rs`, `account_transfer.rs`, `chat_dialog.rs`,
  `recovery_dialog.rs`, `server_dialog/render.rs` and `servers.rs`
  (`settings_overlay`) — no width tween remains in `src/client`; the mobile
  slide keeps geometry constant (top bar in a clipped fixed-height slot, chat
  pane at the root with a fixed `content_height`, offsets only — revised in
  §7.25); `HexColor`
  caches its parsed `Rgba` and `TextField` copies a `Copy` `FieldStyle`; theme
  editor rows cache label, field id and swatch; the message list takes `Arc`
  snapshots and memoizes wrapped widths (borrow lookup, no `SharedString` on a
  hit), run fingerprints, row element ids (256) and time labels; the chat-list
  subtitle is memoized per `(server, chat)` behind
  `NetState::chat_subtitle`; `sync_upload_animations` queries progress first.
- **Done (§7.25) — appearance grid, Glass parameters, animation waves:**
  fixed-width kit columns (`Card::width`, `Chip::width`, `Slider::value_width`)
  and a static `grid_column_width` give the appearance page equal two-column
  tiles without per-frame reflow; `ThemeEditDraft` freezes its own layout
  (`KitStyle::with_layout_of` via `freeze_layout`) while previewing metrics
  elsewhere; `Theme` gains `glass_opacity`/`glass_matte` (clamped, style
  defaults, no blur/grain — token arithmetic only); animations use opacity +
  offsets on constant geometry (root-mounted mobile chat pane + clipped
  top-bar slot, 12 px viewer entrance and 140 ms controls fade, 150 ms server
  dialog «Advanced» reveal, 140 ms cache-dropdown reveal, 200 ms chat-info tab
  crossfade with an opt-in sliding `SegmentedControl` pill, 150 ms
  `TOGGLE_ANIMS` switch/checkbox tweens), all gated by one
  `MainView::is_animating`. Details, paths and test names in §7.25.
- **Done (§7.26) — device media library and attachment sheet:**
  `media_library` exposes per-tab `Arc<LibrarySnapshot>`s invalidated on change
  plus `revision()`/`thumbnail_revision()` polled by `refresh_statuses` (100 ms
  tick while `is_active()`); listing/paging (60 per page), permission requests,
  256 px JPEG thumbnails (96-entry memory LRU, 512-file Android disk cache,
  decode pool 2..=4) and content-URI imports (≤1 GiB, Android copy into
  `cache/gpui-import-<uuid>/`) run on worker threads, with generation discard
  on late results and `release_evicted_thumbnails` freeing atlas tiles on the
  UI frame; desktop scan is bounded (depth 6, 20k visited, 5k items, hidden/
  symlink/directory-reparse (OneDrive placeholder files kept)/temp/empty
  skipped). The docked sheet takes 55 % of `content_height`
  (full width mobile, 24 px margins / 720 px max desktop), animates only
  `top` + backdrop alpha (220 ms open, 190 ms close, 200 ms settle), closes on
  backdrop tap / Esc / Back / top-of-grid swipe, caps selection at 8, memoizes
  tile labels (512 entries) and sends through `EditTarget::AttachCaption` +
  `message_auto_submit` (a truncated caption is not auto-submitted). Hardening:
  single-flight permission request with a 5-minute timeout and `requesting`
  cleared on every path, 1 GiB streaming import cap with partial cleanup,
  `discard_imported` cache containment, 64 MiB desktop thumbnail source guard,
  Windows reparse-point skip, per-row JNI local frame, `DATE_ADDED DESC, _ID
  DESC` paging and a bounded 96-entry eviction queue. Details in §7.26.
- Avoid the surface resize triggered by the IME if the client already shrinks
  the root.

**P3.5 — message bubble presentation (product change, landed).**
- The author nick now sits inside the bubble above the text in the same small
  face as the timestamp, painted only on the first message of a run
  (`frames/chat/messages.rs`). Timestamps are `HH:MM` (were `HH:MM:SS`) and
  use `text_secondary` for other users (was `text_muted`, unreadable at the
  small size) and `text_primary` on the blue `message_own` background. Own
  messages draw no avatar and no nick; pending (outbox) rows follow the same
  rule. Author grouping was already by author UUID (`starts_message_group`,
  5-minute window).
- Every author UUID bakes a bright pastel once (`avatar::user_colors`, an
  FNV-1a over the 16 bytes), reused for the avatar plate and the in-bubble nick
  colour. It is a pure function of the UUID, so the same user has the same
  colour on every device and across restarts; it is cached in a 256-entry map
  and is never asked for own messages.
- The bubble is tighter still: the flex gap between nick, text and timestamp
  has been removed entirely, the text row uses a 1 px vertical padding, and the
  nick uses a 1 px top padding. Nick and timestamp share one face at
  `0.85 × small_font_size` (min 9 px), so the three labels read as one block.
  Rows sit half a `small_spacing` apart.
- Album rows: a run of consecutive photos/videos is split into rows of at most
  two tiles. Each row shares one height computed from
  `(row_width - gaps) / Σaspect`, so portraits and landscapes both keep their
  exact aspect ratio and together fill the bubble width with no right gap and
  no crop (`attachments::album_row_layout`). A lone tile also spans the bubble
  width (`album_single_layout`); for a single-attachment message that width is
  its own natural `media_dimensions` width, so the old size is preserved.
- A message whose attachments are all photos/videos (`attachments::media_only`)
  paints its `HH:MM` once, over the last tile, in the corner opposite the video
  duration badge: a dark 55% black pill. It no longer takes a row under the
  media and does not widen the bubble. Per-file byte sizes are gone from
  thumbnails; the `size_chip` helper still serves the composer and the video
  duration badge.

**P3.6 - viewer sizing, playback and teardown (product change, landed).**
- The fullscreen viewer no longer reserves a column for the navigation arrows.
  The media box is the largest rectangle that fits the pane width and the
  height left between the close/counter row and the video controls, using
  `min(fit_width, fit_height)`, so a wide video spans the whole width, a tall
  video spans the whole height, and the source aspect ratio is never
  stretched. Arrow buttons are replaced by invisible edge strips inside the
  media rectangle (18% of its width, clamped to 44-110 px): the left strip
  goes back, the right strip advances, and the backdrop outside the picture
  still closes the viewer.
- Android chat audio plays through `gpui_mobile::packages::audio::AudioPlayer`
  (the same `MediaPlayer` the video player uses). `client/audio.rs` now holds
  the platform player in an `Engine` instead of the old "not implemented on
  this platform" stub, maps duration/position/seek to milliseconds, and drops
  the engine on stop; Windows MCI is unchanged.
- The video timeline seeks on press *and* while dragged. A press seeks at once
  (`on_mouse_down`), then window-level listeners follow `MouseMoveEvent` with
  the left button held, and a `TouchDragEvent` claimed at the start position
  does the same for fingers. A `Cell<bool>` gate stops a drag that merely
  passes over the slider from seeking.
- Volume keys: `GpuiActivity.dispatchKeyEvent` used to return
  `super.dispatchKeyEvent` for VOLUME_UP/DOWN/MUTE, which is NativeActivity and
  forwards them to the Rust input queue, so the rocker changed nothing. It now
  calls `AudioManager.adjustStreamVolume(STREAM_MUSIC, ...)` itself on every
  key-down (auto-repeat included) and consumes the event.
- Teardown: `MediaViewer` funnels closing, switching items, the per-frame
  `sync` and its own `Drop` through `stop_video`; `MediaVideo::stop` asks the
  backend to stop; both backends now release deterministically instead of
  relying on a late `Drop`. Android pauses and calls `VideoPlayer::dispose()`
  (surface removed, `MediaPlayer` released) and only drops its cached platform
  handle, because the player owns the same `Arc`; desktop kills the `ffmpeg`
  decoder and the `ffplay` audio child. Closing the viewer mid-playback no
  longer leaves sound running.

**P3.7 — zoom, rotation, panning and progressive video (product change, landed).**
- Photos in the viewer support pinch zoom (`on_pinch`, factor `1 + delta`,
  clamped to 1-4x), a drag that pans the zoomed picture, and 90° rotation in
  either direction. Panning is clamped to the picture overhang
  (`(size * zoom - size) / 2` per axis), so no backdrop can appear beside a
  zoomed photo. Desktop adds ctrl+wheel zoom, plain-wheel paging between
  items, and two hand-drawn rotate buttons (also shown on mobile). Wheel steps
  accumulate toward one notch; trackpad pixels are divided by 60.
- Rotation is applied to the pixels, not the layout: this gpui snapshot has no
  raster transform, so `transform::rotate_image` decodes the 512 px thumbnail,
  rotates it and re-encodes JPEG, cached by quarter turn and invalidated on an
  item change. A rotated photo swaps its fitted width/height.
- Android's portable recognizer follows one contact and never produced pinch
  events. The vendored `gpui-mobile` now tracks the raw pair of contacts
  (`src/pinch.rs`) and synthesizes `PinchEvent`s; a twist is encoded as a
  pinch with `Modifiers::shift` and whole quarter turns in `delta`, decoded in
  `transform::pinch_action`. See `vendor/gpui-mobile/TAMUCO_PATCHES.md`.
- A video that is still downloading now plays progressively through a
  loopback HTTP server (`client/net/stream.rs`). It serves the staging `.part`
  file with `Range`/`206` responses, blocks each read until the contiguous
  chunk prefix covers the requested offset, and switches to the final cache
  file after the rename. The container is probed from the head: EBML/WebM and
  faststart/fragmented MP4 stream; `mdat`-first MP4 and unknown containers show
  "Видео не поддерживает потоковое воспроизведение" and wait for the complete
  file. The player starts only after `min(total, 256 KiB)` arrived. When the
  download completes the player is swapped to the file in place, keeping its
  clock, mute and play state.
- Android declares a network security config that permits cleartext only for
  `127.0.0.1`/`localhost`, because MediaPlayer refuses plain HTTP otherwise.
- Bubble typography follow-up: the default text line box is 1.618 em, which
  left almost a whole line between wrapped lines and between the text, the
  nick and the timestamp. Message text now uses a 1.2 em line box, and the
  nick/timestamp use their own font size as the line height with 1 px padding,
  so each vertical gap stays at or below a fifth of a line.

**P3.8 — sharded cache and the memory tree (product change, landed).**
- Downloaded blobs now live osu!-style under `cache/AA/BB/<sha256>`, where `AA`
  and `BB` are the first four hex characters of the digest
  (`net/cache.rs::sharded_path`). Each directory holds at most a few hundred
  entries, which keeps `readdir` cheap on Android's FUSE storage; staging
  `.tmp-<server>-<sha256>.part` and `.upload-part` files live in the same shard,
  so finishing renames stay on one filesystem. `cached_file` still answers for
  the flat `cache/<sha256>` layout of older builds and moves the blob into its
  shard on first use; a failed move keeps serving the legacy path.
- The Memory page paints `Server → Images/Videos/Audio/Files → name (size)`
  from a scan of the cache root that runs at startup on a detached thread
  (`NetState::start_cache_analysis`). Names, kinds and owners come from the
  cached chat messages, chat/member avatars and attachment extensions; a blob
  no cached message references any more is listed in a final "not linked"
  group instead of being hidden. The result is memoized in `NetState` and the
  UI picks it up through the existing 500 ms revision poll; deleting prunes the
  memoized tree, removes empty shard directories and records the missing paths
  in `path_cache` so the chat tiles show a download badge again.
- Servers are keyed by `server-<index>` and `unlinked`, so expansion and
  checkbox state survive a rescan. Checkboxes are tri-state (none/some/all) and
  a parent row checks every digest underneath it; the Delete button acts on the
  checked set and reports the freed bytes.

**P4 — list virtualization and history cap (large).**
- Windowed chat list and message list. **Done:** both use `ListState`, keep
  tail-following for new messages, and splice prepended history pages without
  moving the reader's viewport.
- **Done (§7.23):** retained history is capped per chat at
  `HISTORY_RETAINED_PAGES = 64` pages (`HISTORY_RETAINED_MESSAGES = 2048`
  messages, `net.rs`). `store_history`, `store_message` and `load_chat_cache`
  keep the newest window and drop the oldest entries;
  `request_older_history` and `retry_history` refuse further pages at the cap,
  so the pagination cursor (`messages.first().sent_at`) stays contiguous and
  cannot cycle. `ChatHistoryStatus` gained `capped: bool` (`has_more` clears
  at the cap); `retry_history` and `store_message` also clear a stale page
  `error` at the cap so the footer never shows a dead «Повторить»
  (`store_message` clears it unconditionally once the window is at the cap),
  and a cap refusal in `request_older_history`/`retry_history` bumps the net
  revision when the state actually changed, so the idle poll repaints the
  footer even though the call returns `false`.
  **UI follow-up done (§7.24):** `frames/chat/messages.rs::history_control`
  paints «Показана последняя часть истории» when `history.capped` is set
  instead of the «Начало истории» fallback.
- Still open: revisit the dual-pane mount during the mobile slide (flat
  placeholder or cached snapshot).

**P5 — assets and typography (product decision).**
- Replace the three animated-canvas icons with small pre-rasterised images,
  keeping the hand-drawn sources in a generator; this removes the path pass
  without patching wgpu.
  **Superseded (§7.24):** the client now draws every icon from the shared
  vector `Icon` enum (`src/client/widgets/icons.rs`, 31 glyphs) on one 24×24
  grid — no font glyphs, no Unicode symbols, no images. The per-glyph path is
  still tessellated per frame; a cache keyed by `(Icon, size)` is the open
  follow-up (see `docs/UI_KIT.md`).
- Keep the current font fallback strategy: the tofu problem is solved by not
  relying on system glyphs for UI icons.
- **Done:** chat photos and videos draw a cached 512 px thumbnail instead of
  the original file (§7.6); the embedded preview covers the decode window.
- **Done:** the media tile no longer paints its `input`-coloured background
  under a photo/video that covers the whole tile. That was one extra
  tile-sized blended quad per image (fill rate, not decode). The background is
  only drawn while there is nothing to show, and the tile now resolves the
  cached path once per frame instead of twice.
- **Done:** the multi-line message field wraps through the text system, so soft
  wraps, hard breaks, the caret and selection share one layout (§7.6).

---

## 9. File index

| file | why it matters |
| --- | --- |
| `src/client/frames/main.rs`, `main/render.rs` | `MainView::render`: whole-window render, per-frame clones, transitions, mobile chat pane at the root (`chat_pane_top`/`chat_pane_left`) and constant-height clipped top-bar slot (`topbar_exit_offset`), hoisted `net.statuses()` snapshot, attachment sheet mount + `release_evicted_thumbnails`, 100 ms media/thumbnail poll, single `request_animation_frame` gate |
| `src/client/frames/main/state.rs`, `main/settings_actions.rs`, `main/chat_dialog_actions.rs` | server metadata/recovery sync (`metadata_revision` gate, `registration_requests` snapshot), settings and theme-apply/preview/commit actions (incl. `set_theme_glass_opacity`/`set_theme_glass_matte`), chat dialog sync, `MainView::is_animating` (including toggle/cache-menu/tab/advanced/viewer/attach-sheet tweens) |
| `src/client/frames/main/messaging.rs`, `main/keys.rs`, `main/editing.rs`, `main/navigation.rs` | attachment-sheet actions (open/tab/toggle/browse/import/send/close, `handle_attach_sheet_pan` with `SheetDrag`, `maybe_auto_submit`), keyboard routing while the sheet is mounted (Esc closes, Enter sends, other keys swallowed), `EditTarget::AttachCaption` editing, sheet teardown on chat switch/back |
| `src/client/frames/main/server_edit.rs`, `main/media.rs`, `main/chat_info_actions.rs` | server dialog «Advanced» reveal tween (`ADVANCED_REVEAL`, 150 ms), per-frame media viewer sync (`sync_controls_anim`) and close, chat-info tab transition start |
| `src/client/frames/chat.rs`, `chat/messages.rs`, `chat/composer.rs`, `chat/attachments.rs` | active-chat frame, virtualized message list and caches, history-control cap hint, composer/upload ring, audio/media tiles, attach button opening the sheet |
| `src/client/frames/chat/attach_sheet.rs` | attachment bottom sheet: geometry/`sheet_top`, `SHEET_OPEN`/`SHEET_CLOSE`/`SHEET_SETTLE`, `SheetDrag` + `sheet_swipe_*` gestures, selection cap/helpers, `AttachSheetDraft`, `import_selection`, memoized `tile_labels`, grid/tab bar/caption/footer render |
| `src/client/media_library.rs`, `media_library/android.rs`, `media_library/desktop.rs` | device media library: per-tab snapshots/revisions, 60-item paging, generation discard on workers, Android permissions state machine, 96-entry thumbnail LRU + decode pool 2..=4 + `release_evicted_thumbnails`, desktop bounded scan (depth 6 / 20k / 5k) and 256 px thumbnails, `import_to_cache` (≤1 GiB) |
| `android/app/src/main/java/dev/gpui/mobile/GpuiMediaLibrary.java` | MediaStore bridge: `queryTab` (MediaStore.Files / Audio, LIMIT/OFFSET with cursor-skip fallback, `is_pending = 0`), `hasTabPermission`/`requestTabPermissions` (per-API-33 permissions via `GpuiPermissions`), `openSettings`, `thumbnail` (`media-thumbs`, 256 px, prune 512), `importMedia` (`GpuiPathPicker.importUri`) |
| `src/client/frames/chatlist.rs` | virtualized chat list, memoized subtitles and account identity |
| `src/client/frames/menu.rs`, `menu/drawer.rs`, `menu/{rows,account,updates}.rs` | drawer shell, scrim, kit rows and vector icons |
| `src/client/frames/settings.rs`, `settings/page.rs`, `settings/theme.rs`, `settings/appearance.rs` | settings pages (constant-width `Modal` appear), theme v2 editor rows/swatches/cached labels (incl. whole-percent Glass labels), frozen editor layout (`ThemeEditDraft::layout` + `freeze_layout`), preview/commit sliders, two-column `grid_column_width` preset/accent grid, Glass opacity/matte section, desktop-only background control |
| `src/client/frames/settings/plugins.rs`, `settings/memory.rs` | plugins page (cached settings sections, `PluginHost` rows), memory page (`ListRow`/`Chip` cache tree, `CACHE_MENU_TWEEN` server-dropdown reveal) |
| `src/client/frames/chat_info.rs` | chat-info panel (constant-width appear), Info <-> Notifications 200 ms crossfade/slide (`start_tab_transition`, passive outgoing page), sliding tab pill via `SegmentedControl::selection_position`, separate scroll handles per tab |
| `src/client/frames/server_dialog/draft.rs`, `server_dialog/render.rs` | server dialog draft fields and overlay render, `advanced_anim` fade/slide of the «Advanced» section |
| `src/client/frames/media_viewer.rs`, `media_viewer/render.rs`, `media_viewer/controls.rs` | viewer state, entrance (`VIEWER_APPEAR_SLIDE`), show/auto-hide controls tween (`controls_anim`, 140 ms), transport/rotate chrome |
| `src/client/widgets/kit/**` | `KitStyle` `Copy` snapshot (`frost` tint, `with_layout_of`), `LabelAlign`, `Button`/`IconButton`/`Card`/`ListRow`/`Badge`/`Chip`/`SegmentedControl` (opt-in sliding pill)/`Slider`/`SettingRow`/`Modal`/`ProgressBar`, fixed `width`/`value_width`, thread-local slider drag state and `TOGGLE_ANIMS` (`toggles_animating`), handler helpers |
| `src/client/widgets/icons.rs` | `Icon` enum (31 glyphs, `ALL` registry), `icon()` vector canvases on a 24×24 grid (`PathBuilder` + quads); non-icon canvases stay in their modules |
| `src/client/widgets/text_input/field.rs` | `TextField` with `Copy` `FieldStyle`, caret id only when focused |
| `src/client/theme.rs` | Theme v2: 32 semantic tokens, `ThemeStyle` (Calm/Glass/Compact), `glass_opacity`/`glass_matte` (style defaults, clamping, legacy fallback), 5 presets, 7 accent families, semantic helpers (`panel_bg`, `surface_alt`, `frost`, `matte`, `overlay`, `border`, `shadow`), legacy derivation + stock migration, `HexColor` (hex text + cached `Rgba`) |
| `docs/UI_KIT.md` | theme v2 / kit / icon contract, usage rules and UI frame-cost rules |
| `src/client/animation.rs` | render-driven tween clock |
| `src/client/net.rs`, `net/chats.rs`, `net/state.rs` | per-frame locks, `Arc` snapshots, `chat_subtitle` cache, history cap |
| `src/client/avatar.rs`, `path_cache.rs` | avatar/file TTL caching |
| `src/client/net/stream.rs` | loopback Range server for progressive video |
| `src/client/net/cache.rs` | sharded cache paths, startup scan and the memory tree |
| `src/client/frames/settings/memory.rs` | auto-download presets and the cached-file tree |
| `src/client/frames/media_viewer/transform.rs` | zoom/pan/rotation math and rotated thumbnails |
| `src/client/app.rs`, `mobile.rs` | Android startup, window options |
| `android/app/src/main/java/dev/gpui/mobile/GpuiActivity.java` | install intent, video frame/duration JNI helpers |
| `android/app/src/main/java/dev/gpui/mobile/GpuiInputActivity.java` | IME inset measurement, input proxy |
| `themes/default.json` (runtime, gitignored) | theme file on disk; the legacy stock palette is migrated once by `Theme::load_or_create` |
| gpui-mobile `src/android/frame_source.rs` | demand + vsync pacing |
| gpui-mobile `src/frame_pacer.rs` | one-frame-per-vsync policy, adopted refresh interval |
| gpui-mobile `src/frame_report.rs` | per-frame tick/gap summary the renderer cannot see |
| gpui-mobile `src/android/window.rs` | surface creation, Mailbox, draw |
| gpui-pre-wgpu `src/wgpu_renderer.rs` | MSAA, path pass, bind groups, present |
| `vendor/gpui-pre-wgpu/src/wgpu_renderer.rs` | vendored renderer with configurable direct paths, `FrameScratch`, `PassState` dedupe, rounded/bordered pipeline routing, one instance bind group with absolute indexing |
| `vendor/gpui-pre-wgpu/src/shaders.wgsl` | `vs_quad_rounded` / `fs_quad_rounded`, `vs_quad_bordered` / `fs_quad_bordered`, shared `quad_shape_color`, `quad_sdf_impl` fast path, `textureSampleLevel(..., 0.0)` |
| `vendor/gpui-pre-wgpu/TAMUCO_PATCHES.md` | exact diff against upstream 0.3.12 (rounded + bordered pipelines, instance bind group, probes) |
| gpui-pre `src/text_system/line_layout.rs` | text cache |
