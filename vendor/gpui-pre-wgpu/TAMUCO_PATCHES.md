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
probe_present=…ms` line. The renderer creation log also includes the surface
size, format, present mode and alpha mode. This distinguishes a CPU-bound frame,
a vsync wait and a throttled swapchain without a profiler.

`present`/`acquire` can block for two very different reasons: the GPU has not
finished the queued frames, or the compositor has no free buffer. To tell them
apart, once per summary window the renderer first drains the queue
(`poll(Wait)` with no index, logged as `probe_drain` — on its own that is how
deep the swapchain queue was), then draws one frame, waits for its
`SubmissionIndex` and logs that wait as `probe_gpu`. Because the queue was
drained, `probe_gpu` is one frame of GPU work; without the drain a deep queue
makes a 2 ms frame look like 140 ms of shader time. `probe_gpu=-1.00` means the
window did not get a probe sample.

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
