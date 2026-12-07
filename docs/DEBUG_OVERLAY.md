# Debug overlay (dev builds only)

The client can draw the renderer's frame metrics on screen, so a device without
a usable logcat can still be profiled. It is a debug aid, not a user feature.

## What it shows

The panel is pinned to the top-left over the UI and is read-only: it has no
pointer handlers, no focus handle and does not take part in layout.

- The latest `gpui-wgpu` frame summary, parsed into `label value` cells
  (`frames`, `fps`, `interval`, `acquire`, `render`, `present`, `other`,
  `max_interval`, `probe_drain`, `probe_gpu`, `probe_present`, plus the
  `>8ms` / `>2ms` counters).
- The `probe_scene` breakdown: quads, rasterized quads, opaque / blended /
  complex quads, shadows, paths and vertices, and sprite coverage. This says
  what the frame spends pixels on.
- The last four `probe quad` lines (`WxH@x,y alpha`).
- The adapter line (`Mali-G57 MC2 (Vulkan), path_sample_count=1, …`). The
  present-mode and surface records are not repeated; they are startup noise.

Numbers are kept verbatim (including the `ms` precision and `-1.00` for "no
probe this window") because they are compared between builds.

## Cost

The panel is a large translucent sheet over the UI, so it is never free. On the
test device (1080x2292, Mali-G57 MC2) the first version covered 1056x1578 device
pixels and added ~5 ms of GPU time per frame: the theme page fell from ~100 fps
to ~64. It also had a 1 px border and a 4 px radius, which put the quad on the
renderer's general SDF shader — the expensive part, not the blending.

The panel therefore stays a plain fill (no border, no radius) and shows only
what fits in roughly 60% of the screen height. Reading the numbers costs around
1 ms; if a screen looks slower with the overlay on, compare `probe_gpu` with it
off before blaming the app.

## Turning it on

Build with the `debug-overlay` feature, then open the left drawer. A `Debug`
section sits at the bottom, below the settings shortcuts:

- `Overlay` toggles the panel (`On` / `Off`).
- `Clear lines` empties the captured ring buffer.

The ring buffer keeps 32 `gpui-wgpu` log lines. The renderer emits a summary
every ~2 s; the panel repaints on the client's refresh poll, which now fires
only when the net state changed (an idle client no longer repaints every
500 ms, so the overlay updates on demand and on the 2 s log lines).

```sh
cargo run --features client,desktop,debug-overlay --bin client-desktop
```

On Android the workflow builds branch refs with `mobile,client,debug-overlay`;
the feature is never enabled for a `v*` tag, so tagged releases carry neither
the drawer section nor the capture logger.
