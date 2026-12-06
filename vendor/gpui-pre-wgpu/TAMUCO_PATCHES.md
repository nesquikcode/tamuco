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
it logs one `gpui-wgpu frames=… fps=… acquire=…ms render=…ms present=…ms
other=…ms interval=…ms max_interval=…ms probe_drain=…ms probe_gpu=…ms
probe_present=…ms probe_scene=…` line. The renderer creation log also includes the
surface size, format, present mode and alpha mode. This distinguishes a CPU-bound
frame, a vsync wait and a throttled swapchain without a profiler.

`present`/`acquire` can block for two very different reasons: the GPU has not
finished the queued frames, or the compositor has no free buffer. To tell them
apart, once per summary window the renderer first drains the queue
(`poll(Wait)` with no index, logged as `probe_drain` — on its own that is how
deep the swapchain queue was), then draws one frame, waits for its
`SubmissionIndex` and logs that wait as `probe_gpu`. Because the queue was
drained, `probe_gpu` is one frame of GPU work; without the drain a deep queue
makes a 2 ms frame look like 140 ms of shader time. `probe_gpu=-1.00` means the
window did not get a probe sample.

`probe_scene` describes the same probed frame as `kind<count>/<M>M` pairs
(`q` quads, `s` shadows grown by `3 × blur_radius`, `p` paths plus their vertex
count, `m`/`u`/`c` monochrome/subpixel/polychrome sprites), where `M` is million
device pixels and a 1080x2292 screen is 2.5M. Without it a slow `probe_gpu` can
only be attributed by rebuilding with one feature removed; with it, a
full-window scrim, a blurred shadow and an icon pass are distinguishable in one
log line. Example: `probe_gpu=34.9ms probe_scene=q61/12.4M,s3/9.6M,p8/0.4M/392v,m214/0.6M,u0/0.0M,c0/0.0M`
means the frame touched about nine full screens of quads alone.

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

## `GPUI_SKIP`: leave a primitive kind out of the frame

`GPUI_SKIP=quads,shadows,paths,sprites` (any subset) drops those batches from
the main pass. With `probe_scene`/`probe_gpu` it turns "the frame costs 35 ms"
into "the frame costs 35 ms because of shadows" from one launch per kind instead
of a rebuild per hypothesis. The creation log prints `skip=…`, and
`probe_scene` still describes the composed scene rather than the drawn subset.
Skipped kinds are simply missing from the picture; this is diagnostic only.

A release APK cannot be given an environment variable, so on Android the same
comma-separated list is read from a file at launch:

```
adb push skip.txt /sdcard/Android/data/dev.tamuco.client/files/gpui_skip
```

`/data/local/tmp/tamuco_skip` is tried as a second location. Delete the file to
get the normal renderer back.
