# Tamuco patches to `gpui-pre-wgpu` 0.3.12

This directory is a vendored copy of `gpui-pre-wgpu` 0.3.12 (crates.io,
checksum `dc76608d385f6d0dcbad44504b1bf669dac3b7d7ffa2885acdb7c1c358caf852`),
wired in through `[patch.crates-io]` in the workspace `Cargo.toml`.

Upstream is unchanged except for the path rasterization work below. Everything
else still tracks the published release, so re-applying these edits when the
crate is updated is a small, well-contained diff.

## Path rasterization: no full-window MSAA intermediate on Android

Upstream draws every `canvas`/`PathBuilder` primitive into a full-window
intermediate texture that is optionally 4x MSAA, then composites it back. That
costs a full clear of the intermediate, a full MSAA resolve and two main-pass
breaks (`LoadOp::Store` then `LoadOp::Load`) for a single spinner or icon.
At 1080x2400 this is roughly 100 MB of memory traffic per frame, which is
enough to dominate a budget phone's frame budget.

Changes in `src/wgpu_renderer.rs`:

- `RenderingParameters` gained `direct_paths`.
- `RenderingParameters::new` picks the path mode:
  - Android: `path_sample_count = 1`, `direct_paths = true`.
  - Other targets: upstream behaviour (`path_sample_count` = highest supported
    of 4/2/1, `direct_paths = false`).
  - `GPUI_PATH_SAMPLES=4|2|1` overrides the sample count (clamped to what the
    surface format supports).
  - `GPUI_PATHS_DIRECT=0|1` overrides the mode; direct mode forces
    `path_sample_count = 1` because the rasterization pipeline is created with
    that sample count and is drawn into the 1x main pass.
  - The choice plus the adapter name/backend is logged once at renderer
    creation.
- `render_frame` no longer allocates the intermediate/MSAA textures when
  `direct_paths` is on.
- `record_frame` draws path vertices straight into the open main pass via
  `draw_paths_direct` instead of dropping the pass, running a separate
  rasterization pass and reopening the pass.

Why this is visually equivalent: `fs_path_rasterization` already computes
analytic coverage (`alpha = saturate(0.5 - distance)`), and the pipeline blends
with `PREMULTIPLIED_ALPHA_BLENDING`. Premultiplied `over` is associative, so
rasterizing the paths directly onto the frame target gives the same result as
rasterizing them onto a transparent intermediate and compositing that once.

## Frame timing summary

`WgpuRenderer::draw` now measures the time spent in:

- `get_current_texture` (`acquire`);
- encoding/submitting the frame (`render`);
- `queue.present` (`present`);
- everything between the previous present and this acquire (`other`: the
  event-loop pace plus layout and prepaint);
- the wall-clock gap between consecutive draws (`interval`, with the max).

Every two seconds (always on Android, or with `GPUI_FRAME_STATS=1` elsewhere)
it logs one `gpui-wgpu frames=… fps=… acquire=…ms acquire>8ms=… render=…ms
present=…ms present>2ms=… other=…ms interval=…ms max_interval=…ms
probe_drain=…ms probe_gpu=…ms probe_present=…ms probe_scene=…` line. The renderer
creation log also includes the surface size, format, present mode and alpha mode.
This distinguishes a CPU-bound frame, a vsync wait and a throttled swapchain
without a profiler. `acquire>8ms` / `present>2ms` count the frames of the window
that waited that long, because a mean of 20 ms can mean every frame waited or one
frame waited a second, and those have different causes.

`present`/`acquire` can block for two very different reasons: the GPU has not
finished the queued frames, or the compositor has no free buffer. To tell them
apart, once per summary window the renderer first drains the queue
(`poll(Wait)` with no index, logged as `probe_drain` — on its own that is how
deep the swapchain queue was), then draws one frame, waits for its
`SubmissionIndex` and logs that wait as `probe_gpu`. Because the queue was
drained, `probe_gpu` is one frame of GPU work; without the drain a deep queue
makes a 2 ms frame look like 140 ms of shader time. `probe_gpu=-1.00` means the
window did not get a probe sample.

The probe stalls one frame (it drains the queue and waits for the submission),
which is why the default is one sample per window. `GPUI_FRAME_PROBE=repeat`
probes every 30 frames instead, and `repeat:N` every `N` frames, trading a few
stalled frames for a distribution. Each summary prints the latest sample, so a
run shows the spread of `probe_gpu` (and the `probe_scene` of the same frame)
without a trace. A malformed or zero period falls back to 30 frames rather than
probing every frame.

`probe_scene` describes the same probed frame as `kind<count>/<M>M` pairs
(`q` quads, `s` shadows grown by `3 × blur_radius`, `p` paths plus their vertex
count, `m`/`u`/`c` monochrome/subpixel/polychrome sprites, `sq` the area of
opaque image sprites, `qf` the target area the pass clear replaces instead of
drawing the bottom-most full-window fill), where `M` is million device pixels and
a 1080x2292 screen is 2.5M. Areas are primitive areas clipped to the
`content_mask`, so a
scrolled-out row adds nothing; the opaque-cover and sprite-cover cuts are not
subtracted, so `q` is an upper bound on the shaded pixels rather than the final
instance area. Quads are split into `qo` (plain opaque), `qb`
(plain translucent) and `qc` (general shader), and `qc` is itself split into
`qcr` (rounded solid), `qcb` (bordered) and `qcg` (gradient or pattern), so the
deferred `fs_quad` specialization can be judged by the branch that actually
covers pixels. Behind the summary the renderer also logs the six largest quads
of the probed frame as `probe quad <w>x<h>@<x>,<y> alpha=…`, which names the
layers that make up the pixels instead of leaving a sum.

Measured on a realme 8i: an almost empty chat list reports `q9/5.0M` and costs
`probe_gpu=13.9ms`; the theme editor reports `q100-204/20-25M` and costs
34-38 ms. Shadows and text are not involved at either size (`s0/0.0M`,
`m≈400/0.3M`), and 20-25M is eight to ten full screens of quads.

## Android present mode and frame pacing

`gpui-mobile` asks for `PresentMode::Mailbox`. On the Mali-G57 of a realme 8i
that makes `vkQueuePresentKHR` block for 20–27 ms per animated frame while the
CPU encode costs ~1.5 ms, which serialises the tick with the swapchain and
leaves the UI at ~27 fps.

`Fifo` moved that wait: `present` fell to ~1 ms but `acquire=14-24ms
render=1.1ms present=1.0ms interval=35ms other=13ms`, still ~28 fps. Both
`Fifo` and `Mailbox` hand the frame rate to the compositor: `acquire` blocks
until SurfaceFlinger releases the image it latched at the last vsync, and the
platform frame pacer *also* waits for `AChoreographer`, so the loop pays two
display intervals per frame (2 × 16.7 ms ≈ 33 ms, matching the measured 35 ms
and the 100-150 ms of buffered frames the user sees as input lag).

Asking for four images (`desired_maximum_frame_latency = 3`) does not lift the
wait, because the depth of the Android buffer queue, not the swapchain, is what
runs out.

The renderer therefore prefers `PresentMode::Immediate` on Android, falling
back to `Fifo` when the driver does not advertise it. `Immediate` makes both
`acquire` and `present` non-blocking, so the frame pacer becomes the only gate —
which is what the platform intended — and the compositor latches the newest
finished buffer at each vsync, so the UI does not tear; a frame that misses a
latch is replaced instead of queued. The creation log lists the supported
modes and the one that was picked (`present modes=[…] -> …`).

The creation log also reports `transparent=` and `latency=`, so a translucent
window (which forces SurfaceFlinger into GPU composition) is visible in the
same line as the surface format.

This instrumentation is diagnostic and can be deleted once Android frame pacing
is settled.

## What the first Perfetto trace changed

An earlier reading of the numbers above said the loop paid two display intervals
per frame because `acquire` blocked on a latched buffer. A 20 s Perfetto capture
of a release build (`docs/PERFORMANCE.md` §7.1) does not support that on this
device:

- inter-frame gaps are 22–35 ms with a mode at 35 ms and no quantisation to the
  8.3/16.7 ms vsync grid, so the cadence is cost-bound rather than
  pacer- or vsync-gated;
- 43 of 352 `AcquireNextImageKHR` calls block (avg 19.2 ms, max 45.4 ms); the
  rest return in well under a millisecond, so `acquire` is not the steady-state
  wait;
- the main thread uses 7 ms (p50) of the 32 ms gap on CPU and sleeps ~20 ms
  inside the event loop, woken mostly by the Mali driver thread
  (`mali-cmar-backe`) rather than by the vsync callback;
- `probe_gpu` reports 34–37 ms for one drained frame while `fps` lands at ~28.

The steady-state limit is therefore GPU work per frame; the lost vsync wake is a
second, smaller defect. `probe_scene` exists to attribute those 34 ms without a
rebuild per hypothesis.

## Second measurement: the ceiling is not only the GPU

`probe_scene` on a release build then answered what the first trace could not,
and the answer is not "the GPU is always saturated":

| scene | quads | `probe_gpu` | fps |
| --- | --- | --- | --- |
| almost empty chat list | 9 / 5.0M px | 13.9-15.3 ms | ~28 |
| theme editor (19 colour rows) | 100-204 / 20-25M px | 34-38 ms | ~28 |

`interval` is ~35 ms in both cases with `acquire≈20 ms`, `render=1.1 ms`,
`present=1.1 ms`, `other≈13 ms`. On the empty screen the GPU finishes a frame in
14 ms — inside one 60 Hz interval — and the loop still shows 28 fps. So there are
two independent ceilings:

1. a pipeline ceiling at ~35 ms that exists with almost nothing on screen, and
2. a GPU ceiling that lands on the same ~35 ms once a frame covers eight to ten
   screens of quads (20-25M px at 1.3 ms per million).

Removing only the overdraw would not raise the frame rate on an empty screen;
fixing only the pipeline would leave the theme editor slow. Both have to go, and
`acquire>8ms` in the summary now separates "every frame waits" from "one frame
waited a second".

## `GPUI_SKIP`: leave a primitive kind out of the frame

`GPUI_SKIP=quads,shadows,paths,sprites` (any subset) drops those batches from
the main pass. With `probe_scene`/`probe_gpu` it turns "the frame costs 35 ms"
into "the frame costs 35 ms because of shadows" from one launch per kind instead
of a rebuild per hypothesis. The creation log prints `skip=…` and where the list
came from (`environment`, `system property`, `file` or `none`), so a log whose
numbers look too good can be traced to the switch that produced it.
`probe_scene` still describes the composed scene rather than the drawn subset.
Skipped kinds are simply missing from the picture; this is diagnostic only.

A release APK cannot be given an environment variable, so on Android the list is
read from a system property first:

```
adb shell setprop debug.tamuco.skip quads
```

and from a file if the property is unset (an earlier build only supported the
file, so both paths are kept):

```
adb push skip.txt /sdcard/Android/data/dev.tamuco.client/files/gpui_skip
```

`/data/local/tmp/tamuco_skip` is tried as a second location. Both are read once
at renderer creation, so the app must be restarted after changing them; clearing
the property or deleting the file restores the normal renderer.

## Plain opaque quads: no blending, no per-pixel instance read, no masked area

`fs_quad` reads the 160-byte instance record again for every covered pixel
(`load_quad(quad_id)`, `shaders.wgsl:571`) for fields the vertex stage could
have forwarded, then runs two branch chains, a border switch and a blend for
what is often a flat fill. Every quad pipeline also has
`blend: Some(...)` unconditionally, so a fully opaque fill still reads the
destination. For a plain rectangle none of that can change the result.

Changes:

- `shaders.wgsl`: `vs_quad_solid` / `fs_quad_solid` — the colour is converted
  once per instance in the vertex stage and carried as a flat varying; the
  fragment stage returns it.
- `wgpu_renderer.rs`: `QuadKind` and `prepare_quads` classify every quad of the
  frame once on the CPU. A quad is `Solid` when its background is a solid
  colour with alpha ≥ 1, it has no border width and no corner radius; it is
  `Hidden` when `bounds ∩ content_mask` is empty.
- `Solid` quads additionally get their `bounds` replaced with
  `bounds ∩ content_mask`. A filled axis-aligned rectangle is the one primitive
  where clipping the geometry is exact: without a radius or a border, every
  pixel's colour depends only on `bounds`.
- A second pipeline `quads_solid` uses those entry points with `blend: None`
  (`over` with alpha 1 replaces the destination, so the pixels are identical).
- `record_frame` splits the quad batch into contiguous runs of equal
  `QuadKind` and draws each with its pipeline. Splitting a batch cannot reorder
  anything, and `Hidden` runs are skipped entirely.

Why this is exact: for a solid opaque, unrounded, borderless quad the general
shader's fast paths already return `blend_color(solid, 1.0)` for every interior
pixel and read the same bytes from the instance; the mask only turns those
pixels into `discard`. Replacing the whites with the clipped bounds and writing
the same colour without blending produces the same target pixels.

Cost: one `Vec<Quad>` (160 bytes per quad, ~32 KB for 200 quads) and one
`Vec<QuadKind>` per frame, plus one `set_pipeline` per run.

Measurement: `probe_scene` still reports the composed scene, so `q`/`M` stay
comparable between builds. On the theme screen ~10M of the 20-25M shaded
pixels are plain fills, which is where the win should show up in `probe_gpu`.

## Plain translucent quads, occlusion culling, per-class area in the probe

Three follow-ups to the section above, all exact by construction.

### `src/wgpu_renderer.rs` + `src/shaders.wgsl`

- `quad_class` (was the inline test in `prepare_quads`) returns `Plain`
  (flat colour, alpha >= 1, no border, no radius), `Translucent` (the same with
  alpha < 1) or `Complex`. Both plain classes use
  `vs_quad_solid`/`fs_quad_solid`, already added above. The scrim of every
  dialog is a `Translucent` quad covering the whole window (2.475M device
  pixels), so this is the one that keeps a full-screen translucent fill out of
  the per-pixel instance read and the border branches. `fs_quad`'s fast path
  returns `blend_color(background_color, 1.0)` for it, which is the same
  expression the vertex stage now computes.
- A second pipeline `quads_solid_blend` is the same entry points with the normal
  `blend_state` (`Some(color_target)`); `blend: None` would drop the blend and
  change the picture, so the two plain classes need different pipelines.
- `QuadKind::SolidBlended` draws it; `draw_quad_run` picks the pipeline.
- `covers` + the second pass in `prepare_quads`: a quad is `Hidden` when a
  *later* `Solid` quad's clipped rect contains all of its `bounds`. A later
  opaque fill replaces every one of those pixels, and only a plain opaque quad
  reaches every pixel of its clipped rect; a translucent or rounded cover lets
  something through. The unclipped `bounds` of the covered quad is tested, which
  is conservative. Scene order is draw order here: `Scene::finish` sorts each
  primitive vector by `order`, and the batches consume those vectors in that
  order, so a higher index is always drawn later. Cost is O(n^2) on ~200 quads.
- Deliberately **not** done: splitting a border-only quad into four rectangles.
  `fs_quad` antialiases both border edges with a one-pixel SDF ramp (and the
  device has no MSAA at sample count 1), so four hard-edged rectangles would be
  visibly different at fractional positions. Borders stay on the general path.
- `SceneSummary`: the quad area is now also split into `qo` (plain opaque),
  `qb` (plain translucent) and `qc` (complex), using the same `quad_class`, so a
  slow frame names an area instead of leaving it inside `q`. The three add up to
  `q`'s area. `probe_scene` prints them right after `q<count>/<M>M`.

Expected: on a dialog the scrim and all flat panel/field fills leave the general
shader; stacked opaque backgrounds (a pane behind a panel) are dropped entirely.
Nothing changes visually, so a diff of two screenshots at the same scroll offset
should be empty; a non-empty diff means the classification is wrong.

## The content mask as a scissor

`content_mask` used to be only a `discard` in the fragment stage: a scrolled
panel's bounds are rasterized in full and the shader throws away the pixels
outside the mask afterwards. On the theme screen the settings panel is a
984x3661 quad, so ~1.4M of its 3.6M pixels were shaded for nothing, and the same
held for its border quads.

### `src/wgpu_renderer.rs`

- `InstanceBindings::quad_masks`: per quad, the `ContentMask` bounds, in the same
  order as `quad_kinds`, filled by `write_instances` from the prepared quads.
- `scissor_for(mask, target)`: the mask as a pixel rect, expanded outwards to
  whole pixels (`floor` the origin, `ceil` the far edge) and clamped to the
  target. `None` when the rect is empty, i.e. when the mask misses the target.
- `draw_quads` now takes the masks and the target size, and splits a batch into
  runs of equal `(QuadKind, scissor)`. `draw_quad_run` sets the run's scissor and
  returns without drawing when the run's scissor is `None`.
- `record_frame` resets the scissor to the full target after each quad batch,
  because no other batch sets one.
- `SceneSummary::of(scene, target)` gained `qx`: quad area clipped to the target
  but not to the mask, printed next to `q`. `qx - q` is the area the scissor
  stops shading.

Why this is exact: `set_scissor_rect` drops fragments whose pixel lies outside
the rect, and the shader already drops fragments whose pixel lies outside the
mask. The rect is a superset of the mask (outward rounding, clamped to the
target), so the two clips remove the same fragments. Where the two disagree, the
scissor is the *looser* one, and the shader still has the final say. A run whose
rect is empty would be discarded in full, so skipping the draw is exact too.

Cost: one `Bounds<ScaledPixels>` per quad per frame (16 bytes) and one scissor
state set per run where the mask changes; runs inside one scroll view share a
mask, so the number of draw calls does not grow in the common case.

## Cutting a flat quad around a later opaque fill

The `covers` rule above only dropped a quad when a later opaque quad contained
*all* of it. On the theme screen that leaves most of the waste: the scrim
(1080x2292, alpha 0.50) sits under an opaque panel that spans almost the whole
screen, and the chat-list pane (1080x2145) sits under the same panel, so ~4.2M
of the frame's 7.9M shaded pixels are painted and then replaced.

A flat quad is one colour with hard edges at its own bounds, which is exactly
the case where splitting the geometry is exact: draw the part the fill does not
reach, in pieces that do not overlap.

### `src/wgpu_renderer.rs`

- `opaque_rect(quad)` replaces "is this a plain opaque quad" in the cover test.
  It returns the rectangle a quad fills with an opaque colour: the bounds
  inset by `max_radius + 1` when the quad is rounded, so the antialiasing ramp
  of both the straight edges and the arcs stays outside it, then intersected
  with its (mask-clipped) bounds. A bordered or translucent quad returns
  `None`; the reasoning about which part of a border ring is fully opaque is
  not worth it. Every pixel of the returned rect is therefore painted by that
  quad, and only such a rect can make an earlier quad's pixels dead.
- `subtract(bounds, cover)` returns the rectangles of `bounds` outside `cover`
  (up to four: left, right, above, below). They do not overlap, so the pieces
  paint each remaining pixel once; a translucent quad cut this way does not
  double-blend.
- `prepare_quads` cuts a `Solid`/`SolidBlended` quad around the *largest* cover
  that comes after it, found in one reverse pass (`largest_after`), and leaves
  complex quads alone: their edge is part of what they draw, so cutting them
  would show a seam. Following only the largest cover bounds the work per quad
  and the number of pieces, and the normal screen has one panel over one
  background; a smaller cover is simply not cut around, which leaves savings on
  the table but cannot change a pixel.
- `PreparedQuads` now carries `ranges`: the instance range each *scene* quad
  expanded into (a flat quad can become up to four instances, or none). The
  draw loop maps `PrimitiveBatch::Quads(range)` through `quad_instance_range`,
  because the batch range indexes the scene, not the instance buffer.
- Borderless flat quads have no SDF edge, so a cut at an arbitrary coordinate
  is invisible; the cut edges also lie inside the cover's fully opaque interior
  by construction (the cover was inset), so even a fractional seam would be
  painted over.

Expected on the theme screen: the scrim shrinks from 2.475M to two ~48x2292
strips (0.22M) and the pane from 2.3M to two strips (0.21M), ~4.2M fewer shaded
pixels. The probe should show `q` falling from ~7.9M to ~3.6M with `qx` barely
moving, and no visual difference: the only quads that lose pixels are ones an
opaque fill later covers completely.

Cost: a few hundred bounds tests on ~200 quads, negligible next to the pixels
saved. Unit tests `subtract_keeps_everything_outside_the_cover` and
`opaque_rects_are_conservative` check the split and the inset rule.

## Cutting a border-only quad to its ring

A border is painted as a quad the size of the element whose background is fully
transparent: only the ring between the outer and the inner edge can change a
pixel. The settings panel and every rounded button draw their border this way,
so the ring costs the whole element-sized quad in the general shader — on the
theme screen, two of the largest `qc` fills are the panel's rounded background
and its full-element border (see `src/client/frames/settings/*`).

### `src/wgpu_renderer.rs`

- `border_hole(quad)`: for a quad whose solid background has alpha exactly 0 and
  whose maximum border width is positive, the largest interior rectangle that
  the border cannot paint, `None` when a quad is not border-only. The interior
  is found for uniform corners and uniform border (the common case; a quad with
  per-side widths or radii is left whole).
  - A straight edge: the ring is between the outer edge and the inner edge, so
    an inset of `border + 1` (one pixel past the AA ramp) is inside the border.
  - A rounded corner of radius `r` with a border of width `b`: the inner edge is
    a rounded rectangle of radius `r - b`, and the ring is between the two
    rounded edges. Inside the hole, the fragment is at least `border + 1` from
    the straight outer edge, so the only possible paint is the corner's inner
    ramp; keeping the inner SDF below the threshold needs the hole's corner to
    stay inside the inner rounded edge. For `r - b` larger than the one-pixel
    slack the corner of an inset by `(r - (r-b-1)/sqrt(2))` lies exactly inside
    the inner edge (an inscribed square of the inner rounded rectangle, plus one
    pixel), clamped so the straight-edge rule is never violated. When the inner
    radius is exhausted (`r - b <= 1`) the corner inset is computed the other
    way, pushing the corner outside the *outer* edge — that needs an inset of
    `r + (r+1)/sqrt(2)`, which is larger, so it is only used when it also
    satisfies the straight-edge rule.
  - The test `border_hole_keeps_every_painted_pixel` runs the inset over
    radii 0-50 and borders 1-10 at fractional origins and proves, by sampling
    the hole (edges at 0.25-px steps, corners at 0.05-px steps) with a CPU
    model of `fs_quad`'s SDF branches, that no dropped fragment paints.
- `prepare_quads` cuts a `General` quad around its hole when `border_hole`
  finds one: each of the up-to-four bands keeps the original bounds, radii,
  border widths and border colour (so the SDF is identical) and sets its content
  mask to `band ∩ original mask`, which the existing mask→scissor path turns
  into a scissor per run. Every kept pixel is identical to before; the only
  change is that pixels inside the hole are not rasterized.
- A background with any alpha is left alone, as are quads whose ring leaves no
  interior, and per-side widths/radii.

Expected on the theme screen: the panel border shrinks from ~984x3661 to four
~1-12px strips, and each rounded button's border from the button to four strips.
The probe's `qc` count should fall by roughly the bordered elements' area with
`qx` matching; `probe_gpu` should follow. No visual change by construction; the
unit tests prove the partition and that the hole drops nothing that paints.

Cost: two `subtract` calls per border-only quad (a few bounds ops), far below
the pixels saved.

## Opaque image tiles cut the fills under them

A chat photo is drawn over its bubble background (and that over the chat
background), so a tile is blended three times even though the last paint is an
opaque image. The first two paints are dead overdraw: at 320 logical px and 2.75x
that is up to 0.77M device pixels per photo, or ~1 ms at the fill rate measured
in `docs/PERFORMANCE.md` §7.2. `prepare_quads` already cut quads around later
opaque quads; this extends the same cover to polychrome sprites.

### `src/wgpu_atlas.rs`

- `WgpuAtlasTextures::insert` already walks every pixel to swizzle the upload,
  so for `AtlasTextureKind::Polychrome` it also scans the alpha byte
  (`image_is_opaque`: non-empty, a multiple of four bytes, every fourth byte
  `0xFF`) and records the tile in `opaque_tiles: HashSet<(u32, u32)>`, keyed by
  texture index and tile id (`tile_key`). Etagere ids are only unique inside one
  texture, hence both parts.
- `remove` drops the entry with the tile; `clear` and `handle_device_lost` clear
  the whole set with the storage, so a reused slot cannot inherit a stale hint.
- `WgpuAtlas::tile_is_opaque(tile)` is the renderer's query. A tile with one
  translucent texel is not a cover: the `preview.resolve()` fallback and
  uploaded PNG/WebP previews can carry alpha, so the renderer cannot assume
  opacity from the client.
- Test: `opacity_scan_reads_the_alpha_byte_of_every_pixel` (opaque, one
  translucent texel, colour channels ignored, empty and truncated data).

### `src/wgpu_renderer.rs`

- `SpriteCover { order, rect }` and `sprite_interior(bounds, corner_radii,
  opacity, content_mask)`: bounds inset by the largest corner radius plus one
  pixel, intersected with the sprite's content mask, only when `opacity == 1`.
  That is exactly the part of the sprite `fs_poly_sprite` paints with the alpha
  factor 1 (its interior fast path starts at `max_corner_radius + 1`; the inset
  leaves the one-pixel AA ramp and the arcs outside), so a later rectangle of it
  replaces every pixel it covers. `opacity < 1` or a translucent tile covers
  nothing.
- `sprite_covers(scene, atlas)` collects those rectangles in draw order. Quads
  sort before sprites of the same order, so `order >= quad.order` means "drawn
  later".
- `prepare_quads(scene, sprite_covers)` keeps the existing reverse pass but now
  tracks the largest opaque quad and the largest sprite cover after each quad
  separately. Flat quads choose the bigger cover, exactly as before. `General`
  quads (which the flat cut leaves whole because their edge is part of what they
  draw) are cut around the same bigger cover (see the section below): each band
  keeps the original bounds, radii, border widths, border colour and gradient,
  and sets its content mask to `band`, which the existing mask→scissor path turns
  into a scissor per run. The dropped rectangle lies inside a later sprite's
  full-opacity interior or inside a later opaque quad's full paint, so the seam
  is painted over; the border ring and the AA ramp keep their pixels.
- `write_instances` passes no covers when `GPUI_SKIP=sprites` is set: with the
  sprites gone, the cut rectangles would have no painter.
- `SceneSummary` gained `sprite_covers` and prints it as `sq<count>/<Mpx>M`,
  the target area opaque image sprites claim. `c` remains the whole sprite
  footprint; `sq` is the share that can no longer double as dead fill.
- Tests: `sprite_interior_stays_inside_the_opaque_part_of_the_sprite` samples
  the cover edges at quarter-pixel steps and checks the shader's full-opacity
  condition for radii 0-24, the opacity/radius/mask rejections, and the exact
  insets; `an_opaque_sprite_cuts_the_fills_under_it` checks the four-band
  partition (area and non-overlap) for rounded and flat quads, that every band
  keeps the original geometry, and that a sprite of an earlier order changes
  nothing; `opaque_flag_follows_the_tile_lifetime` checks insert/remove through
  the real atlas. Crate tests are 55.

Expected: on a photo bubble the rounded fill drops from its interior to four
bands, up to ~0.7M fewer shaded pixels per photo (the chat background under the
bubble was already cut by the bubble's own opaque-quad cover). No visual change
by construction; `probe_gpu` before/after on the same photo chat is the
measurement.

## `fs_quad` reads no instance record

`fs_quad` serves every rounded, bordered or gradient quad, which on the
settings/theme screen is nearly all shaded pixels. It called
`load_quad(input.quad_id)` — a 160-byte storage read, a ten-texel fetch on
WebGL2 — before any colour math, then branched on fields from that record.

### `src/shaders.wgsl`

- `QuadVarying` gains five flat varyings and loses `quad_id`: `bounds`
  (origin and size), `corner_radii`, `border_widths`, `background_params` (tag,
  colour space, gradient angle or pattern height, border style) and
  `background_stops` (the two gradient percentages). Small integers pass
  through `f32` exactly and the angle is a bit-exact float pass-through.
- `vs_quad` fills them from the record it already loads; `fs_quad` rebuilds the
  `Background` fields `gradient_color` reads — the colours already travelled as
  `background_solid`/`background_color0`/`background_color1` — and leaves the
  rest of the arithmetic untouched, so every fragment is computed from the same
  values as before. Ten varying locations are used; WebGL2 guarantees at least
  15, and the crate's naga tests validate both variants.
- `vs_quad_solid`/`fs_quad_solid`, `fs_path_rasterization` and the sprite paths
  are unchanged.

### `src/wgpu_renderer.rs`

- `bigger_cover(quad, sprite)` is the "larger of the two covers" rule, now
  shared by flat and `General` quads.
- A `General` quad can lose the rectangle a later opaque fill repaints, not only
  the one an opaque sprite does. Bands keep everything the shader antialiases,
  so the border ring, the rounded edge and the gradient are drawn exactly as
  before; only the content mask changes, and the dropped pixels are repainted by
  the later draw. Test:
  `an_opaque_quad_cuts_the_interior_of_a_rounded_quad` (band partition, area,
  preserved geometry, draw-order rule). Crate tests are 55.

## The bottom fill is the render-pass clear

Every screen's first draw is the full-window root background: a plain opaque
quad, 2.47M device px at 1080x2292, drawn over a transparent clear and then
mostly repainted by everything above it. The pass now clears to its colour and
does not draw it.

### `src/wgpu_renderer.rs`

- `root_fill(scene, target, allow)` accepts a frame only when the first batch is
  `Quads(0..)` (batches sort by `(order, kind)` with shadows before quads, so
  nothing is drawn before it), `scene.quads[0]` is `QuadClass::Plain`, and both
  its bounds and its content mask contain the whole target. `allow` is
  `clear_can_replace_root_fill()`: not `GPUI_SKIP=quads`, and a plain
  `Rgba8Unorm`/`Bgra8Unorm` target so no sRGB encode separates the two paths.
- `clear_color(hsla)` converts with `Rgba::from(Hsla)` — the same `f32`
  operations in the same order as the WGSL `hsla_to_rgba` — and passes
  `byte / 255` with the byte rounded by ties-to-even, so the driver's unorm
  conversion lands on exactly the byte `fs_quad_solid`'s fragment would write.
- `write_instances` drops every instance of `scene.quads[0]`
  (`drop_first_quad`, which shifts the later ranges so every batch keeps its
  instances) and returns the colour as `InstanceBindings::clear`; `record_frame`
  uses it as the pass's `LoadOp::Clear`. The headless renderer goes through the
  same path and is equally exact.
- `probe_scene` appends `qf<0|1>/<Mpx>M`, the target area replaced by the clear
  (still included in `qx`).
- Tests: `a_full_window_fill_can_become_the_clear`,
  `the_clear_colour_is_the_solid_pipeline_output`,
  `dropping_the_root_fill_keeps_the_other_ranges_in_order`. Crate tests are 58.

## A bordered panel covers what is under it

The settings/theme screen is the last one below 120 fps. Its scene is a
still-mounted body, a full-window 50% scrim and the settings panel, which on a
phone covers almost the whole window. The panel is
`bg(panel).rounded().border_1()`, and `opaque_rect` used to refuse every
bordered quad, so neither the body fill nor the scrim was cut around it.

### `src/wgpu_renderer.rs`

- `opaque_rect` no longer requires a borderless quad. `fs_quad` paints the
  background first and the ring over it, and its interior fast path is
  `blend_color(background_color, 1.0)`, so an opaque solid background makes the
  whole quad opaque: a dash gap shows the background, an alpha-bordered ring
  blends over it, and a border only grows inwards from the same antialiased
  outer edge the `radius + 1` inset already excludes. A translucent background
  still disqualifies the quad, which is why nothing changes while a panel is
  animating in.
- Effect: the body under the panel is culled there and the scrim is not blended
  there (its four bands are drawn, the interior is skipped). The panel is still
  drawn whole, edges included.
- Tests: `a_bordered_panel_hides_the_fills_under_it` (body + scrim + rounded
  bordered panel, exact band areas, transparent and dashed borders still cover,
  a 90%-alpha panel does not), and `opaque_rects_are_conservative` now asserts
  the bordered interior and the background-alpha rule. Crate tests are 59.

## Sprite batches are scissored to their content mask

Quad batches got a real scissor from the content mask early on; sprite batches
did not. `draw_sprites` set the pipeline and three bind groups and issued one
draw over the whole range, so an image clipped by a scroll viewport or by another
pane was sampled over its full bounds and discarded per fragment. Image
fragments are the most expensive in the frame, and a chat always has photos
half-scrolled out of its viewport.

### `src/wgpu_renderer.rs`

- `InstanceBindings` carries the content mask of every mono, subpixel and
  polychrome sprite in instance order (`sprite_masks`).
- `scissor_runs(masks, range, target)` groups contiguous instances that share a
  `scissor_for(mask)` into runs; a mask that misses the target is an empty run
  and is skipped.
- `draw_sprites` takes the masks and the target, sets one scissor per run and
  restores the full-target rectangle afterwards. Sprites of one batch normally
  share their viewport mask, so this is still one draw.
- Exact by the same argument as the quads: `scissor_for` expands outwards to
  whole pixels and clamps to the target, and the shader's mask test is unchanged,
  so the scissor only stops fragments the shader would discard.
- Test: `sprite_runs_split_on_the_shared_scissor`. Crate tests are 60.

## Probe: splitting `qc` and repeatable GPU samples

### `src/wgpu_renderer.rs`

- `QuadClass` gained `Rounded` and `Bordered` next to `Plain`, `Translucent` and
  `Gradient`. `quad_class` decides in this order: non-solid background →
  `Gradient`; any non-zero border width → `Bordered`; any non-zero corner radius
  → `Rounded`; otherwise opaque → `Plain`, translucent → `Translucent`.
  `is_complex()` is exactly the three branches the general shader serves, so
  `prepare_quads` still routes the same quads to `QuadKind::General` and the
  plain pipelines are unchanged.
- `SceneSummary` keeps `plain_quads`, `translucent_quads` and `complex_quads`
  plus `rounded_quads`, `bordered_quads`, `gradient_quads`. The three sub-areas
  add up to `complex_quads.1`, so the printed `qc` is still a total and
  `qcr`/`qcb`/`qcg` name its components. This is bookkeeping only; nothing in
  the draw path changes.
- `FrameStats::wants_probe` reads `GPUI_FRAME_PROBE` once (a `OnceLock`) through
  `probe_period_from`: absent → one sample per window (unchanged), `repeat` →
  every 30 frames, `repeat:N` → every `N` frames, with malformed/zero values
  falling back to 30. `frames_since_probe` counts probes in repeat mode; the
  sample fields are overwritten by each probe, so the 2 s summary shows the
  latest one and the log carries the run's spread.
- Tests: `quad_classes_name_the_fragment_branch` (each shape maps to its branch,
  border wins over radius, and `is_complex()` matches the general-shader set) and
  `probe_period_parses_repeat_modes` (defaults, `repeat`, `repeat:N`, malformed
  and zero values). Crate tests are 50.

Use: `GPUI_FRAME_PROBE=repeat` on a release build, read the `qc`/`qcr`/`qcb`/
`qcg` areas and the `probe_gpu` samples, then run `GPUI_SKIP=quads` for the same
screen. The difference between the two `probe_gpu` distributions is the quad
pass' cost; the `qcr`/`qcb` split says which branch would shrink if `fs_quad`
forwarded its shape as varyings or split into `RoundedSolid`/`BorderSolid`
pipelines.

## Sprite fill: polychrome sprites stop re-reading the instance

`fs_poly_sprite` used to call `load_poly_sprite(input.sprite_id)` for every
covered pixel and then run the corner SDF on that record. The instance index came
from the vertex stage, but the load is an aliasing storage-buffer read, so Mali
reloads the 96-byte `PolychromeSprite` per fragment instead of treating it as
uniform. Images are the client's largest blends (a chat tile is up to 0.77M
device pixels on a high-density screen), which made this the most expensive
per-fragment read in the scene.

Changes in `src/shaders.wgsl` (no renderer or `Scene` change):

- `PolySpriteVarying` forwards `bounds` (`origin.xy, size.xy`), `corner_radii`
  (`top_left, top_right, bottom_right, bottom_left`), `opacity` and `grayscale`
  as flat varyings. `fs_poly_sprite` no longer calls `load_poly_sprite`; the
  instance record is read once per vertex.
- New `quad_sdf_flat` / `pick_corner_radius_flat` take those packed varyings;
  the shadow path keeps the struct-typed `quad_sdf`.
- The fragment stage tests `clip_distances` before sampling and uses
  `textureSampleLevel(..., 0.0)`. The atlas has exactly one mip level
  (`wgpu_atlas.rs`), so an explicit level 0 is what implicit derivatives selected
  anyway, and a partially scrolled sprite no longer samples texture for the
  fragments its content mask discards.
- Pixels more than `max_corner_radius + 1` inside every edge have a signed
  distance of at most -1, so `saturate(0.5 - distance)` is exactly 1 and the
  whole SDF is skipped. Large image tiles take this path for almost every
  fragment.

Why this is exact: all forwarded values are per-instance constants that the
fragment stage previously read from the same record, and the skipped SDF branch
provably returns the alpha factor 1 (`blend_color(color, opacity)`), which is the
expression the full path evaluates for interior pixels. No pixel moves; a
screenshot diff of an unchanged list must be empty.

No pipeline split was added for unrounded sprites: after the interior fast path
the remaining per-fragment work is the one-pixel AA band, and the chat tiles are
all rounded. `probe_scene`'s `c<count>/<M>M` is the sprite area (already clipped
to the content mask), so `GPUI_FRAME_PROBE=repeat` before/after the patch on the
same list is the measurement, with `GPUI_SKIP=sprites` only bracketing sprites as
a whole (it removes text too).



`cargo test` for this crate was broken by `cargo package` normalizing
`Cargo.toml`: the upstream dev-dependencies (needed by the shader validation
tests) were dropped, and the cosmic-text font fixtures referenced
`assets/fonts/**` which was not shipped. Two non-behavioural fixes:

- `Cargo.toml` re-adds `naga` (with `wgsl-in`) as a dev-dependency.
- `assets/fonts/lilex/{Lilex-Regular,Lilex-Bold}.ttf` and
  `assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf` are restored from the
  same zed revision (`d2a4fb6`) the crate is snapshot from, so the
  `include_bytes!` paths in `cosmic_text_system.rs` resolve again.

## Rounded solid pipeline and per-frame CPU cleanup

`probe_scene` showed that rounded solid quads (`qcr`, panels, bubbles, dialogs)
were going through the general `fs_quad`, which runs the background switch and
the full border/dash reconstruction on every covered pixel even though the
background is a single colour and all border widths are zero.

Shader (`src/shaders.wgsl`):

- New `QuadRoundedVarying`, `vs_quad_rounded` and `fs_quad_rounded`. The
  vertex stage forwards `color` (already `hsla_to_rgba`), flat `border_color`,
  `clip_distances`, flat `bounds` and flat `corner_radii`; the fragment stage
  never reads the instance record. It clips first, then takes an interior fast
  path (`max_corner_radius + 1` inside every edge, which is a subset of the
  general `is_within_inner_straight_border && !is_near_rounded_corner` test and
  returns `blend_color(color, 1.0)`), then evaluates the general zero-border
  reduction verbatim (`reduced_border = (-0.5, -0.5)`): the same `outer_sdf`,
  the same three `inner_sdf` cases, the same `border_sdf < 0.5` mix (a
  zero-width border still blurs `border_color` into the antialiasing ramp of a
  rounded corner) and the same final `blend_color(color, saturate(0.5 -
  outer_sdf))`. The dash branch is provably a no-op for zero border widths
  (`dv_* = 0`, `max_t = 0 < 1.0`, `unrounded = false`), so it is omitted.
- `quad_sdf_impl` merges the `corner_radius == 0.0` case with a point inside
  the inset quad (`both components <= 0`): both return `max(p) - radius` with
  no `sqrt`; for radius 0 that is bit-identical to `max(p)`. This removes the
  `sqrt` from every interior fragment of every rounded quad (both `fs_quad` and
  the sprites/shadows sharing `quad_sdf_impl`), not only the new pipeline.
- `fs_quad_rounded` interior fast path only triggers when the quad is larger
  than `2 * (max_corner_radius + 1)` in both axes (the `point >= margin` and
  `point <= size - margin` test cannot hold otherwise). Small pills and buttons
  (height <= 2r + 2) therefore take the general corner SDF path; that is
  correct, just not accelerated by the interior shortcut.
- `fs_mono_sprite` clips on `clip_distances` before sampling and uses
  `textureSampleLevel(..., 0.0)` (atlas has one mip level, so level 0 is what
  the implicit sample chose, and no derivatives are needed in non-uniform
  control flow any more).
- `fs_path` samples the single-mip path intermediate with
  `textureSampleLevel(..., 0.0)` as well.

Renderer (`src/wgpu_renderer.rs`):

- `WgpuPipelines::quads_rounded` (entry points `vs_quad_rounded` /
  `fs_quad_rounded`, normal blending so translucent backgrounds and the AA ramp
  still blend, same layouts and vertex layout as `quads`).
- `QuadKind::RoundedSolid`. `prepare_quads` routes `QuadClass::Rounded` (solid
  `background.as_solid()`, all border widths zero, at least one non-zero corner
  radius, any alpha) to it; bordered and gradient/pattern quads stay
  `General`. `RoundedSolid` uses the geometry-preserving band branch of
  `General` (original bounds, radii and border widths are kept; only
  `content_mask.bounds` shrinks per band) because the rounded edge depends on
  the original rectangle; `border_hole` returns `None` for it (zero borders).
  `QuadClass` and the probe counters are unchanged.
  Batching consequence: `RoundedSolid` and `General` are different pipelines,
  so interleaved rounded-solid and general quads with the same scissor now form
  separate draw runs instead of one shared `fs_quad` run. The per-draw state is
  still deduped by `PassState` where consecutive runs share it.
- `FrameScratch` on `WgpuRendererCore`: working quads/kinds, cover vectors,
  `PreparedQuads` outputs, `quad_masks`, three sprite mask vectors and path
  rasterization vertices are cleared and reused across frames.
  `InstanceBindings`'s quad kinds/ranges and mask vectors are returned to the
  scratch by `WgpuRendererCore::recycle` after the frame is submitted.
  `write_instances` puts the scratch back on both success and error paths
  (`fill_instances` does the work); the path draw helpers hand `path_vertices`
  back before their early returns and on `write_instance_binding` errors (and
  `draw_paths_to_intermediate` checks for the intermediate view before
  allocating anything).
- `subtract` returns `SmallVec<[Bounds<ScaledPixels>; 4]>` (four bands at most),
  removing the per-quad `Vec` allocation.
- `scene.batches()` is collected once per frame into a `SmallVec<[PrimitiveBatch;
  16]>` shared by `prepare_texture_bind_groups`, the batch loop and the
  root-fill test (`root_fill_in_batch`); `root_fill` keeps its signature for
  the probe and tests.
- `PassState` skips repeated `set_pipeline` / `set_bind_group` calls within a
  render pass. It stores an `Arc<wgpu::BindGroup>` clone per slot and compares
  with `Arc::ptr_eq`, so the state owns a strong reference to every remembered
  group: a transient group (a path batch's vertex binding or the path
  intermediate texture bind group) stays alive until it is replaced or the
  pass state is dropped, and a later bind group can never reuse a cached
  address and be skipped. `globals_bind_group`, `path_globals_bind_group` and
  `CachedTextureBindGroup::bind_group` are `Arc<wgpu::BindGroup>` for this.
  Pipelines stay raw pointers because `WgpuResources` owns them for the whole
  renderer lifetime. The state is reset when a new pass starts. Bind groups
  0/1 still dedupe across consecutive quad runs that only differ in scissor.
- `empty_instance_bind_group` is created lazily against the current
  `instance_data` and cleared by `grow_instance_data`, so it never keeps a
  replaced 2 MiB buffer (or texture) alive; the dead inner `data.is_empty()`
  check in `write_instance_binding` is removed (the early return handles it).
- `draw_sprites` walks scissor runs inline instead of building a `Vec` per
  sprite batch (`scissor_runs` stays for its unit test).
- `render_frame` compares the `GlobalParams`/`GammaParams` bytes with the last
  written ones and skips the three `queue.write_buffer` calls when the viewport,
  alpha mode and gamma settings are unchanged.

Tests: `prepare_quads_routes_rounded_solids_to_the_rounded_pipeline` and
`rounded_solid_bands_keep_their_original_bounds` added; the existing naga
validation tests compile the new entry points. `cargo test --features
test-support` in this crate: 62 passed (Windows host; the headless pixel tests
are `cfg(target_os = "linux")` and did not run here).

Recommended follow-up on Linux (not run here): a headless pixel-equivalence
test that renders a `RoundedSolid` scene and the same scene with every quad
forced to `QuadKind::General` (e.g. by a test-only switch in `prepare_quads`)
and asserts the frames are byte-identical. Cover alpha 1.0 and 0.5 backgrounds,
a content mask that clips part of a rounded edge, a later opaque quad that
overlaps part of the rounded quad (the band cut), and a small pill
(height <= 2 * (radius + 1)) that exercises the general SDF path inside
`fs_quad_rounded` instead of the interior shortcut.

## Bordered solid pipeline, and one instance bind group per frame

Two follow-ups from `docs/PERFORMANCE.md` §8 (P1: the remaining `fs_quad`
split, P1.5: the per-frame `create_bind_group` calls). Both are local to this
crate.

### `fs_quad` split: `BorderSolid` (`src/shaders.wgsl`, `src/wgpu_renderer.rs`)

`quad_class` already returned `Bordered` only for a **solid** background with
at least one non-zero border width (`Gradient` is decided first), so every
`Bordered` quad was a `General` quad running `fs_quad`'s whole `gradient_color`
switch — linear gradient, diagonal pattern and checkerboard branches with their
`%`, `floor` and divides — for a background that is one colour. On the theme
screen the largest single quad, the settings panel's `bg(panel).rounded_border_1()`,
is exactly this shape (its opaque background means `border_hole` does not cut
it to a ring), so this is the big remaining area in `qcb`.

- The body of `fs_quad` from the `unrounded` test onwards is extracted into
  `quad_shape_color(position, background_color, bounds, corner_radii,
  border_widths, border_style, border_rgba)`. It contains the corner/border SDF,
  the ring, the dash branch, the `over`/`mix` blend and the final
  `blend_color`. `fs_quad` now computes `background_color` with
  `gradient_color` and calls the helper; the border code is not duplicated, so
  the two pipelines cannot drift.
- New `QuadBorderedVarying`, `vs_quad_bordered`, `fs_quad_bordered`. The vertex
  stage forwards one `color = hsla_to_rgba(background.solid)`, `border_color`,
  `clip_distances`, `bounds`, `corner_radii`, `border_widths` and `border_style`
  (7 locations instead of `QuadVarying`'s 10, and no `background_color0/1`
  varyings). For the solid tag `gradient_color` returns exactly `solid_color`
  from `prepare_gradient_color`, i.e. `hsla_to_rgba(quad.background.solid)`, so
  the helper receives the identical `background_color`; everything after it is
  the same function. `fs_quad_bordered` clips first, like `fs_quad_rounded`.
- Renderer: `WgpuPipelines::quads_bordered` (`vs_quad_bordered` /
  `fs_quad_bordered`, same layouts, topology and blend state as `quads`),
  `QuadKind::BorderSolid`, `prepare_quads` maps `QuadClass::Bordered` to it and
  keeps `QuadClass::Gradient` on `General`. `BorderSolid` shares the
  geometry-preserving band branch of `General`/`RoundedSolid` (original bounds,
  radii, border widths; only `content_mask.bounds` shrinks), including
  `border_hole`, so a border-only quad is still cut to its ring.
- Batching: one more pipeline means interleaved bordered-solid and gradient
  quads with the same scissor form separate runs; `PassState` still dedupes the
  state of consecutive runs.
- Probe counters are unchanged: `qcb` is now the `quads_bordered` area, `qcg`
  stays `fs_quad`.

Deferred: a `Gradient` pipeline (the `QuadClass::Gradient` quads that still use
`fs_quad`). Reasons, not laziness:

- `gradient_color` is the expensive part of a gradient fragment and cannot be
  removed by a pipeline split; only the border code around it could be. That is
  worth it only for gradient quads with all border widths zero — a
  bordered/rounded gradient would still need the full helper — so the
  classification would have to split `QuadClass::Gradient` into borderless and
  bordered variants first, and `qcg` has not been measured on device yet.
- It would add a fifth quad pipeline and another `QuadKind`, for at most the
  border branch of the (usually small) gradient area. The P1 estimate for the
  whole remaining split is 3-6 ms on the theme page; the `BorderSolid` half is
  the one that covers the panel.
- Follow-up plan: add `QuadClass::GradientFlat` (non-solid background, all
  border widths zero) → `QuadKind::Gradient` → `fs_quad_gradient`, which is
  `fs_quad`'s clip + varying reconstruction + `gradient_color` + the
  `quad_shape_color` call already in place (no new shape code); validate it
  with the same naga tests and a Linux pixel-equivalence test, and only land it
  when `qcg` from `GPUI_FRAME_PROBE=repeat` justifies the extra pipeline.

### One instance bind group for the whole buffer (`src/wgpu_renderer.rs`)

`write_instance_binding` used to create a `wgpu::BindGroup` per primitive array
per frame (quads, shadows, underlines, mono/subpixel/poly sprites = 6, plus one
for the path batcher = 7), and the non-direct path mode created one more for
the path intermediate texture per path batch. `FillInstances` still does the
same writes; the groups are gone.

- The storage-path binding previously positioned the array with `offset`/`size`
  on the `BufferBinding`. Both transports now use **absolute instance
  indexing**: the bind group covers the whole buffer (`offset: 0`, `size:
  buffer.size()`) or the whole WebGL instance texture, which they already did
  on WebGL, and the draw's instance range starts at the allocation's first
  record (`first_instance = offset / stride`). That was already the WebGL
  mechanism (`draw(0..4, first_instance + start..first_instance + end)`,
  `draw(first_instance.., 0..1)` for the path rasterizer); the storage path
  now uses it too.
- `instance_slot(instance_offset, data_size, stride, alignment,
  uses_webgl_instance_data)` is the pure placement rule: the offset is rounded
  up to `lcm(alignment, stride)`, so it is both transport-aligned and a whole
  number of records (`first_instance * stride == offset`), and the reserved
  size is unchanged (at least 16 bytes; texel-rounded on WebGL). The extra
  padding is at most a few KB per frame (e.g. 1280 bytes for the quad array on
  a 256-byte storage alignment), against a 2 MiB initial buffer.
- `WgpuResources::instance_data_bind_group` is created lazily, once per
  instance-data allocation, and nulled by `grow_instance_data` like the old
  `empty_instance_bind_group` (which it replaces: empty arrays return it,
  `first_instance: 0`, and are never drawn). An allocation made before a
  mid-frame grow keeps its own `Arc`, so the earlier buffer stays alive exactly
  as before and the staged writes remain valid; later allocations use the new
  buffer and its new group.
- `path_intermediate_bind_group` caches the texture group over the path
  intermediate view next to the view; it is cleared when the intermediate is
  recreated (`ensure_intermediate_textures`) and on invalidate.
- `PathRasterizationVertex` keeps working: the rasterizer loads records by
  vertex id, and the vertex range already starts at `first_instance`.
- `PassState` benefit: binding 1 is now the same `Arc` for every draw, so it
  is set once per render pass instead of once per primitive kind.

Why not dynamic offsets (the plan written in §8 P1.5): in wgpu 30 a bind group
with `has_dynamic_offset` must set a binding size, and the size has to fit
after every offset that will be used (`offset + size <= buffer.size()`), so a
whole-buffer binding cannot be shifted by a dynamic offset; it would need a
fixed slot size and slot-packed allocations, which wastes more memory than the
stride/alignment padding above. Absolute indexing with `first_instance` costs
no memory and no per-frame group.

Correctness notes:

- wgpu checks `instance_data` allocations the same way as before: the binding
  size is at least 16 bytes (`instance_slot` reserves that much per
  allocation), the storage binding size is a multiple of 4, and it stays within
  `max_storage_buffer_binding_size` and `max_buffer_size`. The capacity grows
  in power-of-two steps (2 MiB initially, then doubled), but it is **not**
  necessarily a power of two once clamped: `grow_instance_data` clamps to
  `max_instance_data_size = min(max_buffer_size, max_storage_buffer_binding_size, 256 MiB)`,
  and device limits are not guaranteed to be rounded. Because the binding
  covers the whole buffer, its effective size is the buffer size, which
  wgpu-core rejects unless it is a multiple of `STORAGE_BINDING_SIZE_ALIGNMENT`
  (4) (`UnalignedEffectiveBufferBindingSizeForStorage`), so both the limit and
  the clamped capacity are rounded **down** to a multiple of 4
  (`storage_instance_buffer_limit` / `clamp_storage_instance_buffer_size`).
  Rounding down to 4 preserves the 16-byte minimum allocation whenever the
  limit allows one (any limit >= 16 still holds a slot). A limit below 4 is
  not realistic on real devices (device limits are far above 16 bytes), but it
  would clamp to 0: initialization would pass that 0 to
  `create_buffer(size: 0)` (`initial_capacity = min(2 MiB, max_buffer_size)`)
  before any grow happens, while `grow_instance_data` would report its
  explicit "above the maximum" error. The WebGL texture capacity is unchanged
  (a whole number of 16-byte texels). Pinned by
  `storage_instance_buffer_limit_rounds_down_to_binding_alignment`.
- The shader array stride must equal `std::mem::size_of::<T>()` for every
  record type, otherwise `offset / stride` would not be the shader's record
  index. This is now pinned by `shader_record_strides_match_rust_record_sizes`
  (naga `Layouter` over the storage and subpixel shader modules), and
  `instance_slots_are_stride_aligned_and_disjoint` checks the placement rule
  (stride multiple, exact first index, no overlap, texel alignment on WebGL,
  16-byte minimum).
- The WebGL texture path is unchanged in behaviour (it already bound the whole
  texture and indexed absolutely).

### Validation

- `cargo test --features test-support` from `vendor/gpui-pre-wgpu` (temporary
  empty `[workspace]` appended to its `Cargo.toml` for the run, then restored):
  **67 passed, 0 failed** (was 62). New tests:
  `prepare_quads_routes_solid_borders_to_the_bordered_pipeline`,
  `border_solid_bands_keep_their_original_geometry`,
  `shader_record_strides_match_rust_record_sizes`,
  `instance_slots_are_stride_aligned_and_disjoint`,
  `storage_instance_buffer_limit_rounds_down_to_binding_alignment`; the existing
  naga validation tests compile `vs_quad_bordered`/`fs_quad_bordered` in the
  WebGL, storage and subpixel shader variants. The new test is the clamp helper
  check for the storage binding size alignment (run from a temporary copy of the
  crate with an empty `[workspace]` appended to its `Cargo.toml`, so the repo
  manifests stay untouched).
- `rustfmt --edition 2024` on `src/wgpu_renderer.rs`: clean; no compiler
  warnings.
- Not run here: no app, Android or Gradle build and no device measurement. The
  headless pixel-equivalence tests are `cfg(target_os = "linux")` and were not
  executed on this Windows host; a Linux run should still do the follow-up from
  the section above plus the bordered case: render a scene of bordered solid
  quads (solid, dashed, rounded, mixed border widths, a translucent border
  colour, alpha 1.0 and 0.5 backgrounds) and assert it is byte-identical to the
  same scene forced to `QuadKind::General`. On device, `GPUI_FRAME_PROBE=repeat`
  before/after on the theme page should show `qcb` moving to the bordered
  pipeline with `probe_gpu` following; the bind-group removal is a
  driver/allocation cost that `render=` and CPU profiles would show, not
  `probe_gpu`.
