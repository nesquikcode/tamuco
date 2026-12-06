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
- the wall-clock gap between consecutive draws (`interval`, with the max).

Every two seconds (always on Android, or with `GPUI_FRAME_STATS=1` elsewhere)
it logs one `gpui-wgpu frames=… fps=… acquire=…ms render=…ms present=…ms
interval=…ms max_interval=…ms probe_gpu=…ms probe_present=…ms` line. The
renderer creation log also includes the surface size, format, present mode and
alpha mode. This distinguishes a CPU-bound frame, a vsync wait and a throttled
swapchain without a profiler.

`present` can block for two very different reasons: the GPU has not finished
the submitted frame, or the compositor has no free buffer. To tell them apart,
once per summary window the renderer waits for that frame's `SubmissionIndex`
(`Device::poll` with a 250 ms cap) *before* presenting. The resulting
`probe_gpu` is the real GPU cost of the scene, and `probe_present` is what the
same frame then spent in present. `probe_gpu=-1.00` means the window did not
get a probe sample.

## Android presents with FIFO

`gpui-mobile` asks for `PresentMode::Mailbox`. On the Mali-G57 of a realme 8i
that makes `vkQueuePresentKHR` block for 20–27 ms per animated frame while the
CPU encode costs ~1.5 ms, which serialises the tick with the swapchain and
leaves the UI at ~27 fps. The renderer therefore configures
`PresentMode::Fifo` on Android: FIFO is mandated by the spec, is vsync-aligned
and keeps a steady cadence.

Measured after the switch (`present` fell to ~1 ms, UI still ~28 fps):
`acquire=14-24ms render=1.1ms present=1.0ms interval=35ms`. The stall had moved
from `present` to `get_current_texture`, which waits both for the image's
previous submission and for a free swapchain image. With `latency = 2` wgpu asks
for only three images, so the image acquired right after a vsync was still owned
by the compositor and `acquire` waited one full display interval. Together with
the pacer's own `AChoreographer` wait that is *two* waits per frame: 2 × 16.7 ms
= 33 ms, matching the observed 35 ms and the ~28 fps. The renderer now asks for
`desired_maximum_frame_latency = 3` (four images) on Android so a spare buffer
is always free and only the pacer gates the frame.

The creation log also reports `transparent=` and `latency=`, so a translucent
window (which forces SurfaceFlinger into GPU composition) is visible in the
same line as the surface format.

This instrumentation is diagnostic and can be deleted once Android frame pacing
is settled.
