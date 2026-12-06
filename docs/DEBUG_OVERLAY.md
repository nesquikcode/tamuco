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
- The last six `probe quad` lines (`WxH@x,y alpha`).
- The adapter line and the chosen present mode.

Numbers are kept verbatim (including the `ms` precision and `-1.00` for "no
probe this window") because they are compared between builds.

## Turning it on

Build with the `debug-overlay` feature, then open the left drawer. A `Debug`
section sits at the bottom, below the settings shortcuts:

- `Overlay` toggles the panel (`On` / `Off`).
- `Clear lines` empties the captured ring buffer.

The ring buffer keeps 32 `gpui-wgpu` log lines. The renderer emits a summary
every ~2 s; the panel repaints on the client's existing 500 ms refresh timer.

```sh
cargo run --features client,desktop,debug-overlay --bin client-desktop
```

On Android the workflow builds branch refs with `mobile,client,debug-overlay`;
the feature is never enabled for a `v*` tag, so tagged releases carry neither
the drawer section nor the capture logger.
