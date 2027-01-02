// Modified for gpui-pre (snapshot of zed@d2a4fb6): adapt device queues and sRGB detection to wgpu 30.0.1.
use crate::{CompositorGpuHint, DeviceErrorState, WgpuAtlas, WgpuContext};
use anyhow::{Context as _, Result};
use bytemuck::{Pod, Zeroable};
use collections::FxHashMap;
use gpui::{
    AtlasTextureId, Background, Bounds, Corners, DevicePixels, GpuSpecs, Hsla, Path, Point,
    PrimitiveBatch, Quad, Rgba, ScaledPixels, Scene, Size, get_gamma_correction_ratios,
};
use log::warn;
#[cfg(not(target_family = "wasm"))]
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_INSTANCE_BUFFER_SIZE: u64 = 256 * 1024 * 1024;

const INSTANCE_TEXTURE_TEXEL_SIZE: u64 = 16;

/// wgpu's `STORAGE_BINDING_SIZE_ALIGNMENT`: the effective size of a storage
/// buffer binding has to be a multiple of this, or `create_bind_group` fails
/// with `UnalignedEffectiveBufferBindingSizeForStorage`.
const STORAGE_BINDING_SIZE_ALIGNMENT: u64 = 4;

/// Shader variant for backends with storage buffer support: the shared shader
/// logic plus the storage-buffer instance transport.
const STORAGE_BUFFER_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
);

/// Shader variant for WebGL2, which has no storage buffers: the shared shader
/// logic plus the texture-based instance transport.
const WEBGL_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_webgl.wgsl"),
);

/// Subpixel text rendering requires dual-source blending, which WebGL2 lacks, so
/// this variant only ever runs with the storage-buffer transport. The `enable`
/// directive must precede all declarations.
const SUBPIXEL_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
    include_str!("shaders_subpixel.wgsl"),
);

fn least_common_multiple(left: u64, right: u64) -> u64 {
    let mut first = left;
    let mut second = right;
    while second != 0 {
        let remainder = first % second;
        first = second;
        second = remainder;
    }
    left / first * right
}

/// Rounds a storage instance data buffer size down to a multiple of
/// [`STORAGE_BINDING_SIZE_ALIGNMENT`].
///
/// The instance data binding covers the whole storage buffer, so its effective
/// binding size is the buffer size. Device limits (`max_buffer_size`,
/// `max_storage_buffer_binding_size`) are not guaranteed to be rounded, so a
/// capacity clamped to such a limit could keep a remainder that wgpu rejects on
/// bind. Rounding down keeps the capacity inside the limit. Because
/// `instance_slot` reserves at least 16 bytes per allocation, any limit large
/// enough for one allocation (>= 16) still holds one after rounding to 4.
/// Limits below 4 do not occur on real devices (device limits are far above
/// the 16-byte allocation minimum), but if one did the clamp would yield 0:
/// initialization would pass that 0 to `create_buffer(size: 0)`
/// (`initial_capacity = min(2 MiB, max_buffer_size)`) before any grow, and
/// `grow_instance_data` would report its explicit "above the maximum" error.
fn clamp_storage_instance_buffer_size(size: u64) -> u64 {
    size - size % STORAGE_BINDING_SIZE_ALIGNMENT
}

/// Byte ceiling of the storage instance data buffer for a device: the smaller
/// of the two buffer limits and [`MAX_INSTANCE_BUFFER_SIZE`], rounded down to a
/// size the whole-buffer binding accepts (see
/// [`clamp_storage_instance_buffer_size`]).
fn storage_instance_buffer_limit(
    max_buffer_size: u64,
    max_storage_buffer_binding_size: u64,
) -> u64 {
    clamp_storage_instance_buffer_size(
        max_buffer_size
            .min(max_storage_buffer_binding_size)
            .min(MAX_INSTANCE_BUFFER_SIZE),
    )
}

/// Placement of one primitive array inside the frame's instance data:
/// `(byte offset, reserved bytes)`.
///
/// The offset is a whole multiple of the record stride as well as of the
/// transport alignment, so `offset / stride` is the absolute index of the
/// array's first record and the draw can name its records with
/// `first_instance` against the single buffer-wide bind group. It is also a
/// texel multiple on the WebGL path, and the reserved size ends on a texel
/// boundary there so the zero padding of a final partial texel cannot overlap
/// the next allocation. Both transports reserve at least 16 bytes, because wgpu
/// rejects a zero-sized binding.
fn instance_slot(
    instance_offset: u64,
    data_size: u64,
    stride: u64,
    alignment: u64,
    uses_webgl_instance_data: bool,
) -> (u64, u64) {
    let size = data_size.max(16);
    let alignment = least_common_multiple(alignment.max(1), stride.max(1));
    let allocation_size = if uses_webgl_instance_data {
        size.next_multiple_of(INSTANCE_TEXTURE_TEXEL_SIZE)
    } else {
        size
    };
    (instance_offset.next_multiple_of(alignment), allocation_size)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalParams {
    viewport_size: [f32; 2],
    premultiplied_alpha: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PodBounds {
    origin: [f32; 2],
    size: [f32; 2],
}

impl From<Bounds<ScaledPixels>> for PodBounds {
    fn from(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            origin: [bounds.origin.x.0, bounds.origin.y.0],
            size: [bounds.size.width.0, bounds.size.height.0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SurfaceParams {
    bounds: PodBounds,
    content_mask: PodBounds,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GammaParams {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    _pad: u32,
}

#[derive(Clone, Debug)]
#[repr(C)]
struct PathSprite {
    bounds: Bounds<ScaledPixels>,
}

#[derive(Clone, Debug)]
#[repr(C)]
struct PathRasterizationVertex {
    xy_position: Point<ScaledPixels>,
    st_position: Point<f32>,
    color: Background,
    bounds: Bounds<ScaledPixels>,
}

pub struct WgpuSurfaceConfig {
    pub size: Size<DevicePixels>,
    pub transparent: bool,
    /// Preferred presentation mode. When `Some`, the renderer will use this
    /// mode if supported by the surface, falling back to `Fifo`.
    /// When `None`, defaults to `Fifo` (VSync).
    ///
    /// Mobile platforms may prefer `Mailbox` (triple-buffering) to avoid
    /// blocking in `get_current_texture()` during lifecycle transitions.
    pub preferred_present_mode: Option<wgpu::PresentMode>,
}

struct WgpuPipelines {
    quads: wgpu::RenderPipeline,
    /// Tamuco: plain opaque quads, drawn without blending and without reading
    /// the instance record per pixel.
    quads_solid: wgpu::RenderPipeline,
    /// Tamuco: plain translucent quads, the same cheap shader with blending.
    quads_solid_blend: wgpu::RenderPipeline,
    /// Tamuco: rounded, borderless, solid-colour quads, drawn by a shader that
    /// has no background switch or border reconstruction.
    quads_rounded: wgpu::RenderPipeline,
    /// Tamuco: bordered quads with a solid background, drawn by a shader that
    /// skips the background switch and shares the general border path.
    quads_bordered: wgpu::RenderPipeline,
    shadows: wgpu::RenderPipeline,
    path_rasterization: wgpu::RenderPipeline,
    paths: wgpu::RenderPipeline,
    underlines: wgpu::RenderPipeline,
    mono_sprites: wgpu::RenderPipeline,
    subpixel_sprites: Option<wgpu::RenderPipeline>,
    poly_sprites: wgpu::RenderPipeline,
    #[allow(dead_code)]
    surfaces: wgpu::RenderPipeline,
}

/// One frame allocation of instance data, ready to bind.
struct InstanceBinding {
    bind_group: Arc<wgpu::BindGroup>,
    /// Index of the allocation's first record within the bound data
    /// (`offset / stride`). Both transports bind the whole instance storage
    /// buffer or the whole WebGL instance texture and the shaders index that
    /// array absolutely, so every draw must offset its instance (or vertex)
    /// range by this value.
    first_instance: u32,
}

/// Pipeline and bind groups already bound to the current render pass, so a
/// run of draws that share them does not repeat `set_pipeline` and
/// `set_bind_group`.
///
/// The state owns a strong reference to every bind group it remembers, so a
/// cached address can never be reused by a bind group created later in the
/// same pass: a transient group (a path batch's vertex binding, the path
/// intermediate texture view) stays alive until it is replaced or the pass
/// state is dropped, even after the draw helper's local `Arc` is gone. The
/// pass state is reset whenever a new pass begins. Pipelines are owned by
/// `WgpuResources` for the whole lifetime of the renderer, so a pipeline
/// pointer stays valid for the pass.
#[derive(Default)]
struct PassState {
    pipeline: Option<*const wgpu::RenderPipeline>,
    bind_groups: [Option<Arc<wgpu::BindGroup>>; 3],
}

impl PassState {
    fn set_pipeline(&mut self, pass: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline) {
        let pointer = pipeline as *const wgpu::RenderPipeline;
        if self.pipeline != Some(pointer) {
            pass.set_pipeline(pipeline);
            self.pipeline = Some(pointer);
        }
    }

    fn set_bind_group(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        index: u32,
        bind_group: &Arc<wgpu::BindGroup>,
    ) {
        let slot = &mut self.bind_groups[index as usize];
        let already_bound = slot
            .as_ref()
            .is_some_and(|bound| Arc::ptr_eq(bound, bind_group));
        if !already_bound {
            pass.set_bind_group(index, bind_group.as_ref(), &[]);
            *slot = Some(Arc::clone(bind_group));
        }
    }
}

struct InstanceBindings {
    quads: InstanceBinding,
    /// The colour the render pass should clear to instead of drawing the
    /// bottom-most full-target fill (see [`root_fill`]); `None` keeps the
    /// caller's clear.
    clear: Option<wgpu::Color>,
    /// Per quad of `scene.quads`, in the same order, so the draw loop can split
    /// the batch into runs that a cheaper pipeline can handle.
    quad_kinds: Vec<QuadKind>,
    /// Per quad of `scene.quads`, in the same order: its content mask as a
    /// rectangle, which becomes the scissor of the run it belongs to.
    quad_masks: Vec<Bounds<ScaledPixels>>,
    /// For each quad of `scene.quads`, the instances it expanded into. A flat
    /// quad cut around a later opaque cover is more than one instance, and a
    /// quad that cannot reach the target is none.
    quad_ranges: Vec<Range<u32>>,
    shadows: InstanceBinding,
    underlines: InstanceBinding,
    monochrome_sprites: InstanceBinding,
    subpixel_sprites: InstanceBinding,
    polychrome_sprites: InstanceBinding,
    /// Per sprite of the matching scene array, in the same order: its content
    /// mask as a rectangle, which becomes the scissor of the run it belongs to.
    /// A sprite paint is clipped by its scroll view or its pane, but the sprite
    /// batches used to rasterize their full bounds and discard the rest in the
    /// fragment stage, so every scrolled-out photo was sampled and thrown away.
    monochrome_masks: Vec<Bounds<ScaledPixels>>,
    subpixel_masks: Vec<Bounds<ScaledPixels>>,
    polychrome_masks: Vec<Bounds<ScaledPixels>>,
}

struct WgpuBindGroupLayouts {
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    surfaces: wgpu::BindGroupLayout,
}

/// Shared GPU context reference, used to coordinate device recovery across multiple windows.
pub type GpuContext = Rc<RefCell<Option<WgpuContext>>>;

enum InstanceData {
    Storage(wgpu::Buffer),
    // WebGL2 has no storage buffers. A uint texture keeps the records available to both shader
    // stages while preserving integer and floating-point bit patterns exactly.
    Texture {
        texture: wgpu::Texture,
        view: wgpu::TextureView,
        width: u32,
        height: u32,
    },
}

/// GPU resources that must be dropped together during device recovery.
struct WgpuResources {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pipelines: WgpuPipelines,
    bind_group_layouts: WgpuBindGroupLayouts,
    atlas_sampler: wgpu::Sampler,
    atlas_texture_bind_groups: FxHashMap<AtlasTextureId, CachedTextureBindGroup>,
    globals_buffer: wgpu::Buffer,
    globals_bind_group: Arc<wgpu::BindGroup>,
    path_globals_bind_group: Arc<wgpu::BindGroup>,
    instance_data: InstanceData,
    /// The one binding over the whole current `instance_data` allocation,
    /// created lazily and cleared when it grows, so it never keeps an old
    /// buffer or texture alive. Every frame allocation of every primitive kind
    /// is bound through it: the shaders index the instance array absolutely and
    /// a draw's `first_instance` positions its records inside it (see
    /// `write_instance_binding`), so no per-array, per-frame bind group is
    /// needed and empty primitive arrays reuse the same group.
    instance_data_bind_group: Option<Arc<wgpu::BindGroup>>,
    path_intermediate_texture: Option<wgpu::Texture>,
    path_intermediate_view: Option<wgpu::TextureView>,
    /// The texture group over `path_intermediate_view` and the atlas sampler,
    /// kept next to the view it binds: the view only changes when the target
    /// size changes, so a frame with canvases reuses one group instead of
    /// creating a new one per path batch.
    path_intermediate_bind_group: Option<Arc<wgpu::BindGroup>>,
    path_msaa_texture: Option<wgpu::Texture>,
    path_msaa_view: Option<wgpu::TextureView>,
}

struct CachedTextureBindGroup {
    texture_generation: u64,
    bind_group: Arc<wgpu::BindGroup>,
}

impl WgpuResources {
    fn invalidate_intermediate_textures(&mut self) {
        self.path_intermediate_texture = None;
        self.path_intermediate_view = None;
        self.path_intermediate_bind_group = None;
        self.path_msaa_texture = None;
        self.path_msaa_view = None;
    }
}

/// Per-frame scratch reused across frames, so a steady-state frame of quad
/// classification, polyline covering and instance metadata does not allocate.
/// Every vector is cleared before it is filled again; a vector that is handed to
/// [`InstanceBindings`] for the duration of the frame is returned here when the
/// frame is recorded.
#[derive(Default)]
struct FrameScratch {
    /// Output of [`prepare_quads`]: instance data, kinds and per-scene-quad
    /// instance ranges. `quads` stays here; `kinds` and `ranges` travel in
    /// `InstanceBindings` and come back through [`WgpuRendererCore::recycle`].
    prepared: PreparedQuads,
    /// The classified, mask-clipped working copies of the scene quads and their
    /// kinds.
    work_quads: Vec<Quad>,
    work_kinds: Vec<QuadKind>,
    cover_rects: Vec<Option<Bounds<ScaledPixels>>>,
    quad_covers_after: Vec<Option<Bounds<ScaledPixels>>>,
    sprite_cover_after: Vec<Option<Bounds<ScaledPixels>>>,
    /// `SpriteCover` list of the frame.
    covers: Vec<SpriteCover>,
    /// Per-instance content masks, in the same order as the instance data.
    quad_masks: Vec<Bounds<ScaledPixels>>,
    monochrome_masks: Vec<Bounds<ScaledPixels>>,
    subpixel_masks: Vec<Bounds<ScaledPixels>>,
    polychrome_masks: Vec<Bounds<ScaledPixels>>,
    /// Path rasterization vertices of the batch being drawn.
    path_vertices: Vec<PathRasterizationVertex>,
}

struct WgpuRendererCore {
    resources: WgpuResources,
    atlas: Arc<WgpuAtlas>,
    path_globals_offset: u64,
    gamma_offset: u64,
    instance_data_capacity: u64,
    max_instance_data_size: u64,
    instance_data_alignment: u64,
    uses_webgl_instance_data: bool,
    rendering_params: RenderingParameters,
    is_bgr: bool,
    dual_source_blending: bool,
    adapter_info: wgpu::AdapterInfo,
    target_format: wgpu::TextureFormat,
    max_texture_size: u32,
    /// Reused buffers for the per-frame quad/instance preparation.
    frame_scratch: FrameScratch,
    /// The globals and gamma uniforms last written to `globals_buffer`, compared
    /// byte for byte so an unchanged frame does not rewrite them.
    last_globals: Option<(GlobalParams, GammaParams)>,
}

/// GPU resources of a windowed renderer. A surface is only ever configured against the
/// device that owns `core`, so it cannot outlive it: there is no surface-only state.
enum RendererState {
    /// Frames can be drawn.
    Ready {
        surface: wgpu::Surface<'static>,
        core: WgpuRendererCore,
    },
    /// The native surface is gone (Android `TerminateWindow`, browser context loss) but
    /// the device, pipelines, and atlas remain so `replace_surface` can resume without
    /// re-uploading cached textures.
    Unconfigured { core: WgpuRendererCore },
    /// Released by `destroy`, or dropped for a device recovery that has not succeeded yet.
    Released,
}

/// Primitive counts and covered device pixels of one scene, logged next to the
/// GPU probe.
///
/// `probe_gpu` says a frame cost 30 ms but not why. Covered area per kind
/// answers it without a rebuild per hypothesis: a full-window translucent
/// quad, a stack of blurred shadows and a path pass all show up as pixels,
/// while instance counts stay small. `M` is million device pixels, so a
/// 1080x2292 screen is 2.5M.
#[derive(Default)]
struct SceneSummary {
    quads: (u32, f64),
    /// Pixels the quad batch rasterizes without a scissor: `bounds` clipped to
    /// the target but not to the content mask. The gap to `quads.1` is the area
    /// the mask discards, which `set_scissor_rect` can now stop shading.
    raster_quads: f64,
    /// `quads` split by what the fragment stage has to do for them: plain
    /// opaque, plain translucent (blended), and everything else. The areas add
    /// up to `quads.1`, so a large `b` next to a large `probe_gpu` names the
    /// scrim instead of leaving it as an unexplained share of the total.
    plain_quads: (u32, f64),
    translucent_quads: (u32, f64),
    complex_quads: (u32, f64),
    /// `complex_quads` split by the branch that makes them complex: rounded
    /// solids, bordered quads and gradient/pattern fills. Each area adds up to
    /// `complex_quads.1`, so the deferred `fs_quad` specialization can be
    /// judged by which branch actually covers pixels.
    rounded_quads: (u32, f64),
    bordered_quads: (u32, f64),
    gradient_quads: (u32, f64),
    shadows: (u32, f64),
    /// Count, covered pixels, vertex count of every path together.
    paths: (u32, f64, u32),
    mono_sprites: (u32, f64),
    subpixel_sprites: (u32, f64),
    polychrome_sprites: (u32, f64),
    /// Opaque image sprites and the area of their interiors: the fill under
    /// those pixels can be skipped, because the sprite replaces them. Logged as
    /// `sq` next to `c`, which is the whole footprint of the images.
    sprite_covers: (u32, f64),
    /// Target pixels the render pass clears instead of drawing the bottom-most
    /// full-window fill. `qf0/-0.0M` means the frame had no such fill and the
    /// quad was drawn as usual.
    clear_fill: f64,
    /// The biggest quads by *visible* area, so the pixels in `quads.1` have
    /// names instead of being a sum.
    largest_quads: Vec<QuadSummary>,
}

/// One of the largest quads of the probed frame.
struct QuadSummary {
    width: f32,
    height: f32,
    x: f32,
    y: f32,
    /// Solid alpha, or -1 for a gradient.
    alpha: f32,
}

impl SceneSummary {
    fn of(
        scene: &Scene,
        target: Size<DevicePixels>,
        atlas: &WgpuAtlas,
        clear_replaces_root_fill: bool,
    ) -> Self {
        fn visible(bounds: &Bounds<ScaledPixels>, mask: &Bounds<ScaledPixels>) -> f64 {
            let clipped = bounds.intersect(mask);
            (clipped.size.width.0 as f64).max(0.0) * (clipped.size.height.0 as f64).max(0.0)
        }

        let (target_width, target_height) = (target.width.0 as f32, target.height.0 as f32);
        let on_target = |bounds: &Bounds<ScaledPixels>| {
            let left = bounds.origin.x.0.max(0.0);
            let top = bounds.origin.y.0.max(0.0);
            let right = (bounds.origin.x.0 + bounds.size.width.0).min(target_width);
            let bottom = (bounds.origin.y.0 + bounds.size.height.0).min(target_height);
            ((right - left).max(0.0) as f64) * ((bottom - top).max(0.0) as f64)
        };

        let mut summary = Self::default();
        for quad in &scene.quads {
            let area = visible(&quad.bounds, &quad.content_mask.bounds);
            summary.quads = (summary.quads.0 + 1, summary.quads.1 + area);
            summary.raster_quads += on_target(&quad.bounds);
            let class = quad_class(quad);
            let counter = match class {
                QuadClass::Plain => &mut summary.plain_quads,
                QuadClass::Translucent => &mut summary.translucent_quads,
                QuadClass::Rounded => &mut summary.rounded_quads,
                QuadClass::Bordered => &mut summary.bordered_quads,
                QuadClass::Gradient => &mut summary.gradient_quads,
            };
            *counter = (counter.0 + 1, counter.1 + area);
            if class.is_complex() {
                summary.complex_quads.0 += 1;
                summary.complex_quads.1 += area;
            }
            summary.largest_quads.push(QuadSummary {
                width: quad.bounds.size.width.0,
                height: quad.bounds.size.height.0,
                x: quad.bounds.origin.x.0,
                y: quad.bounds.origin.y.0,
                alpha: quad.background.as_solid().map_or(-1.0, |solid| solid.a),
            });
        }
        summary
            .largest_quads
            .sort_by(|a, b| (b.width * b.height).total_cmp(&(a.width * a.height)));
        summary.largest_quads.truncate(6);

        for shadow in &scene.shadows {
            // The shadow shader grows the quad by `3 * blur_radius` per side.
            let margin = 3.0 * shadow.blur_radius.0 as f64;
            let width = (shadow.bounds.size.width.0 as f64).max(0.0) + 2.0 * margin;
            let height = (shadow.bounds.size.height.0 as f64).max(0.0) + 2.0 * margin;
            summary.shadows = (summary.shadows.0 + 1, summary.shadows.1 + width * height);
        }
        for path in &scene.paths {
            summary.paths = (
                summary.paths.0 + 1,
                summary.paths.1 + visible(&path.bounds, &path.content_mask.bounds),
                summary.paths.2 + path.vertices.len() as u32,
            );
        }
        for sprite in &scene.monochrome_sprites {
            summary.mono_sprites = (
                summary.mono_sprites.0 + 1,
                summary.mono_sprites.1 + visible(&sprite.bounds, &sprite.content_mask.bounds),
            );
        }
        for sprite in &scene.subpixel_sprites {
            summary.subpixel_sprites = (
                summary.subpixel_sprites.0 + 1,
                summary.subpixel_sprites.1 + visible(&sprite.bounds, &sprite.content_mask.bounds),
            );
        }
        for sprite in &scene.polychrome_sprites {
            summary.polychrome_sprites = (
                summary.polychrome_sprites.0 + 1,
                summary.polychrome_sprites.1 + visible(&sprite.bounds, &sprite.content_mask.bounds),
            );
        }
        let mut covers = Vec::new();
        sprite_covers(scene, atlas, &mut covers);
        summary.sprite_covers = (
            covers.len() as u32,
            covers.iter().map(|cover| on_target(&cover.rect)).sum(),
        );
        summary.clear_fill = if clear_replaces_root_fill {
            target_width as f64 * target_height as f64
        } else {
            0.0
        };
        summary
    }
}

impl std::fmt::Display for SceneSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn mpx(pixels: f64) -> f64 {
            pixels / 1_000_000.0
        }

        write!(
            f,
            "q{}/{:.1}M,qx{:.1}M,qo{}/{:.1}M,qb{}/{:.1}M,qc{}/{:.1}M,qcr{}/{:.1}M,qcb{}/{:.1}M,qcg{}/{:.1}M,s{}/{:.1}M,p{}/{:.1}M/{}v,m{}/{:.1}M,u{}/{:.1}M,c{}/{:.1}M,sq{}/{:.1}M,qf{}/{:.1}M",
            self.quads.0,
            mpx(self.quads.1),
            mpx(self.raster_quads),
            self.plain_quads.0,
            mpx(self.plain_quads.1),
            self.translucent_quads.0,
            mpx(self.translucent_quads.1),
            self.complex_quads.0,
            mpx(self.complex_quads.1),
            self.rounded_quads.0,
            mpx(self.rounded_quads.1),
            self.bordered_quads.0,
            mpx(self.bordered_quads.1),
            self.gradient_quads.0,
            mpx(self.gradient_quads.1),
            self.shadows.0,
            mpx(self.shadows.1),
            self.paths.0,
            mpx(self.paths.1),
            self.paths.2,
            self.mono_sprites.0,
            mpx(self.mono_sprites.1),
            self.subpixel_sprites.0,
            mpx(self.subpixel_sprites.1),
            self.polychrome_sprites.0,
            mpx(self.polychrome_sprites.1),
            self.sprite_covers.0,
            mpx(self.sprite_covers.1),
            u32::from(self.clear_fill > 0.0),
            mpx(self.clear_fill),
        )
    }
}

/// Rolling frame timing, logged as a two-second summary.
///
/// Tells apart a CPU-bound frame (`render` high), a swapchain/vsync wait
/// (`acquire` high, which is expected at vsync) and a throttled present
/// (`present` high). `interval` is the gap between consecutive draws.
#[derive(Default)]
struct FrameStats {
    last_draw: Option<Instant>,
    window_start: Option<Instant>,
    frames: u32,
    acquire: Duration,
    render: Duration,
    present: Duration,
    /// Time from the previous frame's `present` to this frame's acquire,
    /// i.e. everything the host spent between two draws (event-loop pacing,
    /// layout and prepaint).
    other: Duration,
    interval: Duration,
    max_interval: Duration,
    /// Once per window: time the queue needed to drain the frames still in
    /// flight before the probed one was submitted. On its own it is the queue
    /// depth; paired with `probe_gpu` it tells the depth apart from the cost
    /// of one frame.
    probe_drain: Option<Duration>,
    /// Once per window: how long the GPU took to finish the probed frame,
    /// measured after draining, so this is one frame of GPU time rather than
    /// the backlog of a deep queue.
    probe_gpu: Option<Duration>,
    /// `present` duration of the same probed frame.
    probe_present: Option<Duration>,
    /// Composition of the same probed frame, so `probe_gpu` has a cause.
    probe_scene: Option<SceneSummary>,
    /// Frames since the last probe in `GPUI_FRAME_PROBE=repeat` mode.
    frames_since_probe: u32,
    /// Frames of this window whose `acquire` exceeded 8 ms, and whose
    /// `present` exceeded 2 ms. A mean of 20 ms can come from every frame
    /// waiting or from one frame waiting a very long time; these counters
    /// tell the two apart.
    slow_acquire: u32,
    slow_present: u32,
}

/// Frames between probes in `GPUI_FRAME_PROBE=repeat` mode. The probe waits
/// for the GPU, so a probe every frame would measure its own wait.
const PROBE_REPEAT_FRAMES: u32 = 30;

/// Parses a `GPUI_FRAME_PROBE` value into a probe period in frames.
///
/// Probing is disabled unless explicitly enabled with `once`, `repeat` or
/// `repeat:N`. `once` probes the first summary frame; `repeat` probes every
/// [`PROBE_REPEAT_FRAMES`] frames and `repeat:N` every
/// `N` frames, so a run collects a distribution of `probe_gpu` samples instead
/// of a single frame per launch.
fn probe_period_from(value: Option<&str>) -> u32 {
    let Some(value) = value else {
        return u32::MAX;
    };
    let value = value.trim();
    if value == "once" {
        return 0;
    };
    let Some(rest) = value.strip_prefix("repeat") else {
        return u32::MAX;
    };
    if rest.is_empty() {
        return PROBE_REPEAT_FRAMES;
    }
    let Some(frames) = rest
        .strip_prefix(':')
        .and_then(|value| value.trim().parse::<u32>().ok())
    else {
        return PROBE_REPEAT_FRAMES;
    };
    if frames == 0 {
        PROBE_REPEAT_FRAMES
    } else {
        frames
    }
}

/// The probe period read once from the environment.
fn probe_period() -> u32 {
    static PERIOD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(|| probe_period_from(std::env::var("GPUI_FRAME_PROBE").ok().as_deref()))
}

impl FrameStats {
    fn take_interval(&mut self, now: Instant) -> Option<Duration> {
        let interval = self
            .last_draw
            .map(|last| now.saturating_duration_since(last));
        self.last_draw = Some(now);
        interval
    }

    /// Whether this frame should wait for the GPU before presenting, so the
    /// summary can report the real GPU cost of the scene. The wait changes the
    /// timing of that one frame. Probing is opt-in via `GPUI_FRAME_PROBE`;
    /// `once` samples once, while `repeat` trades every `N` frames for samples.
    fn wants_probe(&mut self) -> bool {
        let period = probe_period();
        if period == u32::MAX {
            return false;
        }
        if !self
            .window_start
            .is_some_and(|start| start.elapsed() >= Duration::from_secs(2))
        {
            return false;
        }

        if period == 0 {
            return self.probe_gpu.is_none();
        }

        self.frames_since_probe += 1;
        if self.frames_since_probe < period {
            return false;
        }
        self.frames_since_probe = 0;
        true
    }

    fn record(
        &mut self,
        acquire: Duration,
        render: Duration,
        present: Duration,
        other: Duration,
        interval: Option<Duration>,
    ) {
        self.frames += 1;
        self.acquire += acquire;
        self.render += render;
        self.present += present;
        self.other += other;
        if let Some(interval) = interval {
            self.interval += interval;
            self.max_interval = self.max_interval.max(interval);
        }

        let window_start = *self.window_start.get_or_insert_with(Instant::now);
        let elapsed = window_start.elapsed();
        if elapsed < Duration::from_secs(2) {
            return;
        }

        let frames = self.frames.max(1) as f64;
        let per_frame_ms = |total: Duration| total.as_secs_f64() * 1000.0 / frames;
        let probe_drain = self
            .probe_drain
            .map_or(-1.0, |drain| drain.as_secs_f64() * 1000.0);
        let probe_gpu = self
            .probe_gpu
            .map_or(-1.0, |gpu| gpu.as_secs_f64() * 1000.0);
        let probe_present = self
            .probe_present
            .map_or(-1.0, |present| present.as_secs_f64() * 1000.0);
        let probe_scene = match &self.probe_scene {
            Some(summary) => summary.to_string(),
            None => "-".to_owned(),
        };
        // Android always logs; other platforms only on request, so a desktop
        // session does not flood its log while an animation runs.
        if cfg!(target_os = "android") || std::env::var_os("GPUI_FRAME_STATS").is_some() {
            log::info!(
                "gpui-wgpu frames={} fps={:.1} acquire={:.2}ms acquire>8ms={} render={:.2}ms present={:.2}ms present>2ms={} other={:.2}ms interval={:.2}ms max_interval={:.2}ms probe_drain={:.2}ms probe_gpu={:.2}ms probe_present={:.2}ms probe_scene={}",
                self.frames,
                self.frames as f64 / elapsed.as_secs_f64(),
                per_frame_ms(self.acquire),
                self.slow_acquire,
                per_frame_ms(self.render),
                per_frame_ms(self.present),
                self.slow_present,
                per_frame_ms(self.other),
                per_frame_ms(self.interval),
                self.max_interval.as_secs_f64() * 1000.0,
                probe_drain,
                probe_gpu,
                probe_present,
                probe_scene,
            );
            if let Some(summary) = &self.probe_scene {
                for quad in &summary.largest_quads {
                    log::info!(
                        "gpui-wgpu probe quad {:.0}x{:.0}@{:.0},{:.0} alpha={}",
                        quad.width,
                        quad.height,
                        quad.x,
                        quad.y,
                        if quad.alpha < 0.0 {
                            "gradient".to_owned()
                        } else {
                            format!("{:.2}", quad.alpha)
                        },
                    );
                }
            }
        }

        *self = FrameStats {
            last_draw: self.last_draw,
            ..Default::default()
        };
    }
}

pub struct WgpuRenderer {
    /// Shared GPU context for device recovery coordination (unused on WASM).
    #[allow(dead_code)]
    context: Option<GpuContext>,
    /// Compositor GPU hint for adapter selection (unused on WASM).
    #[allow(dead_code)]
    compositor_gpu: Option<CompositorGpuHint>,
    state: RendererState,
    surface_config: wgpu::SurfaceConfiguration,
    atlas: Arc<WgpuAtlas>,
    transparent_alpha_mode: wgpu::CompositeAlphaMode,
    opaque_alpha_mode: wgpu::CompositeAlphaMode,
    max_texture_size: u32,
    is_bgr: bool,
    failed_frame_count: u32,
    device_errors: Arc<DeviceErrorState>,
    observed_error_generation: u64,
    last_surface_error: Option<String>,
    needs_redraw: bool,
    frame_stats: FrameStats,
}

impl WgpuRenderer {
    fn core(&self) -> Option<&WgpuRendererCore> {
        match &self.state {
            RendererState::Ready { core, .. } | RendererState::Unconfigured { core } => Some(core),
            RendererState::Released => None,
        }
    }

    fn core_mut(&mut self) -> Option<&mut WgpuRendererCore> {
        match &mut self.state {
            RendererState::Ready { core, .. } | RendererState::Unconfigured { core } => Some(core),
            RendererState::Released => None,
        }
    }

    /// Creates a new WgpuRenderer from raw window handles.
    ///
    /// The `gpu_context` is a shared reference that coordinates GPU context across
    /// multiple windows. The first window to create a renderer will initialize the
    /// context; subsequent windows will share it.
    ///
    /// # Safety
    /// The caller must ensure that the window handle remains valid for the lifetime
    /// of the returned renderer.
    #[cfg(not(target_family = "wasm"))]
    pub fn new<W>(
        gpu_context: GpuContext,
        window: &W,
        config: WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<Self>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            // Fall back to the display handle already provided via InstanceDescriptor::display.
            raw_display_handle: None,
            raw_window_handle: window_handle.as_raw(),
        };

        // Use the existing context's instance if available, otherwise create a new one.
        // The surface must be created with the same instance that will be used for
        // adapter selection, otherwise wgpu will panic.
        let instance = gpu_context
            .borrow()
            .as_ref()
            .map(|ctx| ctx.instance.clone())
            .unwrap_or_else(|| WgpuContext::instance(Some(Box::new(window.clone()))));

        // Safety: The caller guarantees that the window handle is valid for the
        // lifetime of this renderer. In practice, the RawWindow struct is created
        // from the native window handles and the surface is dropped before the window.
        let surface = unsafe {
            instance
                .create_surface_unsafe(target)
                .map_err(|e| anyhow::anyhow!("Failed to create surface: {e}"))?
        };

        let mut ctx_ref = gpu_context.borrow_mut();
        let surface_configured = ctx_ref.is_none();
        let context = match ctx_ref.as_mut() {
            Some(context) => {
                context.check_compatible_with_surface(&surface)?;
                context
            }
            None => ctx_ref.insert(WgpuContext::new(
                instance,
                &surface,
                &config,
                compositor_gpu,
            )?),
        };

        let atlas = Arc::new(WgpuAtlas::from_context(context));

        Self::new_internal(
            Some(Rc::clone(&gpu_context)),
            context,
            surface,
            config,
            surface_configured,
            compositor_gpu,
            atlas,
        )
    }

    #[cfg(target_family = "wasm")]
    pub fn new_from_canvas(
        context: &WgpuContext,
        canvas: &web_sys::HtmlCanvasElement,
        config: WgpuSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let surface = context
            .instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .map_err(|e| anyhow::anyhow!("Failed to create surface: {e}"))?;
        Self::new_from_surface(context, surface, config)
    }

    #[cfg(target_family = "wasm")]
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new_from_surface(
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let atlas = Arc::new(WgpuAtlas::from_context(context));
        Self::new_internal(None, context, surface, config, false, None, atlas)
    }

    /// Returns the surface configuration for `config`, along with the transparent and
    /// opaque alpha modes that the surface supports.
    pub(crate) fn surface_configuration(
        surface: &wgpu::Surface<'_>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        config: &WgpuSurfaceConfig,
    ) -> anyhow::Result<(
        wgpu::SurfaceConfiguration,
        wgpu::CompositeAlphaMode,
        wgpu::CompositeAlphaMode,
    )> {
        let surface_caps = surface.get_capabilities(adapter);
        let preferred_formats = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ];
        let surface_format = preferred_formats
            .iter()
            .find(|f| surface_caps.formats.contains(f))
            .copied()
            .or_else(|| {
                surface_caps
                    .formats
                    .iter()
                    .find(|format| !format.is_srgb())
                    .copied()
            })
            .or_else(|| surface_caps.formats.first().copied())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Surface reports no supported texture formats for adapter {:?}",
                    adapter.get_info().name
                )
            })?;

        let pick_alpha_mode =
            |preferences: &[wgpu::CompositeAlphaMode]| -> anyhow::Result<wgpu::CompositeAlphaMode> {
                preferences
                    .iter()
                    .find(|p| surface_caps.alpha_modes.contains(p))
                    .copied()
                    .or_else(|| surface_caps.alpha_modes.first().copied())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Surface reports no supported alpha modes for adapter {:?}",
                            adapter.get_info().name
                        )
                    })
            };

        let transparent_alpha_mode = pick_alpha_mode(&[
            wgpu::CompositeAlphaMode::PreMultiplied,
            wgpu::CompositeAlphaMode::Inherit,
        ])?;

        let opaque_alpha_mode = pick_alpha_mode(&[
            wgpu::CompositeAlphaMode::Opaque,
            wgpu::CompositeAlphaMode::Inherit,
        ])?;

        let alpha_mode = if config.transparent {
            transparent_alpha_mode
        } else {
            opaque_alpha_mode
        };

        let max_texture_size = device.limits().max_texture_dimension_2d;

        let requested_width = config.size.width.0 as u32;
        let requested_height = config.size.height.0 as u32;
        let clamped_width = requested_width.min(max_texture_size);
        let clamped_height = requested_height.min(max_texture_size);

        if clamped_width != requested_width || clamped_height != requested_height {
            warn!(
                "Requested surface size ({}, {}) exceeds maximum texture dimension {}. \
                 Clamping to ({}, {}). Window content may not fill the entire window.",
                requested_width, requested_height, max_texture_size, clamped_width, clamped_height
            );
        }

        // Android: the platform lobby asks for `Mailbox`, but on Mali the
        // present call then blocks until the compositor releases a buffer,
        // serialising the CPU and GPU.
        //
        // `Fifo` fixed that `present` (20-27 ms -> 1 ms) but moved the wait
        // into `acquire`, which now blocks until the compositor releases the
        // image it latched at the last vsync. Together with the platform
        // frame pacer's own `AChoreographer` wait that is two display
        // intervals per frame: measured `interval=35 ms` at ~28 fps, with
        // ~13 ms spent outside `draw()` and ~20 ms inside `get_current_texture`.
        //
        // `Immediate` makes the swapchain non-blocking so the only gate is the
        // one the platform meant: the pacer's vsync. SurfaceFlinger still
        // composites on vsync and only ever shows a finished buffer, so the
        // UI does not tear; a frame the pacer produced but the compositor
        // could not latch is simply replaced by a newer one.
        #[cfg(target_os = "android")]
        let present_mode = {
            let wanted = [wgpu::PresentMode::Immediate, wgpu::PresentMode::Fifo];
            let mode = wanted
                .into_iter()
                .find(|mode| surface_caps.present_modes.contains(mode))
                .unwrap_or(wgpu::PresentMode::Fifo);
            log::info!(
                "gpui-wgpu present modes={:?} -> {:?}",
                surface_caps.present_modes,
                mode
            );
            mode
        };
        #[cfg(not(target_os = "android"))]
        let present_mode = config
            .preferred_present_mode
            .filter(|mode| surface_caps.present_modes.contains(mode))
            .unwrap_or(wgpu::PresentMode::Fifo);

        // Android: the frame pacer already waits for `AChoreographer`, so the
        // swapchain must not add a second wait of its own. wgpu asks for
        // `latency + 1` images; with the platform default of 3 the image we
        // acquire right after a vsync was still in use, so `acquire` blocked
        // for a whole display interval (~21 ms measured) and the loop ran at
        // half the refresh rate. One extra image keeps a spare buffer free
        // while the compositor owns the one being scanned out.
        #[cfg(target_os = "android")]
        let desired_maximum_frame_latency = 3;
        #[cfg(not(target_os = "android"))]
        let desired_maximum_frame_latency = 2;

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: clamped_width.max(1),
            height: clamped_height.max(1),
            present_mode,
            desired_maximum_frame_latency,
            alpha_mode,
            view_formats: vec![],
        };

        Ok((surface_config, transparent_alpha_mode, opaque_alpha_mode))
    }

    fn new_internal(
        gpu_context: Option<GpuContext>,
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
        surface_configured: bool,
        compositor_gpu: Option<CompositorGpuHint>,
        atlas: Arc<WgpuAtlas>,
    ) -> anyhow::Result<Self> {
        let (surface_config, transparent_alpha_mode, opaque_alpha_mode) =
            Self::surface_configuration(&surface, &context.adapter, &context.device, &config)?;
        // Adapter selection configures the surface with this same configuration when it
        // creates the context, so only configure it here when that did not happen.
        if !surface_configured {
            surface.configure(&context.device, &surface_config);
        }

        let surface_format = surface_config.format;
        let alpha_mode = surface_config.alpha_mode;
        let max_texture_size = context.device.limits().max_texture_dimension_2d;
        log::info!(
            "gpui-wgpu surface: {}x{} format={:?} present_mode={:?} alpha_mode={:?} transparent={} latency={}",
            surface_config.width,
            surface_config.height,
            surface_config.format,
            surface_config.present_mode,
            surface_config.alpha_mode,
            config.transparent,
            surface_config.desired_maximum_frame_latency,
        );
        let core = WgpuRendererCore::new(context, atlas.clone(), surface_format, alpha_mode);

        Ok(Self {
            context: gpu_context,
            compositor_gpu,
            state: RendererState::Ready { surface, core },
            surface_config,
            atlas,
            transparent_alpha_mode,
            opaque_alpha_mode,
            max_texture_size,
            is_bgr: false,
            failed_frame_count: 0,
            device_errors: Arc::clone(context.errors()),
            observed_error_generation: 0,
            last_surface_error: None,
            needs_redraw: false,
            frame_stats: FrameStats::default(),
        })
    }
}

impl WgpuRendererCore {
    fn create_bind_group_layouts(
        device: &wgpu::Device,
        uses_webgl_instance_data: bool,
    ) -> WgpuBindGroupLayouts {
        let globals =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("globals_layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<GlobalParams>() as u64
                            ),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<GammaParams>() as u64
                            ),
                        },
                        count: None,
                    },
                ],
            });

        let instance_data_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: if uses_webgl_instance_data {
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                }
            } else {
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                }
            },
            count: None,
        };

        let instances = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("instances_layout"),
            entries: &[instance_data_entry],
        });

        let texture = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let surfaces = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surfaces_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<SurfaceParams>() as u64
                        ),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        WgpuBindGroupLayouts {
            globals,
            instances,
            texture,
            surfaces,
        }
    }

    fn create_instance_texture(
        device: &wgpu::Device,
        requested_capacity: u64,
        max_texture_dimension: u32,
    ) -> (InstanceData, u64) {
        let texel_count = requested_capacity.div_ceil(INSTANCE_TEXTURE_TEXEL_SIZE);
        let width = texel_count.min(u64::from(max_texture_dimension)).max(1) as u32;
        let height = texel_count
            .div_ceil(u64::from(width))
            .min(u64::from(max_texture_dimension))
            .max(1) as u32;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("instance_texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let capacity = u64::from(width) * u64::from(height) * INSTANCE_TEXTURE_TEXEL_SIZE;
        (
            InstanceData::Texture {
                texture,
                view,
                width,
                height,
            },
            capacity,
        )
    }

    fn create_pipelines(
        device: &wgpu::Device,
        layouts: &WgpuBindGroupLayouts,
        surface_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
        path_sample_count: u32,
        dual_source_blending: bool,
        uses_webgl_instance_data: bool,
    ) -> WgpuPipelines {
        // Diagnostic guard: verify the device actually has
        // DUAL_SOURCE_BLENDING. We have a crash report (ZED-5G1) where a
        // feature mismatch caused a wgpu-hal abort, but we haven't
        // identified the code path that produces the mismatch. This
        // guard prevents the crash and logs more evidence.
        // Remove this check once:
        // a) We find and fix the root cause, or
        // b) There are no reports of this warning appearing for some time.
        let device_has_feature = device
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING);
        if dual_source_blending && !device_has_feature {
            log::error!(
                "BUG: dual_source_blending flag is true but device does not \
                 have DUAL_SOURCE_BLENDING enabled (device features: {:?}). \
                 Falling back to mono text rendering. Please report this at \
                 https://github.com/zed-industries/zed/issues",
                device.features(),
            );
        }
        let dual_source_blending =
            dual_source_blending && device_has_feature && !uses_webgl_instance_data;

        let shader_source = if uses_webgl_instance_data {
            WEBGL_SHADERS
        } else {
            STORAGE_BUFFER_SHADERS
        };
        let shader_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_shaders"),
            source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });

        let subpixel_shader_module = if dual_source_blending {
            Some(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpui_subpixel_shaders"),
                source: wgpu::ShaderSource::Wgsl(SUBPIXEL_SHADERS.into()),
            }))
        } else {
            None
        };

        let blend_mode = match alpha_mode {
            wgpu::CompositeAlphaMode::PreMultiplied => {
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
            }
            _ => wgpu::BlendState::ALPHA_BLENDING,
        };

        let color_target = wgpu::ColorTargetState {
            format: surface_format,
            blend: Some(blend_mode),
            write_mask: wgpu::ColorWrites::ALL,
        };

        let create_pipeline = |name: &str,
                               vs_entry: &str,
                               fs_entry: &str,
                               globals_layout: &wgpu::BindGroupLayout,
                               data_layout: &wgpu::BindGroupLayout,
                               texture_layout: Option<&wgpu::BindGroupLayout>,
                               topology: wgpu::PrimitiveTopology,
                               color_targets: &[Option<wgpu::ColorTargetState>],
                               sample_count: u32,
                               module: &wgpu::ShaderModule| {
            let mut bind_group_layouts = vec![Some(globals_layout), Some(data_layout)];
            bind_group_layouts.extend(texture_layout.map(Some));
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("{name}_layout")),
                bind_group_layouts: &bind_group_layouts,
                immediate_size: 0,
            });

            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vs_entry),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fs_entry),
                    targets: color_targets,
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: sample_count,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                multiview_mask: None,
                cache: None,
            })
        };

        let quads = create_pipeline(
            "quads",
            "vs_quad",
            "fs_quad",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        // Tamuco: the same instance data, shaded by a shader that has no
        // per-pixel work and no blending. Only quads that `prepare_quads`
        // classifies as a plain opaque fill are drawn with it.
        let quads_solid = create_pipeline(
            "quads_solid",
            "vs_quad_solid",
            "fs_quad_solid",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::ColorTargetState {
                blend: None,
                ..color_target.clone()
            })],
            1,
            &shader_module,
        );

        // Tamuco: the same cheap shader with the normal blend state, for plain
        // fills with alpha < 1 (a scrim, a dimmed panel). For a flat colour
        // `fs_quad` returns exactly `blend_color(solid, 1.0)` too; only the
        // per-pixel instance read and the border branches are gone, not the
        // blend.
        let quads_solid_blend = create_pipeline(
            "quads_solid_blend",
            "vs_quad_solid",
            "fs_quad_solid",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        // Tamuco: rounded quads with a solid background and no border. Same
        // blend state as `quads` because the corner edge and a translucent
        // background still blend; the shader only drops the gradient switch and
        // border reconstruction that cannot change the result for this shape.
        let quads_rounded = create_pipeline(
            "quads_rounded",
            "vs_quad_rounded",
            "fs_quad_rounded",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        // Tamuco: solid-background quads with a border. The fragment stage
        // calls the same shape/border helper as `fs_quad`, so the ring, the
        // dash pattern and the antialiasing ramp are the same code; only the
        // per-pixel background switch and its gradient varyings are gone.
        let quads_bordered = create_pipeline(
            "quads_bordered",
            "vs_quad_bordered",
            "fs_quad_bordered",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        let shadows = create_pipeline(
            "shadows",
            "vs_shadow",
            "fs_shadow",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        let path_rasterization = create_pipeline(
            "path_rasterization",
            "vs_path_rasterization",
            "fs_path_rasterization",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleList,
            &[Some(wgpu::ColorTargetState {
                format: surface_format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            path_sample_count,
            &shader_module,
        );

        let paths = create_pipeline(
            "paths",
            "vs_path",
            "fs_path",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::ColorTargetState {
                format: surface_format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            1,
            &shader_module,
        );

        let underlines = create_pipeline(
            "underlines",
            "vs_underline",
            "fs_underline",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        let mono_sprites = create_pipeline(
            "mono_sprites",
            "vs_mono_sprite",
            "fs_mono_sprite",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        let subpixel_sprites = if let Some(subpixel_module) = &subpixel_shader_module {
            let subpixel_blend = wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Src1,
                    dst_factor: wgpu::BlendFactor::OneMinusSrc1,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
            };

            Some(create_pipeline(
                "subpixel_sprites",
                "vs_subpixel_sprite",
                "fs_subpixel_sprite",
                &layouts.globals,
                &layouts.instances,
                Some(&layouts.texture),
                wgpu::PrimitiveTopology::TriangleStrip,
                &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(subpixel_blend),
                    write_mask: wgpu::ColorWrites::COLOR,
                })],
                1,
                subpixel_module,
            ))
        } else {
            None
        };

        let poly_sprites = create_pipeline(
            "poly_sprites",
            "vs_poly_sprite",
            "fs_poly_sprite",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            1,
            &shader_module,
        );

        let surfaces = create_pipeline(
            "surfaces",
            "vs_surface",
            "fs_surface",
            &layouts.globals,
            &layouts.surfaces,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target)],
            1,
            &shader_module,
        );

        WgpuPipelines {
            quads,
            quads_solid,
            quads_solid_blend,
            quads_rounded,
            quads_bordered,
            shadows,
            path_rasterization,
            paths,
            underlines,
            mono_sprites,
            subpixel_sprites,
            poly_sprites,
            surfaces,
        }
    }

    fn create_path_intermediate(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("path_intermediate"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn create_msaa_if_needed(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        sample_count: u32,
    ) -> Option<(wgpu::Texture, wgpu::TextureView)> {
        if sample_count <= 1 {
            return None;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("path_msaa"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Some((texture, view))
    }
}

impl WgpuRenderer {
    /// Records the new drawable size and reconfigures the surface when one is present.
    /// The size is kept even without GPU resources so that recovery restores it.
    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;

        if width == self.surface_config.width && height == self.surface_config.height {
            return;
        }

        let clamped_width = width.min(self.max_texture_size);
        let clamped_height = height.min(self.max_texture_size);
        if clamped_width != width || clamped_height != height {
            warn!(
                "Requested surface size ({}, {}) exceeds maximum texture dimension {}. \
                 Clamping to ({}, {}). Window content may not fill the entire window.",
                width, height, self.max_texture_size, clamped_width, clamped_height
            );
        }
        self.surface_config.width = clamped_width.max(1);
        self.surface_config.height = clamped_height.max(1);

        let Some(core) = self.core_mut() else {
            return;
        };
        let resources = &mut core.resources;

        // Wait for any in-flight GPU work to complete before destroying textures
        if let Err(e) = resources.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        }) {
            warn!("Failed to poll device during resize: {e:?}");
        }

        // Destroy old textures before allocating new ones to avoid GPU memory spikes
        if let Some(ref texture) = resources.path_intermediate_texture {
            texture.destroy();
        }
        if let Some(ref texture) = resources.path_msaa_texture {
            texture.destroy();
        }

        // Invalidate intermediate textures - they will be lazily recreated
        // in draw() after we confirm the surface is healthy. This avoids
        // panics when the device/surface is in an invalid state during resize.
        resources.invalidate_intermediate_textures();

        if let RendererState::Ready { surface, core } = &self.state {
            surface.configure(&core.resources.device, &self.surface_config);
        }
    }

    pub fn set_subpixel_layout(&mut self, is_bgr: bool) {
        self.is_bgr = is_bgr;
        if let Some(core) = self.core_mut() {
            core.is_bgr = is_bgr;
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        let new_alpha_mode = if transparent {
            self.transparent_alpha_mode
        } else {
            self.opaque_alpha_mode
        };
        if new_alpha_mode == self.surface_config.alpha_mode {
            return;
        }
        self.surface_config.alpha_mode = new_alpha_mode;
        let format = self.surface_config.format;

        let Some(core) = self.core_mut() else {
            return;
        };
        let resources = &mut core.resources;
        resources.pipelines = WgpuRendererCore::create_pipelines(
            &resources.device,
            &resources.bind_group_layouts,
            format,
            new_alpha_mode,
            core.rendering_params.path_sample_count,
            core.dual_source_blending,
            core.uses_webgl_instance_data,
        );

        if let RendererState::Ready { surface, core } = &self.state {
            surface.configure(&core.resources.device, &self.surface_config);
        }
    }

    #[allow(dead_code)]
    pub fn viewport_size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.surface_config.width as i32),
            height: DevicePixels(self.surface_config.height as i32),
        }
    }

    pub fn sprite_atlas(&self) -> &Arc<WgpuAtlas> {
        &self.atlas
    }

    pub fn supports_dual_source_blending(&self) -> bool {
        self.core().is_some_and(|core| core.dual_source_blending)
    }

    /// Returns `None` once GPU resources have been released by `destroy` or a pending
    /// device recovery.
    pub fn gpu_specs(&self) -> Option<GpuSpecs> {
        let adapter_info = &self.core()?.adapter_info;
        Some(GpuSpecs {
            is_software_emulated: adapter_info.device_type == wgpu::DeviceType::Cpu,
            device_name: adapter_info.name.clone(),
            driver_name: adapter_info.driver.clone(),
            driver_info: adapter_info.driver_info.clone(),
        })
    }

    pub fn max_texture_size(&self) -> u32 {
        self.max_texture_size
    }

    pub fn draw(&mut self, scene: &Scene) -> bool {
        let draw_started = Instant::now();
        let interval = self.frame_stats.take_interval(draw_started);

        #[cfg(target_family = "wasm")]
        if self.device_lost() {
            if matches!(self.state, RendererState::Ready { .. }) {
                log::error!(
                    "Browser graphics context was lost; rendering has stopped. Reload the page to recover."
                );
                self.unconfigure_surface();
            }
            return false;
        }

        // Bail out early if the surface has been unconfigured (e.g. during
        // Android background/rotation transitions).  Attempting to acquire
        // a texture from an unconfigured surface can block indefinitely on
        // some drivers (Adreno).
        let RendererState::Ready { surface, core } = &mut self.state else {
            return false;
        };

        if let Some(error) = self.last_surface_error.take().or_else(|| {
            self.device_errors
                .observe_error(&mut self.observed_error_generation)
        }) {
            self.failed_frame_count += 1;
            log::error!(
                "GPU error during frame (failure {} of 10): {error}",
                self.failed_frame_count
            );

            // TBD. Does retrying more actually help?
            if self.failed_frame_count > 10 {
                panic!("Too many consecutive GPU errors. Last error: {error}");
            } else if self.failed_frame_count > 5 {
                core.resources.invalidate_intermediate_textures();
                self.atlas.clear();
                self.needs_redraw = true;
                self.failed_frame_count = 0;
                return false;
            }
        } else {
            self.failed_frame_count = 0;
        }

        let acquire_started = Instant::now();
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                // Textures must be destroyed before the surface can be reconfigured.
                drop(frame);
                surface.configure(&core.resources.device, &self.surface_config);
                return false;
            }
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                surface.configure(&core.resources.device, &self.surface_config);
                return false;
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return false;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                self.last_surface_error = Some("Surface texture validation error".to_string());
                return false;
            }
        };

        let acquire = acquire_started.elapsed();
        if acquire > Duration::from_millis(8) {
            self.frame_stats.slow_acquire += 1;
        }

        // Once per summary window, measure the GPU on an empty queue: drain
        // the frames still in flight first, so the probe below times one
        // frame of work instead of the whole backlog. Without the drain a
        // throttled present makes `probe_gpu` report the queue depth, which
        // is how a deep swapchain can look like a slow shader.
        let probing = self.frame_stats.wants_probe();
        let probe_drain = if probing {
            let drain_started = Instant::now();
            let _ = core.resources.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_millis(250)),
            });
            Some(drain_started.elapsed())
        } else {
            None
        };

        // The acquired texture is the authority on frame dimensions; the surface
        // configuration is only a request.
        let size = Size {
            width: DevicePixels(frame.texture.width() as i32),
            height: DevicePixels(frame.texture.height() as i32),
        };
        if probing {
            let allow = core.clear_can_replace_root_fill();
            self.frame_stats.probe_scene = Some(SceneSummary::of(
                scene,
                size,
                &core.atlas,
                root_fill(scene, size, allow).is_some(),
            ));
        }
        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let premultiplied_alpha =
            self.surface_config.alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
        let render_started = Instant::now();
        let submission = match core.render_frame(
            scene,
            &frame_view,
            size,
            premultiplied_alpha,
            wgpu::Color::TRANSPARENT,
        ) {
            Ok(submission) => submission,
            Err(error) => {
                log::error!("{error:#}");
                return false;
            }
        };
        let render = render_started.elapsed();

        // Once per summary window, wait for this frame's GPU work to finish
        // before presenting. `present` can block either because the GPU is
        // still busy or because the compositor has no free buffer; measuring
        // the GPU separately tells the two apart. The queue was drained just
        // above, so this is the cost of this frame alone.
        let probe_gpu = if probing {
            let probe_started = Instant::now();
            let _ = core.resources.device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_millis(250)),
            });
            Some(probe_started.elapsed())
        } else {
            None
        };

        let present_started = Instant::now();
        core.resources.queue.present(frame);
        let present = present_started.elapsed();
        if present > Duration::from_millis(2) {
            self.frame_stats.slow_present += 1;
        }

        if probing {
            self.frame_stats.probe_drain = probe_drain;
            self.frame_stats.probe_gpu = probe_gpu;
            self.frame_stats.probe_present = Some(present);
        }
        // Everything the host spent between the previous present and this
        // acquire: event-loop pacing plus layout and prepaint.
        let other = interval
            .map(|interval| interval.saturating_sub(acquire + render + present))
            .unwrap_or_default();
        self.frame_stats
            .record(acquire, render, present, other, interval);
        true
    }
}

impl WgpuRendererCore {
    fn new(
        context: &WgpuContext,
        atlas: Arc<WgpuAtlas>,
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) -> Self {
        let device = Arc::clone(&context.device);
        let queue = Arc::clone(&context.queue);
        let rendering_params = RenderingParameters::new(&context.adapter, target_format);
        let uses_webgl_instance_data = context.uses_webgl_instance_data();
        let dual_source_blending =
            context.supports_dual_source_blending() && !uses_webgl_instance_data;
        let bind_group_layouts = Self::create_bind_group_layouts(&device, uses_webgl_instance_data);
        let pipelines = Self::create_pipelines(
            &device,
            &bind_group_layouts,
            target_format,
            alpha_mode,
            rendering_params.path_sample_count,
            dual_source_blending,
            uses_webgl_instance_data,
        );
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform_alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
        let globals_size = std::mem::size_of::<GlobalParams>() as u64;
        let gamma_size = std::mem::size_of::<GammaParams>() as u64;
        let path_globals_offset = globals_size.next_multiple_of(uniform_alignment);
        let gamma_offset = (path_globals_offset + globals_size).next_multiple_of(uniform_alignment);
        let globals_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals_buffer"),
            size: gamma_offset + gamma_size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (
            instance_data,
            instance_data_capacity,
            max_instance_data_size,
            instance_data_alignment,
        ) = if uses_webgl_instance_data {
            let max_texture_dimension = device.limits().max_texture_dimension_2d;
            let max_instance_data_size = (u64::from(max_texture_dimension).pow(2)
                * INSTANCE_TEXTURE_TEXEL_SIZE)
                .min(MAX_INSTANCE_BUFFER_SIZE);
            let initial_capacity = (2 * 1024 * 1024).min(max_instance_data_size);
            let (instance_data, capacity) =
                Self::create_instance_texture(&device, initial_capacity, max_texture_dimension);
            (
                instance_data,
                capacity,
                max_instance_data_size,
                INSTANCE_TEXTURE_TEXEL_SIZE,
            )
        } else {
            let max_buffer_size = storage_instance_buffer_limit(
                device.limits().max_buffer_size,
                device.limits().max_storage_buffer_binding_size,
            );
            // 2 MiB is a multiple of the storage binding size alignment, so the
            // initial capacity stays aligned when the limit clamps it too.
            let initial_capacity = (2 * 1024 * 1024).min(max_buffer_size);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("instance_buffer"),
                size: initial_capacity,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            (
                InstanceData::Storage(buffer),
                initial_capacity,
                max_buffer_size,
                device.limits().min_storage_buffer_offset_alignment as u64,
            )
        };
        let globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals_bind_group"),
            layout: &bind_group_layouts.globals,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: 0,
                        size: NonZeroU64::new(globals_size),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: gamma_offset,
                        size: NonZeroU64::new(gamma_size),
                    }),
                },
            ],
        });
        let path_globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("path_globals_bind_group"),
            layout: &bind_group_layouts.globals,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: path_globals_offset,
                        size: NonZeroU64::new(globals_size),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: gamma_offset,
                        size: NonZeroU64::new(gamma_size),
                    }),
                },
            ],
        });
        let max_texture_size = device.limits().max_texture_dimension_2d;
        let globals_bind_group = Arc::new(globals_bind_group);
        let path_globals_bind_group = Arc::new(path_globals_bind_group);

        Self {
            resources: WgpuResources {
                device,
                queue,
                pipelines,
                bind_group_layouts,
                atlas_sampler,
                atlas_texture_bind_groups: FxHashMap::default(),
                globals_buffer,
                globals_bind_group,
                path_globals_bind_group,
                instance_data,
                // Created lazily on the first allocation of the frame, so it
                // always binds the current instance data allocation.
                instance_data_bind_group: None,
                path_intermediate_texture: None,
                path_intermediate_view: None,
                path_intermediate_bind_group: None,
                path_msaa_texture: None,
                path_msaa_view: None,
            },
            atlas,
            path_globals_offset,
            gamma_offset,
            instance_data_capacity,
            max_instance_data_size,
            instance_data_alignment,
            uses_webgl_instance_data,
            rendering_params,
            is_bgr: false,
            dual_source_blending,
            adapter_info: context.adapter.get_info(),
            target_format,
            max_texture_size,
            frame_scratch: FrameScratch::default(),
            last_globals: None,
        }
    }

    fn resources(&self) -> &WgpuResources {
        &self.resources
    }

    fn resources_mut(&mut self) -> &mut WgpuResources {
        &mut self.resources
    }

    /// Path rendering goes through an intermediate texture that must match the frame
    /// target's dimensions, so the textures are keyed by size and rebuilt on mismatch.
    fn ensure_intermediate_textures(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;
        if self
            .resources
            .path_intermediate_texture
            .as_ref()
            .is_some_and(|texture| texture.width() == width && texture.height() == height)
        {
            return;
        }

        let format = self.target_format;
        let path_sample_count = self.rendering_params.path_sample_count;
        let resources = &mut self.resources;

        let (texture, view) =
            Self::create_path_intermediate(&resources.device, format, width, height);
        resources.path_intermediate_texture = Some(texture);
        resources.path_intermediate_view = Some(view);
        // The cached group bound the view just replaced.
        resources.path_intermediate_bind_group = None;

        let (path_msaa_texture, path_msaa_view) = Self::create_msaa_if_needed(
            &resources.device,
            format,
            width,
            height,
            path_sample_count,
        )
        .map(|(texture, view)| (Some(texture), Some(view)))
        .unwrap_or((None, None));
        resources.path_msaa_texture = path_msaa_texture;
        resources.path_msaa_view = path_msaa_view;
    }

    fn render_frame(
        &mut self,
        scene: &Scene,
        target_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        premultiplied_alpha: bool,
        clear_color: wgpu::Color,
    ) -> Result<wgpu::SubmissionIndex> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid render target size: {size:?}"
        );
        anyhow::ensure!(
            size.width.0 as u32 <= self.max_texture_size
                && size.height.0 as u32 <= self.max_texture_size,
            "render target size {size:?} exceeds maximum texture dimension {}",
            self.max_texture_size
        );

        self.atlas.before_frame();
        // Direct path rasterization never samples the intermediate texture, so
        // do not allocate two full-window render targets for it.
        if !self.rendering_params.direct_paths {
            self.ensure_intermediate_textures(size);
        }

        let gamma_params = GammaParams {
            gamma_ratios: self.rendering_params.gamma_ratios,
            grayscale_enhanced_contrast: self.rendering_params.grayscale_enhanced_contrast,
            subpixel_enhanced_contrast: self.rendering_params.subpixel_enhanced_contrast,
            is_bgr: self.is_bgr as u32,
            _pad: 0,
        };
        let globals = GlobalParams {
            viewport_size: [size.width.0 as f32, size.height.0 as f32],
            premultiplied_alpha: premultiplied_alpha as u32,
            pad: 0,
        };
        let path_globals = GlobalParams {
            premultiplied_alpha: 0,
            ..globals
        };
        // The three uniform slices only change when the viewport, the alpha
        // mode or a gamma setting does, so an unchanged frame skips the three
        // `write_buffer` calls. The comparison is byte-wise so that it can
        // never consider two different encodings equal.
        let globals_bytes = bytemuck::bytes_of(&globals);
        let gamma_bytes = bytemuck::bytes_of(&gamma_params);
        let uniforms_unchanged = self.last_globals.is_some_and(|(last_globals, last_gamma)| {
            bytemuck::bytes_of(&last_globals) == globals_bytes
                && bytemuck::bytes_of(&last_gamma) == gamma_bytes
        });
        if !uniforms_unchanged {
            let resources = &self.resources;
            resources
                .queue
                .write_buffer(&resources.globals_buffer, 0, globals_bytes);
            resources.queue.write_buffer(
                &resources.globals_buffer,
                self.path_globals_offset,
                bytemuck::bytes_of(&path_globals),
            );
            resources
                .queue
                .write_buffer(&resources.globals_buffer, self.gamma_offset, gamma_bytes);
            self.last_globals = Some((globals, gamma_params));
        }

        self.record_frame(scene, target_view, size, clear_color)
            .inspect_err(|_| {
                // Queue writes are staged before encoding; flush them even if the frame fails.
                self.resources.queue.submit(std::iter::empty());
            })
    }

    fn record_frame(
        &mut self,
        scene: &Scene,
        frame_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        clear_color: wgpu::Color,
    ) -> Result<wgpu::SubmissionIndex> {
        let mut instance_offset = 0;
        // Walk the scene's sorted primitive lists once for the whole frame: the
        // texture bind groups, the batch loop below and the root-fill test all
        // read the same batch list.
        let batches: SmallVec<[PrimitiveBatch; 16]> = scene.batches().collect();
        let instance_bindings = self
            .write_instances(scene, &batches, size, &mut instance_offset)
            .with_context(|| {
                format!(
                    "scene too large: {} paths, {} shadows, {} quads, {} underlines, {} monochrome sprites, {} subpixel sprites, {} polychrome sprites",
                    scene.paths.len(),
                    scene.shadows.len(),
                    scene.quads.len(),
                    scene.underlines.len(),
                    scene.monochrome_sprites.len(),
                    scene.subpixel_sprites.len(),
                    scene.polychrome_sprites.len(),
                )
            })?;
        self.prepare_texture_bind_groups(&batches);

        // `write_instances` may have turned the bottom-most full-window fill
        // into a clear, which is why the pass does not need that quad's
        // instance at all.
        let clear_color = instance_bindings.clear.unwrap_or(clear_color);

        let mut encoder =
            self.resources()
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("main_encoder"),
                });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: frame_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            // Pipeline and bind groups already bound to this pass, so a run of
            // draws that share them does not repeat the calls. A new render
            // pass starts from a fresh state.
            let mut state = PassState::default();

            for batch in &batches {
                match batch {
                    PrimitiveBatch::Quads(range) => {
                        if self.rendering_params.skip.quads {
                            continue;
                        }
                        // The batch mixes plain opaque fills with everything
                        // else, and the two need different pipelines, so it is
                        // drawn as the runs of equal `QuadKind` it consists of.
                        // Splitting the batch cannot reorder anything.
                        // The batch covers a range of *scene* quads, which a
                        // flat quad may have expanded into several instances
                        // (or none), so map it onto the instance range first.
                        let instances =
                            quad_instance_range(&instance_bindings.quad_ranges, range.clone());
                        self.draw_quads(
                            &instance_bindings.quads,
                            &instance_bindings.quad_kinds,
                            &instance_bindings.quad_masks,
                            size,
                            instances,
                            &mut pass,
                            &mut state,
                        );
                        // Only quads carry a scissor; every other batch covers
                        // whatever it covers, as before.
                        pass.set_scissor_rect(0, 0, size.width.0 as u32, size.height.0 as u32);
                    }
                    PrimitiveBatch::Shadows(range) => {
                        if self.rendering_params.skip.shadows {
                            continue;
                        }
                        self.draw_instances(
                            &instance_bindings.shadows,
                            &self.resources().pipelines.shadows,
                            instance_range(range.clone()),
                            &mut pass,
                            &mut state,
                        )
                    }
                    PrimitiveBatch::Paths(range) => {
                        let paths = &scene.paths[range.clone()];
                        if paths.is_empty() || self.rendering_params.skip.paths {
                            continue;
                        }

                        // Tamuco patch: with single-sample direct paths the
                        // vertices go straight into the main pass. This removes
                        // the full-window intermediate clear, the MSAA resolve
                        // and the two extra pass breaks, and is exact
                        // (premultiplied `over` is associative).
                        if self.rendering_params.direct_paths {
                            self.draw_paths_direct(
                                paths,
                                &mut instance_offset,
                                &mut pass,
                                &mut state,
                            )?;
                            continue;
                        }

                        drop(pass);
                        let rasterized = self.draw_paths_to_intermediate(
                            &mut encoder,
                            paths,
                            &mut instance_offset,
                        )?;

                        pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("main_pass_continued"),
                            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                view: frame_view,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: wgpu::LoadOp::Load,
                                    store: wgpu::StoreOp::Store,
                                },
                                depth_slice: None,
                            })],
                            depth_stencil_attachment: None,
                            ..Default::default()
                        });
                        state = PassState::default();

                        if rasterized {
                            self.draw_paths_from_intermediate(
                                paths,
                                &mut instance_offset,
                                &mut pass,
                                &mut state,
                            )?;
                        }
                    }
                    PrimitiveBatch::Underlines(range) => self.draw_instances(
                        &instance_bindings.underlines,
                        &self.resources().pipelines.underlines,
                        instance_range(range.clone()),
                        &mut pass,
                        &mut state,
                    ),
                    PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                        if self.rendering_params.skip.sprites {
                            continue;
                        }
                        self.draw_sprites(
                            &instance_bindings.monochrome_sprites,
                            &instance_bindings.monochrome_masks,
                            *texture_id,
                            &self.resources().pipelines.mono_sprites,
                            size,
                            range.clone(),
                            &mut pass,
                            &mut state,
                        )?;
                    }
                    PrimitiveBatch::SubpixelSprites { texture_id, range } => {
                        if self.rendering_params.skip.sprites {
                            continue;
                        }
                        let resources = self.resources();
                        self.draw_sprites(
                            &instance_bindings.subpixel_sprites,
                            &instance_bindings.subpixel_masks,
                            *texture_id,
                            resources
                                .pipelines
                                .subpixel_sprites
                                .as_ref()
                                .unwrap_or(&resources.pipelines.mono_sprites),
                            size,
                            range.clone(),
                            &mut pass,
                            &mut state,
                        )?;
                    }
                    PrimitiveBatch::PolychromeSprites { texture_id, range } => {
                        if self.rendering_params.skip.sprites {
                            continue;
                        }
                        self.draw_sprites(
                            &instance_bindings.polychrome_sprites,
                            &instance_bindings.polychrome_masks,
                            *texture_id,
                            &self.resources().pipelines.poly_sprites,
                            size,
                            range.clone(),
                            &mut pass,
                            &mut state,
                        )?;
                    }
                    // Surfaces are macOS-only for video playback and are not
                    // implemented by the WGPU renderer.
                    PrimitiveBatch::Surfaces(_surfaces) => {}
                }
            }
        }

        let submission = self
            .resources()
            .queue
            .submit(std::iter::once(encoder.finish()));
        self.recycle(instance_bindings);
        Ok(submission)
    }

    /// Whether the render-pass clear may stand in for the bottom-most
    /// full-target fill. Only the plain 8-bit unorm targets are accepted: they
    /// store the shader's `f32` output and the clear value the same way, while
    /// an sRGB target would run both through an extra encode. `GPUI_SKIP=quads`
    /// keeps the clear transparent so the diagnostic frame still shows what the
    /// other primitives would cover.
    fn clear_can_replace_root_fill(&self) -> bool {
        !self.rendering_params.skip.quads
            && matches!(
                self.target_format,
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
            )
    }

    fn write_instances(
        &mut self,
        scene: &Scene,
        batches: &[PrimitiveBatch],
        size: Size<DevicePixels>,
        instance_offset: &mut u64,
    ) -> Result<InstanceBindings> {
        // The scratch is taken out of `self` for the duration of the call and
        // put back on both the success and the error path, so a frame that
        // fails part-way does not throw the reused buffers away.
        let mut scratch = std::mem::take(&mut self.frame_scratch);
        let result = self.fill_instances(scene, batches, size, instance_offset, &mut scratch);
        self.frame_scratch = scratch;
        result
    }

    fn fill_instances(
        &mut self,
        scene: &Scene,
        batches: &[PrimitiveBatch],
        size: Size<DevicePixels>,
        instance_offset: &mut u64,
        scratch: &mut FrameScratch,
    ) -> Result<InstanceBindings> {
        // Skipping sprites also skips their covers: nothing would paint the
        // rectangles the cut removes, so the diagnostic frame would show
        // holes instead of a picture without images.
        if self.rendering_params.skip.sprites {
            scratch.covers.clear();
        } else {
            sprite_covers(scene, &self.atlas, &mut scratch.covers);
        }
        let covers = std::mem::take(&mut scratch.covers);
        prepare_quads_into(scene, &covers, scratch);
        scratch.covers = covers;

        // The bottom-most full-target fill becomes the pass clear, so it is not
        // drawn at all: the same pixels, one fill cheaper. It may have expanded
        // into several bands (the cover cut) or none at all (a later full-window
        // fill covers it); clearing paints the same pixels in either case.
        let clear = root_fill_in_batch(
            scene,
            batches.first(),
            size,
            self.clear_can_replace_root_fill(),
        )
        .map(|solid| {
            drop_first_quad(&mut scratch.prepared);
            clear_color(solid)
        });

        scratch.quad_masks.clear();
        scratch.quad_masks.extend(
            scratch
                .prepared
                .quads
                .iter()
                .map(|quad| quad.content_mask.bounds),
        );

        let quads = self.write_instance_binding(instance_offset, &scratch.prepared.quads)?;
        let shadows = self.write_instance_binding(instance_offset, &scene.shadows)?;
        let underlines = self.write_instance_binding(instance_offset, &scene.underlines)?;
        let monochrome_sprites =
            self.write_instance_binding(instance_offset, &scene.monochrome_sprites)?;
        let subpixel_sprites =
            self.write_instance_binding(instance_offset, &scene.subpixel_sprites)?;
        let polychrome_sprites =
            self.write_instance_binding(instance_offset, &scene.polychrome_sprites)?;
        sprite_masks(
            &scene.monochrome_sprites,
            |sprite| sprite.content_mask.bounds,
            &mut scratch.monochrome_masks,
        );
        sprite_masks(
            &scene.subpixel_sprites,
            |sprite| sprite.content_mask.bounds,
            &mut scratch.subpixel_masks,
        );
        sprite_masks(
            &scene.polychrome_sprites,
            |sprite| sprite.content_mask.bounds,
            &mut scratch.polychrome_masks,
        );

        let bindings = InstanceBindings {
            clear,
            quads,
            quad_kinds: std::mem::take(&mut scratch.prepared.kinds),
            quad_masks: std::mem::take(&mut scratch.quad_masks),
            quad_ranges: std::mem::take(&mut scratch.prepared.ranges),
            shadows,
            underlines,
            monochrome_sprites,
            subpixel_sprites,
            polychrome_sprites,
            monochrome_masks: std::mem::take(&mut scratch.monochrome_masks),
            subpixel_masks: std::mem::take(&mut scratch.subpixel_masks),
            polychrome_masks: std::mem::take(&mut scratch.polychrome_masks),
        };
        Ok(bindings)
    }

    /// Gives the vectors of a finished frame's bindings back to the scratch, so
    /// the next frame reuses their capacity instead of allocating them again.
    fn recycle(&mut self, bindings: InstanceBindings) {
        self.frame_scratch.prepared.kinds = bindings.quad_kinds;
        self.frame_scratch.prepared.ranges = bindings.quad_ranges;
        self.frame_scratch.quad_masks = bindings.quad_masks;
        self.frame_scratch.monochrome_masks = bindings.monochrome_masks;
        self.frame_scratch.subpixel_masks = bindings.subpixel_masks;
        self.frame_scratch.polychrome_masks = bindings.polychrome_masks;
    }

    fn create_texture_bind_group(
        &self,
        label: &str,
        texture_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let resources = self.resources();
        resources
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &resources.bind_group_layouts.texture,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(texture_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&resources.atlas_sampler),
                    },
                ],
            })
    }

    fn prepare_texture_bind_groups(&mut self, batches: &[PrimitiveBatch]) {
        let mut texture_ids = SmallVec::<[AtlasTextureId; 8]>::new();
        for batch in batches {
            let texture_id = match batch {
                PrimitiveBatch::MonochromeSprites { texture_id, .. }
                | PrimitiveBatch::SubpixelSprites { texture_id, .. }
                | PrimitiveBatch::PolychromeSprites { texture_id, .. } => *texture_id,
                _ => continue,
            };
            if !texture_ids.contains(&texture_id) {
                texture_ids.push(texture_id);
            }
        }

        self.resources_mut()
            .atlas_texture_bind_groups
            .retain(|texture_id, _| texture_ids.contains(texture_id));

        for texture_id in texture_ids {
            let Some(texture_info) = self.atlas.get_texture_info(texture_id) else {
                self.resources_mut()
                    .atlas_texture_bind_groups
                    .remove(&texture_id);
                continue;
            };
            let is_current = self
                .resources()
                .atlas_texture_bind_groups
                .get(&texture_id)
                .is_some_and(|cached| cached.texture_generation == texture_info.generation);
            if is_current {
                continue;
            }

            let bind_group = Arc::new(
                self.create_texture_bind_group("atlas_texture_bind_group", &texture_info.view),
            );
            self.resources_mut().atlas_texture_bind_groups.insert(
                texture_id,
                CachedTextureBindGroup {
                    texture_generation: texture_info.generation,
                    bind_group,
                },
            );
        }
    }

    fn draw_instances(
        &self,
        instances: &InstanceBinding,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
        state: &mut PassState,
    ) {
        if range.is_empty() {
            return;
        }
        let resources = self.resources();
        state.set_pipeline(pass, pipeline);
        state.set_bind_group(pass, 0, &resources.globals_bind_group);
        state.set_bind_group(pass, 1, &instances.bind_group);
        pass.draw(
            0..4,
            instances.first_instance + range.start..instances.first_instance + range.end,
        );
    }

    /// Draws a batch of quads. A run is a maximal span of quads that share both
    /// a `QuadKind` and a scissor, so one draw call can serve them; every run
    /// keeps its position in the batch, so the visible order of
    /// `over`-composited primitives does not change.
    fn draw_quads(
        &self,
        instances: &InstanceBinding,
        kinds: &[QuadKind],
        masks: &[Bounds<ScaledPixels>],
        target: Size<DevicePixels>,
        range: Range<usize>,
        pass: &mut wgpu::RenderPass<'_>,
        state: &mut PassState,
    ) {
        if range.is_empty() {
            return;
        }
        let kind_at = |index: usize| kinds.get(index).copied().unwrap_or(QuadKind::General);
        let scissor_at = |index: usize| masks.get(index).and_then(|mask| scissor_for(mask, target));
        let mut run: Option<(QuadKind, Option<[u32; 4]>, usize)> = None;
        for index in range.clone() {
            let kind = kind_at(index);
            let scissor = scissor_at(index);
            match run {
                Some((run_kind, run_scissor, _)) if run_kind == kind && run_scissor == scissor => {}
                Some((run_kind, run_scissor, run_start)) => {
                    self.draw_quad_run(
                        instances,
                        run_kind,
                        run_scissor,
                        run_start..index,
                        pass,
                        state,
                    );
                    run = Some((kind, scissor, index));
                }
                None => run = Some((kind, scissor, index)),
            }
        }
        if let Some((run_kind, run_scissor, run_start)) = run {
            self.draw_quad_run(
                instances,
                run_kind,
                run_scissor,
                run_start..range.end,
                pass,
                state,
            );
        }
    }

    fn draw_quad_run(
        &self,
        instances: &InstanceBinding,
        kind: QuadKind,
        scissor: Option<[u32; 4]>,
        range: Range<usize>,
        pass: &mut wgpu::RenderPass<'_>,
        state: &mut PassState,
    ) {
        let pipeline = match kind {
            // A quad whose visible area is empty, or which a later opaque quad
            // covers, is not drawn at all; skipping it is exact because it
            // could not change a pixel.
            QuadKind::Hidden => return,
            QuadKind::General => &self.resources().pipelines.quads,
            QuadKind::Solid => &self.resources().pipelines.quads_solid,
            QuadKind::SolidBlended => &self.resources().pipelines.quads_solid_blend,
            QuadKind::RoundedSolid => &self.resources().pipelines.quads_rounded,
            QuadKind::BorderSolid => &self.resources().pipelines.quads_bordered,
        };
        // Every pixel of the run is outside its content mask, so the fragment
        // stage would discard all of them.
        let Some([x, y, width, height]) = scissor else {
            return;
        };
        pass.set_scissor_rect(x, y, width, height);
        // Consecutive runs of one quad batch share the pipeline and the bound
        // instance buffer, so `PassState` only sets what actually changed.
        self.draw_instances(instances, pipeline, instance_range(range), pass, state);
    }

    fn draw_sprites(
        &self,
        sprite_instances: &InstanceBinding,
        sprite_masks: &[Bounds<ScaledPixels>],
        texture_id: AtlasTextureId,
        pipeline: &wgpu::RenderPipeline,
        target: Size<DevicePixels>,
        range: Range<usize>,
        pass: &mut wgpu::RenderPass<'_>,
        state: &mut PassState,
    ) -> Result<()> {
        if range.is_empty() {
            return Ok(());
        }
        let resources = self.resources();
        // The atlas has released this texture; the batch belongs to a stale
        // paint that will be replaced once its view re-renders.
        let Some(texture) = resources.atlas_texture_bind_groups.get(&texture_id) else {
            return Ok(());
        };
        state.set_pipeline(pass, pipeline);
        state.set_bind_group(pass, 0, &resources.globals_bind_group);
        state.set_bind_group(pass, 1, &sprite_instances.bind_group);
        state.set_bind_group(pass, 2, &texture.bind_group);
        // The fragment stage discards every pixel outside the instance's content
        // mask, so clipping the rasterizer to the same rectangle cannot change a
        // pixel (`scissor_for`); it only stops a photo that is scrolled out of
        // its viewport, or under another pane, from being sampled at all. Sprites
        // of one batch usually share the mask, so this is normally one draw.
        for_each_scissor_run(sprite_masks, range, target, |scissor, run| {
            if let Some([x, y, width, height]) = scissor {
                pass.set_scissor_rect(x, y, width, height);
                pass.draw(
                    0..4,
                    sprite_instances.first_instance + run.start as u32
                        ..sprite_instances.first_instance + run.end as u32,
                );
            }
        });
        // The batches after the sprite pass assume the whole target.
        pass.set_scissor_rect(0, 0, target.width.0 as u32, target.height.0 as u32);
        Ok(())
    }

    unsafe fn instance_bytes<T>(instances: &[T]) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                instances.as_ptr() as *const u8,
                std::mem::size_of_val(instances),
            )
        }
    }

    fn draw_paths_from_intermediate(
        &mut self,
        paths: &[Path<ScaledPixels>],
        instance_offset: &mut u64,
        pass: &mut wgpu::RenderPass<'_>,
        state: &mut PassState,
    ) -> Result<()> {
        let first_path = &paths[0];
        let sprites: Vec<PathSprite> = if paths.last().map(|p| &p.order) == Some(&first_path.order)
        {
            paths
                .iter()
                .map(|p| PathSprite {
                    bounds: p.clipped_bounds(),
                })
                .collect()
        } else {
            let mut bounds = first_path.clipped_bounds();
            for path in paths.iter().skip(1) {
                bounds = bounds.union(&path.clipped_bounds());
            }
            vec![PathSprite { bounds }]
        };

        let Some(texture) = self.path_intermediate_bind_group() else {
            return Ok(());
        };
        let instances = self.write_instance_binding(instance_offset, &sprites)?;
        let resources = self.resources();
        state.set_pipeline(pass, &resources.pipelines.paths);
        state.set_bind_group(pass, 0, &resources.globals_bind_group);
        state.set_bind_group(pass, 1, &instances.bind_group);
        state.set_bind_group(pass, 2, &texture);
        pass.draw(
            0..4,
            instances.first_instance..instances.first_instance + sprites.len() as u32,
        );
        Ok(())
    }

    fn path_rasterization_vertices(
        paths: &[Path<ScaledPixels>],
        vertices: &mut Vec<PathRasterizationVertex>,
    ) {
        vertices.clear();
        for path in paths {
            let bounds = path.clipped_bounds();
            vertices.extend(path.vertices.iter().map(|v| PathRasterizationVertex {
                xy_position: v.xy_position,
                st_position: v.st_position,
                color: path.color,
                bounds,
            }));
        }
    }

    /// Tamuco patch: rasterize paths into the already-open main pass.
    ///
    /// Upstream draws them into a full-window intermediate texture (with optional
    /// MSAA) and then composites that texture back. The rasterization shader
    /// already computes analytic coverage, and premultiplied `over` blending is
    /// associative, so drawing the same vertices straight onto the frame target
    /// produces the same result without any extra full-window traffic.
    fn draw_paths_direct(
        &mut self,
        paths: &[Path<ScaledPixels>],
        instance_offset: &mut u64,
        pass: &mut wgpu::RenderPass<'_>,
        state: &mut PassState,
    ) -> Result<()> {
        let mut vertices = std::mem::take(&mut self.frame_scratch.path_vertices);
        Self::path_rasterization_vertices(paths, &mut vertices);
        if vertices.is_empty() {
            self.frame_scratch.path_vertices = vertices;
            return Ok(());
        }

        let vertex_binding = match self.write_instance_binding(instance_offset, &vertices) {
            Ok(binding) => binding,
            Err(error) => {
                self.frame_scratch.path_vertices = vertices;
                return Err(error);
            }
        };

        let resources = self.resources();
        state.set_pipeline(pass, &resources.pipelines.path_rasterization);
        state.set_bind_group(pass, 0, &resources.path_globals_bind_group);
        state.set_bind_group(pass, 1, &vertex_binding.bind_group);
        // The path rasterization shader loads records by vertex index rather
        // than instance index, so the allocation's base shifts the vertex range.
        pass.draw(
            vertex_binding.first_instance..vertex_binding.first_instance + vertices.len() as u32,
            0..1,
        );
        self.frame_scratch.path_vertices = vertices;
        Ok(())
    }

    fn draw_paths_to_intermediate(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        paths: &[Path<ScaledPixels>],
        instance_offset: &mut u64,
    ) -> Result<bool> {
        let mut vertices = std::mem::take(&mut self.frame_scratch.path_vertices);
        Self::path_rasterization_vertices(paths, &mut vertices);

        if vertices.is_empty() {
            self.frame_scratch.path_vertices = vertices;
            return Ok(false);
        }

        // Check for the intermediate target before allocating anything, and
        // always hand the vertex buffer back to the scratch on the way out.
        if self.resources().path_intermediate_view.is_none() {
            self.frame_scratch.path_vertices = vertices;
            return Ok(false);
        }

        let vertex_binding = match self.write_instance_binding(instance_offset, &vertices) {
            Ok(binding) => binding,
            Err(error) => {
                self.frame_scratch.path_vertices = vertices;
                return Err(error);
            }
        };

        let resources = self.resources();
        let Some(path_intermediate_view) = resources.path_intermediate_view.as_ref() else {
            // Dropped between the check above and here only if the frame was
            // cancelled concurrently, which this single-threaded path cannot
            // do; keep the defensive branch and restore the buffer anyway.
            self.frame_scratch.path_vertices = vertices;
            return Ok(false);
        };

        let (target_view, resolve_target) = if let Some(ref msaa_view) = resources.path_msaa_view {
            (msaa_view, Some(path_intermediate_view))
        } else {
            (path_intermediate_view, None)
        };

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("path_rasterization_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });

            pass.set_pipeline(&resources.pipelines.path_rasterization);
            pass.set_bind_group(0, resources.path_globals_bind_group.as_ref(), &[]);
            pass.set_bind_group(1, vertex_binding.bind_group.as_ref(), &[]);
            // The path rasterization shader loads records by vertex index
            // rather than instance index, so the allocation's base shifts the
            // vertex range here.
            pass.draw(
                vertex_binding.first_instance
                    ..vertex_binding.first_instance + vertices.len() as u32,
                0..1,
            );
        }

        self.frame_scratch.path_vertices = vertices;
        Ok(true)
    }

    fn write_instance_binding<T>(
        &mut self,
        instance_offset: &mut u64,
        instances: &[T],
    ) -> Result<InstanceBinding> {
        let data = unsafe { Self::instance_bytes(instances) };
        if data.is_empty() {
            return Ok(InstanceBinding {
                bind_group: self.instance_data_bind_group(),
                first_instance: 0,
            });
        }
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        let (mut offset, allocation_size) = instance_slot(
            *instance_offset,
            data.len() as u64,
            stride,
            self.instance_data_alignment,
            self.uses_webgl_instance_data,
        );
        if offset + allocation_size > self.instance_data_capacity {
            self.grow_instance_data(allocation_size)?;
            offset = 0;
        }
        *instance_offset = offset + allocation_size;

        // Both transports index the bound array absolutely: the storage binding
        // spans the whole buffer and the WebGL binding the whole texture, so the
        // draw's instance range (or vertex range, for the path rasterizer, which
        // loads records by vertex id) has to start at the allocation's first
        // record. `instance_slot` aligns the offset to a whole stride, so that
        // index is exact.
        let first_instance =
            u32::try_from(offset / stride).context("instance index exceeds u32 range")?;

        let resources = self.resources();
        match &resources.instance_data {
            InstanceData::Storage(buffer) => resources.queue.write_buffer(buffer, offset, data),
            InstanceData::Texture { .. } => Self::write_instance_texture(resources, offset, data),
        }
        Ok(InstanceBinding {
            bind_group: self.instance_data_bind_group(),
            first_instance,
        })
    }

    /// The single bind group over the whole current instance data allocation.
    ///
    /// Every allocation of a frame lives in the same storage buffer (or the
    /// same WebGL instance texture) and the shaders index that array by absolute
    /// record number, so one group serves every draw of every primitive kind and
    /// empty primitive arrays reuse it too. It is created lazily and
    /// `grow_instance_data` clears it, so it never keeps a replaced buffer or
    /// texture alive; an allocation made before a grow keeps its own `Arc` (and
    /// with it the old buffer), which is what keeps the writes already staged in
    /// that buffer valid for the rest of the frame.
    fn instance_data_bind_group(&mut self) -> Arc<wgpu::BindGroup> {
        if let Some(bind_group) = &self.resources().instance_data_bind_group {
            return Arc::clone(bind_group);
        }
        let bind_group = {
            let resources = self.resources();
            Arc::new(
                resources
                    .device
                    .create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("instance_data_bind_group"),
                        layout: &resources.bind_group_layouts.instances,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: match &resources.instance_data {
                                InstanceData::Storage(buffer) => {
                                    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                        buffer,
                                        offset: 0,
                                        // The whole buffer. A dynamic offset
                                        // cannot be used here: the binding size
                                        // would have to fit after every offset,
                                        // so each draw names its records with
                                        // `first_instance` instead.
                                        size: NonZeroU64::new(buffer.size()),
                                    })
                                }
                                InstanceData::Texture { view, .. } => {
                                    wgpu::BindingResource::TextureView(view)
                                }
                            },
                        }],
                    }),
            )
        };
        self.resources_mut().instance_data_bind_group = Some(Arc::clone(&bind_group));
        bind_group
    }

    /// The bind group over the path intermediate texture and the atlas sampler,
    /// cached until that view is replaced: every path batch of a frame samples
    /// the same intermediate, so one group per intermediate suffices.
    fn path_intermediate_bind_group(&mut self) -> Option<Arc<wgpu::BindGroup>> {
        if let Some(bind_group) = &self.resources().path_intermediate_bind_group {
            return Some(Arc::clone(bind_group));
        }
        let view = self.resources().path_intermediate_view.clone()?;
        let bind_group =
            Arc::new(self.create_texture_bind_group("path_intermediate_texture_bind_group", &view));
        self.resources_mut().path_intermediate_bind_group = Some(Arc::clone(&bind_group));
        Some(bind_group)
    }

    fn write_instance_texture(resources: &WgpuResources, offset: u64, data: &[u8]) {
        let InstanceData::Texture {
            texture,
            width,
            height,
            ..
        } = &resources.instance_data
        else {
            return;
        };
        let mut byte_offset = 0usize;
        let mut texel_offset = offset / INSTANCE_TEXTURE_TEXEL_SIZE;
        while byte_offset < data.len() {
            let x = (texel_offset % u64::from(*width)) as u32;
            let y = (texel_offset / u64::from(*width)) as u32;
            if y >= *height {
                // The capacity check in write_instance_binding should make this
                // unreachable. Truncating silently would leave stale bytes in the
                // texture and draw garbage for the remaining instances.
                debug_assert!(
                    false,
                    "instance texture write out of bounds: row {y} >= height {}",
                    *height
                );
                log::error!(
                    "instance texture write out of bounds; dropping {} bytes of instance data",
                    data.len() - byte_offset
                );
                return;
            }
            let available_texels = u64::from(*width - x);
            let remaining_bytes = data.len() - byte_offset;
            let complete_texels = remaining_bytes as u64 / INSTANCE_TEXTURE_TEXEL_SIZE;
            let texels = complete_texels.min(available_texels);
            if texels > 0 {
                let byte_count = (texels * INSTANCE_TEXTURE_TEXEL_SIZE) as usize;
                resources.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x, y, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data[byte_offset..byte_offset + byte_count],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(byte_count as u32),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d {
                        width: texels as u32,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
                byte_offset += byte_count;
                texel_offset += texels;
                continue;
            }

            let mut final_texel = [0; INSTANCE_TEXTURE_TEXEL_SIZE as usize];
            final_texel[..remaining_bytes].copy_from_slice(&data[byte_offset..]);
            resources.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &final_texel,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(INSTANCE_TEXTURE_TEXEL_SIZE as u32),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            break;
        }
    }

    fn grow_instance_data(&mut self, required: u64) -> Result<()> {
        let uses_webgl_instance_data = self.uses_webgl_instance_data;
        let mut capacity = (self.instance_data_capacity * 2)
            .max(required.next_power_of_two())
            .min(self.max_instance_data_size);
        if !uses_webgl_instance_data {
            // The storage binding spans the whole buffer, so its size has to
            // stay a multiple of the storage binding size alignment even when
            // the capacity is clamped to the device limit (the WebGL texture
            // capacity is a whole number of 16-byte texels instead).
            capacity = clamp_storage_instance_buffer_size(capacity);
        }
        anyhow::ensure!(
            capacity >= required,
            "instance data needs {required} bytes, above the maximum of {}",
            self.max_instance_data_size
        );
        anyhow::ensure!(
            capacity > self.instance_data_capacity,
            "frame instance data exceeds the {}-byte maximum",
            self.max_instance_data_size
        );
        log::debug!(
            "instance data grown from {} to {capacity}",
            self.instance_data_capacity
        );
        // Each allocation's `InstanceBinding` holds the bind group it was
        // written under, and that group holds the previous buffer or texture
        // alive, so allocations written before the grow remain valid; only
        // subsequent writes land in the new allocation.
        let resources = self.resources_mut();
        if uses_webgl_instance_data {
            let max_texture_dimension = resources.device.limits().max_texture_dimension_2d;
            let (instance_data, actual_capacity) =
                Self::create_instance_texture(&resources.device, capacity, max_texture_dimension);
            resources.instance_data = instance_data;
            // The cached binding referenced the old allocation.
            resources.instance_data_bind_group = None;
            self.instance_data_capacity = actual_capacity;
        } else {
            resources.instance_data =
                InstanceData::Storage(resources.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instance_buffer"),
                    size: capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            // The cached binding referenced the old allocation.
            resources.instance_data_bind_group = None;
            self.instance_data_capacity = capacity;
        }
        Ok(())
    }
}

impl WgpuRenderer {
    /// Mark the surface as unconfigured so rendering is skipped until a new
    /// surface is provided via [`replace_surface`](Self::replace_surface).
    ///
    /// This does **not** drop the renderer — the device, queue, atlas, and
    /// pipelines stay alive.  Use this when the native window is destroyed
    /// (e.g. Android `TerminateWindow`) but you intend to re-create the
    /// surface later without losing cached atlas textures.
    pub fn unconfigure_surface(&mut self) {
        self.state = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready { core, surface } => {
                drop(surface);
                RendererState::Unconfigured { core }
            }
            state @ (RendererState::Unconfigured { .. } | RendererState::Released) => state,
        };
        // Drop intermediate textures since they reference the old surface size.
        if let Some(core) = self.core_mut() {
            core.resources.invalidate_intermediate_textures();
        }
    }

    /// Replace the wgpu surface with a new one (e.g. after Android destroys
    /// and recreates the native window).  Keeps the device, queue, atlas, and
    /// all pipelines intact so cached `AtlasTextureId`s remain valid.
    ///
    /// The `instance` **must** be the same [`wgpu::Instance`] that was used to
    /// create the adapter and device (i.e. from the [`WgpuContext`]).  Using a
    /// different instance will cause a "Device does not exist" panic because
    /// the wgpu device is bound to its originating instance.
    #[cfg(not(target_family = "wasm"))]
    pub fn replace_surface<W: HasWindowHandle>(
        &mut self,
        window: &W,
        config: WgpuSurfaceConfig,
        instance: &wgpu::Instance,
    ) -> anyhow::Result<()> {
        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let surface = create_surface(instance, window_handle.as_raw())?;

        let width = (config.size.width.0 as u32).max(1);
        let height = (config.size.height.0 as u32).max(1);

        let alpha_mode = if config.transparent {
            self.transparent_alpha_mode
        } else {
            self.opaque_alpha_mode
        };

        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface_config.alpha_mode = alpha_mode;
        if let Some(mode) = config.preferred_present_mode {
            self.surface_config.present_mode = mode;
        }

        let mut core = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready {
                core,
                surface: old_surface,
            } => {
                drop(old_surface);
                core
            }
            RendererState::Unconfigured { core } => core,
            RendererState::Released => {
                anyhow::bail!("Cannot replace the surface: GPU resources have been released")
            }
        };
        surface.configure(&core.resources.device, &self.surface_config);
        core.resources.invalidate_intermediate_textures();
        self.state = RendererState::Ready { surface, core };

        Ok(())
    }

    pub fn destroy(&mut self) {
        // Release surface-bound GPU resources eagerly so the underlying native
        // window can be destroyed before the renderer itself is dropped.
        self.state = RendererState::Released;
    }

    /// Returns true if the GPU device was lost and recovery is needed.
    pub fn device_lost(&self) -> bool {
        self.device_errors.device_lost()
    }

    /// Returns true if a redraw is needed because GPU state was cleared.
    /// Calling this method clears the flag.
    pub fn needs_redraw(&mut self) -> bool {
        std::mem::take(&mut self.needs_redraw)
    }

    /// Recovers from a lost GPU device by recreating the renderer with a new context.
    ///
    /// Call this after detecting `device_lost()` returns true.
    ///
    /// This method coordinates recovery across multiple windows:
    /// - The first window to call this will recreate the shared context
    /// - Subsequent windows will adopt the already-recovered context
    #[cfg(not(target_family = "wasm"))]
    pub fn recover<W>(&mut self, window: &W) -> anyhow::Result<()>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let gpu_context = self.context.as_ref().expect("recover requires gpu_context");

        // Check if another window already recovered the context
        let needs_new_context = gpu_context
            .borrow()
            .as_ref()
            .is_none_or(|ctx| ctx.device_lost());

        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let config = WgpuSurfaceConfig {
            size: gpui::Size {
                width: gpui::DevicePixels(self.surface_config.width as i32),
                height: gpui::DevicePixels(self.surface_config.height as i32),
            },
            transparent: self.surface_config.alpha_mode != wgpu::CompositeAlphaMode::Opaque,
            preferred_present_mode: Some(self.surface_config.present_mode),
        };

        let surface = if needs_new_context {
            log::warn!("GPU device lost, recreating context...");

            // Drop old resources to release Arc<Device>/Arc<Queue> and GPU resources
            self.state = RendererState::Released;
            *gpu_context.borrow_mut() = None;

            // Wait briefly for the GPU driver to stabilize, then try to
            // recreate the context without software renderers. If this fails
            // the caller should request another frame and retry — the real GPU
            // may need more time to come back (e.g. after suspend/resume).
            std::thread::sleep(std::time::Duration::from_millis(350));

            let instance = WgpuContext::instance(Some(Box::new(window.clone())));
            let surface = create_surface(&instance, window_handle.as_raw())?;
            let new_context = WgpuContext::new_rejecting_software(
                instance,
                &surface,
                &config,
                self.compositor_gpu,
            )?;
            *gpu_context.borrow_mut() = Some(new_context);
            surface
        } else {
            let ctx_ref = gpu_context.borrow();
            let instance = &ctx_ref.as_ref().unwrap().instance;
            create_surface(instance, window_handle.as_raw())?
        };

        let gpu_context = Rc::clone(gpu_context);
        let ctx_ref = gpu_context.borrow();
        let context = ctx_ref.as_ref().expect("context should exist");

        self.state = RendererState::Released;
        self.atlas.handle_device_lost(context);

        let is_bgr = self.is_bgr;
        *self = Self::new_internal(
            Some(gpu_context.clone()),
            context,
            surface,
            config,
            needs_new_context,
            self.compositor_gpu,
            self.atlas.clone(),
        )?;
        self.set_subpixel_layout(is_bgr);

        log::info!("GPU recovery complete");
        Ok(())
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
struct HeadlessRenderTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl HeadlessRenderTarget {
    fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.texture.width() as i32),
            height: DevicePixels(self.texture.height() as i32),
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub struct WgpuHeadlessRenderer {
    context: WgpuContext,
    core: WgpuRendererCore,
    render_target: Option<HeadlessRenderTarget>,
    observed_error_generation: u64,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl WgpuHeadlessRenderer {
    pub fn new() -> anyhow::Result<Self> {
        let (context, target_format) = WgpuContext::new_headless()?;
        // The device may be shared with earlier renderers; observe only errors raised from
        // here on, including any while this renderer builds its pipelines.
        let observed_error_generation = context.errors().current_generation();
        let atlas = Arc::new(WgpuAtlas::from_context(&context));
        let core = WgpuRendererCore::new(
            &context,
            atlas,
            target_format,
            wgpu::CompositeAlphaMode::Opaque,
        );

        Ok(Self {
            context,
            core,
            render_target: None,
            observed_error_generation,
        })
    }

    fn ensure_render_target(&mut self, size: Size<DevicePixels>) -> anyhow::Result<()> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid headless render target size: {size:?}"
        );
        anyhow::ensure!(
            size.width.0 as u32 <= self.core.max_texture_size
                && size.height.0 as u32 <= self.core.max_texture_size,
            "headless render target size {size:?} exceeds maximum texture dimension {}",
            self.core.max_texture_size
        );
        if self
            .render_target
            .as_ref()
            .is_some_and(|target| target.size() == size)
        {
            return Ok(());
        }

        let texture = self
            .core
            .resources
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("headless_render_target"),
                size: wgpu::Extent3d {
                    width: size.width.0 as u32,
                    height: size.height.0 as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.core.target_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.render_target = Some(HeadlessRenderTarget { texture, view });
        Ok(())
    }

    fn check_gpu_errors(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.context.device_lost(),
            "GPU device was lost during headless rendering"
        );
        if let Some(error) = self
            .context
            .errors()
            .observe_error(&mut self.observed_error_generation)
        {
            anyhow::bail!("GPU error during headless rendering: {error}");
        }
        Ok(())
    }

    fn render(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.check_gpu_errors()?;
        self.ensure_render_target(size)?;
        let view = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?
            .view
            .clone();
        self.core
            .render_frame(scene, &view, size, false, wgpu::Color::BLACK)?;
        Ok(())
    }

    /// Copies the current render target back to the CPU. Dimensions come from the
    /// target texture itself, so the copy can never disagree with what was rendered.
    fn read_image(&mut self) -> anyhow::Result<image::RgbaImage> {
        let target = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?;
        let width = target.texture.width();
        let height = target.texture.height();
        let bytes_per_row = width
            .checked_mul(4)
            .ok_or_else(|| anyhow::anyhow!("Headless render target row size overflowed"))?;
        let padded_bytes_per_row = bytes_per_row
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .ok_or_else(|| anyhow::anyhow!("Headless padded row size overflowed"))?;
        let buffer_size = u64::from(padded_bytes_per_row)
            .checked_mul(u64::from(height))
            .ok_or_else(|| anyhow::anyhow!("Headless readback buffer size overflowed"))?;
        anyhow::ensure!(
            buffer_size <= self.core.resources.device.limits().max_buffer_size,
            "Headless readback buffer size {buffer_size} exceeds maximum buffer size {}",
            self.core.resources.device.limits().max_buffer_size
        );
        let readback_buffer = self
            .core
            .resources
            .device
            .create_buffer(&wgpu::BufferDescriptor {
                label: Some("headless_readback_buffer"),
                size: buffer_size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
        let mut encoder =
            self.core
                .resources
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("headless_readback_encoder"),
                });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self
            .core
            .resources
            .queue
            .submit(std::iter::once(encoder.finish()));
        let (sender, receiver) = std::sync::mpsc::channel();
        readback_buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                if sender.send(result).is_err() {
                    log::error!("Headless readback receiver was dropped before mapping completed");
                }
            });
        self.core
            .resources
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .map_err(|error| anyhow::anyhow!("Failed to wait for headless rendering: {error}"))?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|error| anyhow::anyhow!("Failed to receive headless mapping result: {error}"))?
            .map_err(|error| anyhow::anyhow!("Failed to map headless readback buffer: {error}"))?;
        self.check_gpu_errors()?;

        let mapped_data = readback_buffer.slice(..).get_mapped_range()?;
        let pixel_capacity = usize::try_from(u64::from(bytes_per_row) * u64::from(height))
            .map_err(|_| anyhow::anyhow!("Headless image size exceeds addressable memory"))?;
        let mut pixels = Vec::with_capacity(pixel_capacity);
        for row in mapped_data
            .chunks_exact(padded_bytes_per_row as usize)
            .take(height as usize)
        {
            pixels.extend_from_slice(&row[..bytes_per_row as usize]);
        }
        drop(mapped_data);
        readback_buffer.unmap();

        if self.core.target_format == wgpu::TextureFormat::Bgra8Unorm {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }

        image::RgbaImage::from_raw(width, height, pixels)
            .ok_or_else(|| anyhow::anyhow!("Failed to create image from headless pixel data"))
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl gpui::PlatformHeadlessRenderer for WgpuHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<image::RgbaImage> {
        self.render(scene, size)?;
        self.read_image()
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.render(scene, size)
    }

    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        self.core.atlas.clone()
    }
}

/// How one quad of the frame is drawn, decided once on the CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuadKind {
    /// Gradient or patterned background (with or without a border or radius):
    /// the general shader, which evaluates the background switch per pixel.
    General,
    /// A flat opaque fill with no border and no corner radius. Its bounds are
    /// replaced with `bounds ∩ content_mask`, so only the visible part is
    /// rasterized, and it is drawn by the no-blend pipeline: `over` with alpha
    /// 1 replaces the destination, so the result is identical.
    Solid,
    /// The same plain shape with alpha < 1. It still has to blend, so it uses
    /// the same cheap shader with blending enabled; for a flat colour the
    /// general shader reduces to exactly that.
    SolidBlended,
    /// A rounded quad with a solid background and no border widths. It is drawn
    /// by the rounded solid shader, which is the general shader's borderless
    /// path without the background switch, but it keeps the geometry-preserving
    /// cover cut of `General` because its rounded edge is part of what it paints.
    RoundedSolid,
    /// A quad with a solid background and at least one non-zero border width
    /// (with or without corner radii). It is drawn by the bordered shader,
    /// which takes the solid background as one varying and runs the same
    /// border/dash shape code as `General` without the background switch. Its
    /// geometry is kept whole like `RoundedSolid`'s, because the ring, the
    /// rounded edge and the border-only cut all depend on the original bounds.
    BorderSolid,
    /// Nothing of it is drawn: it falls outside its content mask, or a later
    /// opaque quad covers all of it.
    Hidden,
}

/// What the fragment stage has to do for a quad, decided from its shape alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuadClass {
    /// Flat opaque colour, no border, no corner radius.
    Plain,
    /// Flat colour with alpha < 1, no border, no corner radius.
    Translucent,
    /// Flat solid colour with rounded corners and no border.
    Rounded,
    /// At least one non-zero border width. Decided after the background check,
    /// so a `Bordered` quad always has a solid background (a bordered gradient
    /// is classified as `Gradient`).
    Bordered,
    /// Gradient or pattern fill: the colour varies inside the quad.
    Gradient,
}

impl QuadClass {
    /// Whether the quad may only be drawn by the general shader.
    fn is_complex(self) -> bool {
        matches!(
            self,
            QuadClass::Rounded | QuadClass::Bordered | QuadClass::Gradient
        )
    }
}

/// `as_solid` is `None` for a gradient or a pattern.
fn quad_class(quad: &Quad) -> QuadClass {
    let Some(solid) = quad.background.as_solid() else {
        return QuadClass::Gradient;
    };
    let unrounded = quad.corner_radii.top_left.0 == 0.0
        && quad.corner_radii.top_right.0 == 0.0
        && quad.corner_radii.bottom_left.0 == 0.0
        && quad.corner_radii.bottom_right.0 == 0.0;
    let borderless = quad.border_widths.top.0 == 0.0
        && quad.border_widths.right.0 == 0.0
        && quad.border_widths.bottom.0 == 0.0
        && quad.border_widths.left.0 == 0.0;
    if !borderless {
        return QuadClass::Bordered;
    }
    if !unrounded {
        return QuadClass::Rounded;
    }
    if solid.a >= 1.0 {
        QuadClass::Plain
    } else {
        QuadClass::Translucent
    }
}

/// The pixel rectangle a content mask lets through, expanded outwards to whole
/// pixels (a partially covered pixel still runs its fragment) and clamped to the
/// target. `None` when the mask misses the target entirely.
///
/// `set_scissor_rect` and the shader's mask test clip to the same rectangle, so
/// using the latter as the former cannot change a single pixel: the scissor
/// only stops the rasterizer from shading pixels the shader would discard.
fn scissor_for(mask: &Bounds<ScaledPixels>, target: Size<DevicePixels>) -> Option<[u32; 4]> {
    let left = mask.origin.x.0.floor().max(0.0);
    let top = mask.origin.y.0.floor().max(0.0);
    let right = (mask.origin.x.0 + mask.size.width.0)
        .ceil()
        .min(target.width.0 as f32);
    let bottom = (mask.origin.y.0 + mask.size.height.0)
        .ceil()
        .min(target.height.0 as f32);
    if right <= left || bottom <= top {
        return None;
    }
    Some([
        left as u32,
        top as u32,
        (right - left) as u32,
        (bottom - top) as u32,
    ])
}

/// The quads of one frame after classification, clipping and splitting, plus
/// the instance range each *scene* quad was expanded into. A flat quad can
/// become up to four instances when a later opaque quad or sprite covers part
/// of it, and none at all when nothing of it can reach the target.
#[derive(Default)]
struct PreparedQuads {
    quads: Vec<Quad>,
    kinds: Vec<QuadKind>,
    ranges: Vec<Range<u32>>,
}

/// The rectangle a quad fills with an opaque colour, if it has one.
///
/// A plain fill reaches every pixel of its (mask-clipped) bounds. A rounded one
/// is only fully opaque inside its corner radius: outside that the edge is an
/// antialiasing ramp, half a pixel wide on the straight edges and wider around
/// the corners. Insetting by `radius + 1` therefore leaves both the rounded
/// corners and the ramp untouched, which is conservative: the rest of the quad
/// is still drawn as before, only its interior may be treated as a cover.
///
/// A border does not weaken the cover. The shader paints the background first
/// and then the border ring over it (`fs_quad` returns `blend_color(background,
/// 1.0)` everywhere inside the inner edge), so an opaque background makes the
/// whole quad opaque — the ring is opaque even where a dashed border lets the
/// background show through. The border only grows inwards from the same
/// antialiased outer edge, which the inset already excludes, so `radius + 1`
/// is enough with or without one. This matters on device: a settings panel or a
/// dialog (`bg(panel).rounded().border_1()`) is exactly such a quad, and while
/// it was rejected as a cover the body and the scrim underneath it were painted
/// and then overwritten.
fn opaque_rect(quad: &Quad) -> Option<Bounds<ScaledPixels>> {
    let color = quad.background.as_solid()?;
    if color.a < 1.0 {
        return None;
    }
    let radius = quad
        .corner_radii
        .top_left
        .0
        .max(quad.corner_radii.top_right.0)
        .max(quad.corner_radii.bottom_left.0)
        .max(quad.corner_radii.bottom_right.0);
    let inset = if radius > 0.0 { radius + 1.0 } else { 0.0 };
    let width = quad.bounds.size.width.0 - 2.0 * inset;
    let height = quad.bounds.size.height.0 - 2.0 * inset;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    // Outside its content mask the quad paints nothing, so the part of its
    // interior that is masked away cannot cover anything either.
    let rect = Bounds {
        origin: Point {
            x: (quad.bounds.origin.x.0 + inset).into(),
            y: (quad.bounds.origin.y.0 + inset).into(),
        },
        size: Size {
            width: width.into(),
            height: height.into(),
        },
    }
    .intersect(&quad.content_mask.bounds);
    if rect.size.width.0 <= 0.0 || rect.size.height.0 <= 0.0 {
        return None;
    }
    Some(rect)
}

fn quad_area(bounds: &Bounds<ScaledPixels>) -> f32 {
    bounds.size.width.0.max(0.0) * bounds.size.height.0.max(0.0)
}

/// The cover to cut around when a quad has both a later opaque quad and a later
/// opaque sprite behind it: the larger of the two. One hole is enough to bound
/// the piece count, and the other cover is simply not cut around.
fn bigger_cover(
    quad: Option<Bounds<ScaledPixels>>,
    sprite: Option<Bounds<ScaledPixels>>,
) -> Option<Bounds<ScaledPixels>> {
    match (quad, sprite) {
        (Some(quad), Some(sprite)) => Some(if quad_area(&sprite) > quad_area(&quad) {
            sprite
        } else {
            quad
        }),
        (quad, sprite) => quad.or(sprite),
    }
}

/// A rectangle a sprite paints with a fully opaque colour in every pixel, in
/// the draw order of the sprite that owns it.
struct SpriteCover {
    /// Quads and sprites compare by the same draw order, and a quad sorts before
    /// a sprite of the same order, so `order >= quad.order` means "drawn later".
    order: u32,
    rect: Bounds<ScaledPixels>,
}

/// The rectangle a sprite paints with one fully opaque colour, if it has one.
///
/// `fs_poly_sprite` multiplies the sampled colour by
/// `opacity * saturate(0.5 - distance)`, so a fragment is fully opaque only
/// where the signed distance is at most -0.5: one pixel inside the straight
/// edges and `radius + 1` inside a rounded corner. Insetting by that much
/// therefore leaves both the antialiasing ramp and the rounded corners to the
/// blended draw, and everything inside the rectangle replaces the destination.
///
/// `opacity < 1` never reaches a factor of one, and a tile with a translucent
/// texel blends whatever lies underneath back in, so neither can cover a fill.
fn sprite_interior(
    bounds: &Bounds<ScaledPixels>,
    corner_radii: &Corners<ScaledPixels>,
    opacity: f32,
    content_mask: &Bounds<ScaledPixels>,
) -> Option<Bounds<ScaledPixels>> {
    if opacity < 1.0 {
        return None;
    }
    let radius = corner_radii
        .top_left
        .0
        .max(corner_radii.top_right.0)
        .max(corner_radii.bottom_left.0)
        .max(corner_radii.bottom_right.0)
        .max(0.0);
    let inset = radius + 1.0;
    let width = bounds.size.width.0 - 2.0 * inset;
    let height = bounds.size.height.0 - 2.0 * inset;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    // Outside its content mask the sprite paints nothing, so the masked-away
    // part of its interior covers nothing either.
    let rect = Bounds {
        origin: Point {
            x: (bounds.origin.x.0 + inset).into(),
            y: (bounds.origin.y.0 + inset).into(),
        },
        size: Size {
            width: width.into(),
            height: height.into(),
        },
    }
    .intersect(content_mask);
    if rect.size.width.0 <= 0.0 || rect.size.height.0 <= 0.0 {
        return None;
    }
    Some(rect)
}

/// The covers of every sprite of the scene whose atlas tile is fully opaque,
/// sorted by draw order.
fn sprite_covers(scene: &Scene, atlas: &WgpuAtlas, covers: &mut Vec<SpriteCover>) {
    covers.clear();
    for sprite in &scene.polychrome_sprites {
        if !atlas.tile_is_opaque(sprite.tile) {
            continue;
        }
        let Some(rect) = sprite_interior(
            &sprite.bounds,
            &sprite.corner_radii,
            sprite.opacity,
            &sprite.content_mask.bounds,
        ) else {
            continue;
        };
        covers.push(SpriteCover {
            order: sprite.order,
            rect,
        });
    }
}

/// Whether the two rectangles share any area.
fn overlaps(a: &Bounds<ScaledPixels>, b: &Bounds<ScaledPixels>) -> bool {
    let left = a.origin.x.0.max(b.origin.x.0);
    let top = a.origin.y.0.max(b.origin.y.0);
    let right = (a.origin.x.0 + a.size.width.0).min(b.origin.x.0 + b.size.width.0);
    let bottom = (a.origin.y.0 + a.size.height.0).min(b.origin.y.0 + b.size.height.0);
    right > left && bottom > top
}

/// `bounds` minus `cover`, as the rectangles that remain. The pieces do not
/// overlap, so drawing all of them paints exactly the part of `bounds` the
/// cover does not reach.
fn subtract(
    bounds: &Bounds<ScaledPixels>,
    cover: &Bounds<ScaledPixels>,
) -> SmallVec<[Bounds<ScaledPixels>; 4]> {
    let x0 = bounds.origin.x.0;
    let y0 = bounds.origin.y.0;
    let x1 = x0 + bounds.size.width.0;
    let y1 = y0 + bounds.size.height.0;
    let cx0 = cover.origin.x.0;
    let cy0 = cover.origin.y.0;
    let cx1 = cx0 + cover.size.width.0;
    let cy1 = cy0 + cover.size.height.0;
    // Only the part of the cover inside the quad can be cut away.
    let (kx0, ky0, kx1, ky1) = (cx0.max(x0), cy0.max(y0), cx1.min(x1), cy1.min(y1));
    if kx1 <= kx0 || ky1 <= ky0 {
        let mut pieces = SmallVec::new();
        pieces.push(*bounds);
        return pieces;
    }

    // Four bands at most, so they stay inline instead of allocating.
    let mut pieces = SmallVec::<[Bounds<ScaledPixels>; 4]>::new();
    let mut push = |px0: f32, py0: f32, px1: f32, py1: f32| {
        if px1 > px0 && py1 > py0 {
            pieces.push(Bounds {
                origin: Point {
                    x: px0.into(),
                    y: py0.into(),
                },
                size: Size {
                    width: (px1 - px0).into(),
                    height: (py1 - py0).into(),
                },
            });
        }
    };
    push(x0, y0, kx0, y1);
    push(kx1, y0, x1, y1);
    push(kx0, y0, kx1, ky0);
    push(kx0, ky1, kx1, y1);
    pieces
}

/// The interior a border-only quad cannot paint, or `None` when the quad is
/// not one.
///
/// A border is painted as a quad the size of the element whose background is
/// fully transparent: only the ring between the outer edge and the inner edge
/// can change a pixel. Cutting the quad into the four bands around [`hole`]
/// therefore cannot change a pixel, because the shader keeps the original
/// bounds, radii and border widths in every band and the band's content mask
/// clips rasterization to the band.
///
/// The inset is chosen so that every point of the hole is at least one pixel
/// inside the inner edge of the border, where the shader returns the
/// transparent background before it ever looks at the border. A hole corner is
/// `sqrt(2) * |radius - inset|` from the corner circle's centre; when the inner
/// edge has a rounded part (`radius > border`) keeping that corner inside it
/// allows a much smaller inset than pushing it outside the outer edge, which is
/// the only option for a border at least as thick as its radius.
fn border_hole(quad: &Quad) -> Option<Bounds<ScaledPixels>> {
    let background = quad.background.as_solid()?;
    // A background with any opacity paints the interior on its own, so cutting
    // it away would change the frame.
    if background.a != 0.0 {
        return None;
    }
    let border = quad
        .border_widths
        .top
        .0
        .max(quad.border_widths.right.0)
        .max(quad.border_widths.bottom.0)
        .max(quad.border_widths.left.0);
    if border <= 0.0 {
        return None;
    }
    let radius = quad
        .corner_radii
        .top_left
        .0
        .max(quad.corner_radii.top_right.0)
        .max(quad.corner_radii.bottom_left.0)
        .max(quad.corner_radii.bottom_right.0)
        .max(0.0);
    // One pixel of slack over the shader's half-pixel antialiasing ramp, so
    // floating-point error cannot move a half-covered pixel into the hole.
    const MARGIN: f32 = 1.0;
    let inner_radius = radius - border;
    let inset = if inner_radius > MARGIN {
        (radius - (inner_radius - MARGIN) / std::f32::consts::SQRT_2).max(border + MARGIN)
    } else {
        (radius + (radius + MARGIN) / std::f32::consts::SQRT_2).max(border + MARGIN)
    };
    let width = quad.bounds.size.width.0 - 2.0 * inset;
    let height = quad.bounds.size.height.0 - 2.0 * inset;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(Bounds {
        origin: Point {
            x: (quad.bounds.origin.x.0 + inset).into(),
            y: (quad.bounds.origin.y.0 + inset).into(),
        },
        size: Size {
            width: width.into(),
            height: height.into(),
        },
    })
}

/// Classifies every quad of `scene`, clips the plain ones to their content
/// mask, cuts them around the later opaque quads and opaque sprites that cover
/// part of them and drops the parts that cannot change a pixel. Writes the
/// instance data to upload plus the instance range of every scene quad into
/// `scratch.prepared`, so the draw loop can map a batch of scene quads onto its
/// instances. Every intermediate vector lives in `scratch` and is reused.
fn prepare_quads_into(scene: &Scene, sprite_covers: &[SpriteCover], scratch: &mut FrameScratch) {
    let quads = &mut scratch.work_quads;
    quads.clear();
    let kinds = &mut scratch.work_kinds;
    kinds.clear();
    for quad in &scene.quads {
        let class = quad_class(quad);
        if class.is_complex() {
            quads.push(*quad);
            kinds.push(match class {
                QuadClass::Rounded => QuadKind::RoundedSolid,
                QuadClass::Bordered => QuadKind::BorderSolid,
                _ => QuadKind::General,
            });
            continue;
        }

        // A filled axis-aligned rectangle is the one primitive where clipping
        // the geometry to the mask is exact: no radius and no border means the
        // colour of every pixel depends only on `bounds`.
        let visible = quad.bounds.intersect(&quad.content_mask.bounds);
        if visible.size.width.0 <= 0.0 || visible.size.height.0 <= 0.0 {
            quads.push(*quad);
            kinds.push(QuadKind::Hidden);
            continue;
        }
        let mut clipped = *quad;
        clipped.bounds = visible;
        quads.push(clipped);
        kinds.push(match class {
            QuadClass::Plain => QuadKind::Solid,
            QuadClass::Translucent => QuadKind::SolidBlended,
            _ => unreachable!("complex quads are handled above"),
        });
    }

    // What each quad fills completely, in draw order: only such a rect can
    // make an earlier quad's pixels dead, and only a rect that comes later can.
    let cover_rects = &mut scratch.cover_rects;
    cover_rects.clear();
    cover_rects.extend(quads.iter().map(opaque_rect));

    // The biggest cover *after* each quad, built in one reverse pass. Following
    // only the biggest one bounds both the work per quad and the number of
    // pieces, and a screen is normally dominated by one panel over one
    // background. Cutting around a smaller cover as well would save more but
    // nothing here can change correctness: a quad is only ever cut around a
    // rect that is fully opaque later in the same frame.
    //
    // Sprites contribute a second kind of cover. An image tile whose pixels are
    // all opaque replaces every pixel of its interior (`sprite_interior`), so
    // the fills underneath it are dead: on a photo bubble that is the bubble
    // colour and, for the largest photo, the chat background, one full tile
    // each per frame. The cut is invisible because it lies inside the sprite's
    // own opaque interior, which is painted after the quad.
    let quad_covers_after = &mut scratch.quad_covers_after;
    quad_covers_after.clear();
    quad_covers_after.resize(quads.len(), None);
    let sprite_cover_after = &mut scratch.sprite_cover_after;
    sprite_cover_after.clear();
    sprite_cover_after.resize(quads.len(), None);
    let mut largest_quad: Option<Bounds<ScaledPixels>> = None;
    let mut largest_sprite: Option<Bounds<ScaledPixels>> = None;
    // `quads` and `scene.polychrome_sprites` are both sorted by draw order, so
    // one backwards sweep over the quads finds every sprite drawn after each of
    // them without a per-quad search.
    let mut cover_index = sprite_covers.len();
    for index in (0..quads.len()).rev() {
        let order = quads[index].order;
        while cover_index > 0 && sprite_covers[cover_index - 1].order >= order {
            cover_index -= 1;
            let rect = sprite_covers[cover_index].rect;
            if largest_sprite.map_or(true, |best| quad_area(&rect) > quad_area(&best)) {
                largest_sprite = Some(rect);
            }
        }
        quad_covers_after[index] = largest_quad;
        sprite_cover_after[index] = largest_sprite;
        if let Some(rect) = cover_rects[index] {
            if largest_quad.map_or(true, |best| quad_area(&rect) > quad_area(&best)) {
                largest_quad = Some(rect);
            }
        }
    }

    let prepared = &mut scratch.prepared;
    prepared.quads.clear();
    prepared.kinds.clear();
    prepared.ranges.clear();
    prepared.quads.reserve(quads.len());
    prepared.kinds.reserve(quads.len());
    prepared.ranges.reserve(quads.len());
    for index in 0..quads.len() {
        let kind = kinds[index];
        let start = prepared.quads.len() as u32;
        if kind == QuadKind::Hidden {
            prepared.ranges.push(start..start);
            continue;
        }
        let mut instance = quads[index];
        let bounds = instance.bounds;
        let sprite_cover = sprite_cover_after[index].filter(|cover| overlaps(&bounds, cover));

        // Tamuco: a rounded, bordered or gradient quad is left whole by the
        // flat cut below, because its edge is part of what it paints. It can
        // still lose the pixels any later opaque fill repaints: a sprite
        // (`sprite_cover`) or another quad (`quad_covers_after`). The cover
        // rect is painted in full after this quad, so those pixels are dead
        // even under the border ring and the antialiasing ramp, while every
        // band keeps the original bounds, radii, border widths and gradient,
        // which makes the shader compute the same signed distances. Only the
        // content mask changes, and the existing mask→scissor path turns it
        // into one scissor per band.
        // A rounded or bordered solid shares this branch: its edge (and its
        // border ring) is part of what it paints, so its bounds must stay whole
        // like a gradient quad's.
        if matches!(
            kind,
            QuadKind::General | QuadKind::RoundedSolid | QuadKind::BorderSolid
        ) {
            // A border-only quad paints only the ring around its edge, so its
            // interior is dead on its own: every band keeps the original
            // bounds, radii and border widths, so the shader computes the same
            // signed distances; only the content mask changes, which the
            // existing mask→scissor path uses to stop the rasterizer on the
            // band.
            let hole = border_hole(&instance);
            let pieces = match hole {
                Some(hole) => subtract(&bounds, &hole),
                None => {
                    let mut pieces = SmallVec::new();
                    pieces.push(bounds);
                    pieces
                }
            };
            // The same "larger of the two covers" rule as a flat quad keeps
            // the band count bounded.
            let cover = bigger_cover(quad_covers_after[index], sprite_cover);
            for piece in pieces {
                let visible = piece.intersect(&instance.content_mask.bounds);
                let bands = match cover {
                    Some(cover) if overlaps(&visible, &cover) => subtract(&visible, &cover),
                    _ => {
                        let mut bands = SmallVec::new();
                        bands.push(visible);
                        bands
                    }
                };
                for band in bands {
                    if band.size.width.0 <= 0.0 || band.size.height.0 <= 0.0 {
                        continue;
                    }
                    let mut banded = instance;
                    banded.content_mask.bounds = band;
                    prepared.quads.push(banded);
                    prepared.kinds.push(kind);
                }
            }
            prepared.ranges.push(start..prepared.quads.len() as u32);
            continue;
        }

        // A flat quad is hard-edged and a single colour, so cutting it into
        // rectangles cannot show a seam. The bigger of the two kinds of cover
        // is subtracted: one hole is enough to bound the piece count, and the
        // other cover is simply not cut around. A quad the cover contains
        // entirely produces no piece at all, which is the same as dropping it:
        // the later opaque fill replaces every pixel of it.
        let cover = bigger_cover(quad_covers_after[index], sprite_cover);
        let pieces = match cover {
            Some(cover) if overlaps(&bounds, &cover) => subtract(&bounds, &cover),
            _ => {
                let mut pieces = SmallVec::new();
                pieces.push(bounds);
                pieces
            }
        };

        for piece in pieces {
            instance.bounds = piece;
            prepared.quads.push(instance);
            prepared.kinds.push(kind);
        }
        prepared.ranges.push(start..prepared.quads.len() as u32);
    }
}

/// Test-only shorthand: prepare a scene into fresh scratch and return the
/// prepared quads.
#[cfg(test)]
fn prepare_quads(scene: &Scene, sprite_covers: &[SpriteCover]) -> PreparedQuads {
    let mut scratch = FrameScratch::default();
    prepare_quads_into(scene, sprite_covers, &mut scratch);
    scratch.prepared
}

/// The instances a batch of scene quads expanded into. Batches are ranges over
/// `scene.quads`, whose instance ranges are contiguous and in the same order.
fn quad_instance_range(ranges: &[Range<u32>], range: Range<usize>) -> Range<usize> {
    if range.is_empty() {
        return 0..0;
    }
    ranges[range.start].start as usize..ranges[range.end - 1].end as usize
}

fn instance_range(range: Range<usize>) -> Range<u32> {
    range.start as u32..range.end as u32
}

/// The content mask of every sprite of one kind, in instance order, so the draw
/// loop can scissor each sprite to the rectangle its fragment stage keeps.
fn sprite_masks<T>(
    sprites: &[T],
    mask: impl Fn(&T) -> Bounds<ScaledPixels>,
    masks: &mut Vec<Bounds<ScaledPixels>>,
) {
    masks.clear();
    masks.extend(sprites.iter().map(|sprite| mask(sprite)));
}

/// Calls `draw` for each contiguous run of instances that share one scissor
/// rectangle, with the range of instance indices the run covers. `None` means
/// the mask misses the target, so the whole run has nothing to draw.
///
/// The runs are reported through a callback rather than collected, so the
/// sprite batch loop draws them without allocating per batch; the split rule
/// still lives here only, and the test exercises the function the renderer
/// calls.
fn for_each_scissor_run(
    masks: &[Bounds<ScaledPixels>],
    range: Range<usize>,
    target: Size<DevicePixels>,
    mut draw: impl FnMut(Option<[u32; 4]>, Range<usize>),
) {
    let scissor_at = |index: usize| masks.get(index).and_then(|mask| scissor_for(mask, target));
    if range.is_empty() {
        return;
    }
    let mut run_scissor = scissor_at(range.start);
    let mut run_start = range.start;
    for index in range.start + 1..range.end {
        let scissor = scissor_at(index);
        if scissor == run_scissor {
            continue;
        }
        draw(run_scissor, run_start..index);
        run_scissor = scissor;
        run_start = index;
    }
    draw(run_scissor, run_start..range.end);
}

/// Whether `bounds` contains the whole render target, whose origin is zero.
fn covers_target(bounds: &Bounds<ScaledPixels>, target: Size<DevicePixels>) -> bool {
    bounds.origin.x.0 <= 0.0
        && bounds.origin.y.0 <= 0.0
        && bounds.origin.x.0 + bounds.size.width.0 >= target.width.0 as f32
        && bounds.origin.y.0 + bounds.size.height.0 >= target.height.0 as f32
}

/// The bottom-most paint of the frame, when the render pass clear can replace
/// it: a plain opaque quad that covers the whole target and is drawn before
/// everything else.
///
/// `fs_quad_solid` writes the same `hsla_to_rgba(solid)` to every pixel of such
/// a quad, and the pixels outside its content mask are never painted, so a
/// pass that clears to that colour and draws the rest of the scene unchanged
/// produces the same frame. Replacing it saves one fill of the whole window,
/// which is the largest single fill a frame has.
///
/// The first batch of a scene has the smallest `(order, kind)` of the frame and
/// batches are ranges over the matching array, so a first `Quads(0..n)` batch
/// means `scene.quads[0]` is the first draw of the frame.
fn root_fill(scene: &Scene, target: Size<DevicePixels>, allow: bool) -> Option<Hsla> {
    root_fill_in_batch(scene, scene.batches().next().as_ref(), target, allow)
}

/// [`root_fill`] with the scene's first batch already computed, so the frame
/// loop does not walk the batch iterator a second time.
fn root_fill_in_batch(
    scene: &Scene,
    first_batch: Option<&PrimitiveBatch>,
    target: Size<DevicePixels>,
    allow: bool,
) -> Option<Hsla> {
    if !allow {
        return None;
    }
    match first_batch {
        Some(PrimitiveBatch::Quads(range)) if range.start == 0 => {}
        _ => return None,
    }
    let quad = scene.quads.first()?;
    // `Plain` is the flat opaque case: solid background, alpha 1, no border and
    // no corner radius, so every pixel of it receives the same opaque colour.
    if quad_class(quad) != QuadClass::Plain {
        return None;
    }
    if !covers_target(&quad.bounds, target) || !covers_target(&quad.content_mask.bounds, target) {
        return None;
    }
    quad.background.as_solid()
}

/// The `wgpu::Color` that makes a clear leave the bytes `fs_quad_solid` writes
/// for `hsla`.
///
/// The shader returns `hsla_to_rgba(solid)` (the multiply in `blend_color` is
/// by an alpha of one, which leaves the colour unchanged) and the target stores
/// it as an 8-bit unorm. `Rgba::from(Hsla)` is the same arithmetic in the same
/// `f32` order, so both produce the same float; the clear value is passed as
/// `byte / 255`, which converts back to exactly that byte, instead of a nearby
/// float of the driver's choosing.
fn clear_color(hsla: Hsla) -> wgpu::Color {
    let rgba = Rgba::from(hsla);
    let unorm = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8;
    let channel = |value: f32| f64::from(unorm(value)) / 255.0;
    wgpu::Color {
        r: channel(rgba.r),
        g: channel(rgba.g),
        b: channel(rgba.b),
        a: channel(rgba.a),
    }
}

/// Removes the instances of the first scene quad and shifts every later range
/// down, so the remaining quads keep their order relative to each other.
/// Returns how many instances were removed.
fn drop_first_quad(prepared: &mut PreparedQuads) -> u32 {
    let dropped = prepared.ranges[0].end;
    debug_assert_eq!(prepared.ranges[0].start, 0, "the first quad is first");
    prepared.quads.drain(..dropped as usize);
    prepared.kinds.drain(..dropped as usize);
    for range in &mut prepared.ranges {
        // The dropped range shrinks to `0..0`; every later one starts at or
        // after it.
        range.start = range.start.saturating_sub(dropped);
        range.end = range.end.saturating_sub(dropped);
    }
    dropped
}

#[cfg(not(target_family = "wasm"))]
fn create_surface(
    instance: &wgpu::Instance,
    raw_window_handle: raw_window_handle::RawWindowHandle,
) -> anyhow::Result<wgpu::Surface<'static>> {
    unsafe {
        instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                // Fall back to the display handle already provided via InstanceDescriptor::display.
                raw_display_handle: None,
                raw_window_handle,
            })
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

struct RenderingParameters {
    path_sample_count: u32,
    /// Draw path vertices straight into the main render pass instead of
    /// rasterizing them into a full-window intermediate texture. Requires
    /// `path_sample_count == 1`; see `RenderingParameters::new`.
    direct_paths: bool,
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    /// Diagnostic `GPUI_SKIP` switches, see `SkipKinds`.
    skip: SkipKinds,
}

/// Reads an Android system property without a `libc` dependency. `adb shell
/// setprop debug.tamuco.skip quads` sets it on a production device.
#[cfg(target_os = "android")]
fn android_property(name: &str) -> Option<String> {
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int};

    unsafe extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }

    let name = CString::new(name).ok()?;
    // `PROP_VALUE_MAX`, the buffer `__system_property_get` documents.
    let mut value = [0 as c_char; 92];
    let len = unsafe { __system_property_get(name.as_ptr(), value.as_mut_ptr()) };
    if len <= 0 {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(value.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Android has no way to hand an environment variable to a release APK, so the
/// same list can be dropped into a file with `adb push` and read on the next
/// launch.
#[cfg(target_os = "android")]
fn android_skip_file() -> Option<String> {
    const PATHS: [&str; 2] = [
        "/sdcard/Android/data/dev.tamuco.client/files/gpui_skip",
        "/data/local/tmp/tamuco_skip",
    ];
    PATHS
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
}

/// Primitive kinds that `GPUI_SKIP` can leave out of the main pass.
///
/// `probe_scene` says how many pixels each kind covers and `probe_gpu` says how
/// long the frame took; skipping one kind for a launch then turns the pair into
/// a measurement instead of an estimate, without a rebuild per hypothesis.
/// Nothing is drawn for a skipped kind, so the screen is incomplete by design.
#[derive(Default, Clone, Copy)]
struct SkipKinds {
    quads: bool,
    shadows: bool,
    paths: bool,
    sprites: bool,
}

impl SkipKinds {
    /// Environment on desktop, a system property or a file on Android: a
    /// release APK cannot be given an environment variable, but `adb shell
    /// setprop debug.tamuco.skip quads` works without root and a file that
    /// `adb push` drops into the app's own external files directory survives
    /// a restart too.
    fn from_env() -> (Self, &'static str) {
        if let Ok(requested) = std::env::var("GPUI_SKIP") {
            return (Self::parse(&requested), "environment");
        }
        #[cfg(target_os = "android")]
        if let Some(requested) = android_property("debug.tamuco.skip") {
            return (Self::parse(&requested), "system property");
        }
        #[cfg(target_os = "android")]
        if let Some(requested) = android_skip_file() {
            return (Self::parse(&requested), "file");
        }
        (Self::default(), "none")
    }

    fn parse(requested: &str) -> Self {
        let mut skip = Self::default();
        for kind in requested.split(',') {
            match kind.trim() {
                "quads" => skip.quads = true,
                "shadows" => skip.shadows = true,
                "paths" => skip.paths = true,
                "sprites" => skip.sprites = true,
                _ => {}
            }
        }
        skip
    }

    fn describe(self) -> String {
        let mut names = Vec::new();
        if self.quads {
            names.push("quads");
        }
        if self.shadows {
            names.push("shadows");
        }
        if self.paths {
            names.push("paths");
        }
        if self.sprites {
            names.push("sprites");
        }
        if names.is_empty() {
            "none".to_owned()
        } else {
            names.join("+")
        }
    }
}

impl RenderingParameters {
    fn new(adapter: &wgpu::Adapter, surface_format: wgpu::TextureFormat) -> Self {
        use std::env;

        // Tamuco patch: on Android the full-window path intermediate (clear +
        // 4x MSAA resolve + pass break) costs more than the anti-aliasing is
        // worth, so paths are rasterized directly into the main pass at 1x by
        // default. Desktop keeps the upstream behaviour. Both defaults can be
        // overridden for experiments: `GPUI_PATH_SAMPLES=4|2|1` and
        // `GPUI_PATHS_DIRECT=0|1`.
        #[cfg(target_os = "android")]
        let (default_sample_count, default_direct_paths) = (1u32, true);
        #[cfg(not(target_os = "android"))]
        let (default_sample_count, default_direct_paths) = (4u32, false);

        let format_features = adapter.get_texture_format_features(surface_format);
        let requested_samples = env::var("GPUI_PATH_SAMPLES")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(default_sample_count)
            .max(1);
        let mut path_sample_count = requested_samples;
        while path_sample_count > 1
            && !format_features
                .flags
                .sample_count_supported(path_sample_count)
        {
            path_sample_count /= 2;
        }

        // Direct paths require a single-sample target, because the rasterization
        // pipeline is created with `path_sample_count` while the main pass is
        // always 1x.
        let direct_paths = env::var("GPUI_PATHS_DIRECT")
            .ok()
            .and_then(|v| match v.as_str() {
                "0" | "false" => Some(false),
                "1" | "true" => Some(true),
                _ => None,
            })
            .unwrap_or(default_direct_paths);
        let (path_sample_count, direct_paths) = if direct_paths {
            (1, true)
        } else {
            (path_sample_count, false)
        };

        let adapter_info = adapter.get_info();
        let (skip, skip_source) = SkipKinds::from_env();
        log::info!(
            "gpui-wgpu: {} ({:?}), path_sample_count={}, direct_paths={}, skip={} ({})",
            adapter_info.name,
            adapter_info.backend,
            path_sample_count,
            direct_paths,
            skip.describe(),
            skip_source,
        );

        let gamma = env::var("ZED_FONTS_GAMMA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.8_f32)
            .clamp(1.0, 2.2);
        let gamma_ratios = get_gamma_correction_ratios(gamma);

        let grayscale_enhanced_contrast = env::var("ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0_f32)
            .max(0.0);

        let subpixel_enhanced_contrast = env::var("ZED_FONTS_SUBPIXEL_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.5_f32)
            .max(0.0);

        Self {
            path_sample_count,
            direct_paths,
            gamma_ratios,
            grayscale_enhanced_contrast,
            subpixel_enhanced_contrast,
            skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        BorderStyle, ColorSpace, ContentMask, Corners, Edges, Hsla, MonochromeSprite,
        PolychromeSprite, Quad, Shadow, Size, SubpixelSprite, Underline, linear_color_stop,
        linear_gradient,
    };
    #[cfg(target_os = "linux")]
    use gpui::{DevicePixels, PlatformHeadlessRenderer, Scene};

    #[cfg(target_os = "linux")]
    fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(width),
            height: DevicePixels(height),
        }
    }

    #[cfg(target_os = "linux")]
    fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
        let bounds = Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            border_color: color,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        }
    }

    /// Channels are compared with a small tolerance so the assertions hold across
    /// drivers without pinning exact rasterizer output.
    #[cfg(target_os = "linux")]
    fn assert_pixel(image: &image::RgbaImage, x: u32, y: u32, expected: [u8; 4]) {
        let actual = image.get_pixel(x, y).0;
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 3),
            "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
        );
    }

    #[cfg(target_os = "linux")]
    const RED: [u8; 4] = [255, 0, 0, 255];
    #[cfg(target_os = "linux")]
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    #[cfg(target_os = "linux")]
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_draws_quads_with_distinct_colors() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        scene.insert_primitive(solid_quad(32.0, 0.0, 32.0, 32.0, gpui::blue()));
        scene.finish();

        let image = renderer.render_scene_to_image(&scene, device_size(64, 32))?;
        assert_eq!(image.dimensions(), (64, 32));
        assert_pixel(&image, 8, 16, RED);
        assert_pixel(&image, 24, 16, RED);
        assert_pixel(&image, 40, 16, BLUE);
        assert_pixel(&image, 56, 16, BLUE);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_captures_each_requested_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(2.0, 2.0, 4.0, 3.0, gpui::red()));
        scene.finish();

        // 13 px rows are 52 bytes, forcing readback to strip copy-row padding.
        let image = renderer.render_scene_to_image(&scene, device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert_pixel(&image, 0, 0, BLACK);
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 12, 6, BLACK);

        let image = renderer.render_scene_to_image(&scene, device_size(17, 9))?;
        assert_eq!(image.dimensions(), (17, 9));
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 16, 8, BLACK);

        let image = renderer.render_scene_to_image(&Scene::default(), device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert!(image.pixels().all(|pixel| pixel.0 == BLACK));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_reuses_target_for_same_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let target_texture = |renderer: &WgpuHeadlessRenderer| {
            renderer
                .render_target
                .as_ref()
                .map(|target| target.texture.clone())
        };

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        let first = target_texture(&renderer);
        assert!(first.is_some());

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        assert_eq!(target_texture(&renderer), first);

        renderer.render_scene(&Scene::default(), device_size(16, 17))?;
        assert_ne!(target_texture(&renderer), first);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_rejects_invalid_sizes() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let too_large = renderer.core.max_texture_size as i32 + 1;

        for size in [
            device_size(0, 8),
            device_size(8, 0),
            device_size(-1, 8),
            device_size(too_large, 8),
        ] {
            assert!(
                renderer.render_scene(&Scene::default(), size).is_err(),
                "{size:?} should be rejected"
            );
            assert!(
                renderer
                    .render_scene_to_image(&Scene::default(), size)
                    .is_err(),
                "{size:?} should be rejected"
            );
        }

        // Rejection must leave the renderer usable.
        let image = renderer.render_scene_to_image(&Scene::default(), device_size(4, 4))?;
        assert_eq!(image.dimensions(), (4, 4));
        Ok(())
    }

    #[test]
    fn webgl_shader_is_valid_wgsl_without_storage_buffers() {
        assert!(!WEBGL_SHADERS.contains("var<storage"));
        validate_wgsl(WEBGL_SHADERS, naga::valid::Capabilities::empty());
    }

    #[test]
    fn storage_buffer_shader_is_valid_wgsl() {
        validate_wgsl(STORAGE_BUFFER_SHADERS, naga::valid::Capabilities::empty());
    }

    #[test]
    fn subpixel_shader_is_valid_wgsl() {
        validate_wgsl(
            SUBPIXEL_SHADERS,
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }

    fn validate_wgsl(source: &str, capabilities: naga::valid::Capabilities) {
        let module = naga::front::wgsl::parse_str(source).expect("shader should parse");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
            .validate(&module)
            .expect("shader should validate");
    }

    #[test]
    fn webgl_record_sizes_match_shader_word_strides() {
        assert_eq!(std::mem::size_of::<Quad>(), 40 * 4);
        assert_eq!(std::mem::size_of::<Shadow>(), 28 * 4);
        assert_eq!(std::mem::size_of::<PathRasterizationVertex>(), 26 * 4);
        assert_eq!(std::mem::size_of::<PathSprite>(), 4 * 4);
        assert_eq!(std::mem::size_of::<Underline>(), 16 * 4);
        assert_eq!(std::mem::size_of::<MonochromeSprite>(), 28 * 4);
        assert_eq!(std::mem::size_of::<SubpixelSprite>(), 28 * 4);
        assert_eq!(std::mem::size_of::<PolychromeSprite>(), 24 * 4);
    }

    #[test]
    fn webgl_quad_layout_matches_fixed_decoder() {
        let quad = Quad {
            order: 41,
            border_style: BorderStyle::Dashed,
            bounds: Bounds {
                origin: Point {
                    x: 1.0.into(),
                    y: 2.0.into(),
                },
                size: Size {
                    width: 3.0.into(),
                    height: 4.0.into(),
                },
            },
            content_mask: ContentMask {
                bounds: Bounds {
                    origin: Point {
                        x: 5.0.into(),
                        y: 6.0.into(),
                    },
                    size: Size {
                        width: 7.0.into(),
                        height: 8.0.into(),
                    },
                },
            },
            background: linear_gradient(
                11.0,
                linear_color_stop(
                    Hsla {
                        h: 12.0,
                        s: 13.0,
                        l: 14.0,
                        a: 15.0,
                    },
                    16.0,
                ),
                linear_color_stop(
                    Hsla {
                        h: 17.0,
                        s: 18.0,
                        l: 19.0,
                        a: 20.0,
                    },
                    21.0,
                ),
            )
            .color_space(ColorSpace::Oklab),
            border_color: Hsla {
                h: 22.0,
                s: 23.0,
                l: 24.0,
                a: 25.0,
            },
            corner_radii: Corners {
                top_left: 26.0.into(),
                top_right: 27.0.into(),
                bottom_right: 28.0.into(),
                bottom_left: 29.0.into(),
            },
            border_widths: Edges {
                top: 30.0.into(),
                right: 31.0.into(),
                bottom: 32.0.into(),
                left: 33.0.into(),
            },
        };

        let bytes = unsafe { WgpuRendererCore::instance_bytes(std::slice::from_ref(&quad)) };
        let words: &[u32] = bytemuck::cast_slice(bytes);
        assert_eq!(
            words,
            &[
                41,
                1,
                1.0_f32.to_bits(),
                2.0_f32.to_bits(),
                3.0_f32.to_bits(),
                4.0_f32.to_bits(),
                5.0_f32.to_bits(),
                6.0_f32.to_bits(),
                7.0_f32.to_bits(),
                8.0_f32.to_bits(),
                1,
                1,
                0,
                0,
                0,
                0,
                11.0_f32.to_bits(),
                12.0_f32.to_bits(),
                13.0_f32.to_bits(),
                14.0_f32.to_bits(),
                15.0_f32.to_bits(),
                16.0_f32.to_bits(),
                17.0_f32.to_bits(),
                18.0_f32.to_bits(),
                19.0_f32.to_bits(),
                20.0_f32.to_bits(),
                21.0_f32.to_bits(),
                0,
                22.0_f32.to_bits(),
                23.0_f32.to_bits(),
                24.0_f32.to_bits(),
                25.0_f32.to_bits(),
                26.0_f32.to_bits(),
                27.0_f32.to_bits(),
                28.0_f32.to_bits(),
                29.0_f32.to_bits(),
                30.0_f32.to_bits(),
                31.0_f32.to_bits(),
                32.0_f32.to_bits(),
                33.0_f32.to_bits(),
            ]
        );
    }

    /// The scissor must be a superset of the pixels the shader keeps, so it may
    /// only ever be rounded outwards and clamped to the target.
    #[test]
    fn scissor_expands_outwards_and_clamps_to_the_target() {
        let target = Size {
            width: DevicePixels(100),
            height: DevicePixels(100),
        };
        let mask = |x: f32, y: f32, width: f32, height: f32| Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };

        assert_eq!(
            scissor_for(&mask(10.0, 20.0, 30.0, 40.0), target),
            Some([10, 20, 30, 40])
        );
        // A fraction of a pixel still runs its fragment, so the rect grows.
        assert_eq!(
            scissor_for(&mask(1.2, 2.7, 2.5, 0.4), target),
            Some([1, 2, 3, 2])
        );
        // Negative origin and an overhanging far edge.
        assert_eq!(
            scissor_for(&mask(-5.5, -0.5, 20.0, 20.0), target),
            Some([0, 0, 15, 20])
        );
        assert_eq!(
            scissor_for(&mask(90.0, 90.0, 40.0, 40.0), target),
            Some([90, 90, 10, 10])
        );
        // Nothing of the mask falls inside the target: the shader would discard
        // every pixel of the quad, so there is no rect to draw.
        assert_eq!(scissor_for(&mask(100.0, 0.0, 10.0, 10.0), target), None);
        assert_eq!(scissor_for(&mask(-10.0, 0.0, 10.0, 10.0), target), None);
        assert_eq!(scissor_for(&mask(0.0, 0.0, 0.0, 10.0), target), None);
    }

    /// A sprite batch is one draw per scissor, so the runs have to cover the
    /// instances exactly once and keep their order. This is the function
    /// `draw_sprites` drives its draws with.
    #[test]
    fn sprite_runs_split_on_the_shared_scissor() {
        let target = Size {
            width: DevicePixels(100),
            height: DevicePixels(100),
        };
        let mask = |y: f32, height: f32| Bounds {
            origin: Point {
                x: 0.0.into(),
                y: y.into(),
            },
            size: Size {
                width: 100.0.into(),
                height: height.into(),
            },
        };
        let runs = |masks: &[Bounds<ScaledPixels>], range: Range<usize>| {
            let mut runs: Vec<(Option<[u32; 4]>, Range<usize>)> = Vec::new();
            for_each_scissor_run(masks, range, target, |scissor, run| {
                runs.push((scissor, run));
            });
            runs
        };
        // Photos of one scroll view share a mask; a photo in a different pane
        // does not, and a fully clipped one draws nothing.
        let masks = [
            mask(0.0, 50.0),
            mask(0.0, 50.0),
            mask(10.0, 50.0),
            mask(0.0, 0.0),
            mask(20.0, 80.0),
        ];
        assert_eq!(
            runs(&masks, 0..5),
            vec![
                (Some([0, 0, 100, 50]), 0..2),
                (Some([0, 10, 100, 50]), 2..3),
                (None, 3..4),
                (Some([0, 20, 100, 80]), 4..5),
            ]
        );
        // A subrange only covers its own instances.
        assert_eq!(
            runs(&masks, 2..4),
            vec![(Some([0, 10, 100, 50]), 2..3), (None, 3..4)]
        );
        // An empty range reports no run at all, so an empty batch never draws.
        assert!(runs(&masks, 3..3).is_empty());
        // A single instance is one run covering just it.
        assert_eq!(runs(&masks, 1..2), vec![(Some([0, 0, 100, 50]), 1..2)]);
    }

    /// Cutting a quad around a later opaque fill must keep exactly the area the
    /// fill does not reach: no piece may overlap the cover, and the pieces must
    /// not overlap each other, or a translucent quad would double-blend.
    #[test]
    fn subtract_keeps_everything_outside_the_cover() {
        let bounds = |x: f32, y: f32, width: f32, height: f32| Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        let full = bounds(0.0, 0.0, 100.0, 100.0);

        // A cover that contains the quad leaves nothing to draw.
        assert!(subtract(&full, &bounds(-10.0, -10.0, 200.0, 200.0)).is_empty());
        assert!(subtract(&full, &full).is_empty());

        // A cover that misses the quad leaves it whole.
        assert_eq!(
            subtract(&full, &bounds(200.0, 0.0, 10.0, 10.0)).as_slice(),
            &[full]
        );

        // A cover in the middle leaves a ring, split into four rectangles.
        let pieces = subtract(&full, &bounds(20.0, 30.0, 40.0, 20.0));
        assert_eq!(pieces.len(), 4);
        let total: f32 = pieces.iter().map(|piece| quad_area(piece)).sum();
        assert!((total - (quad_area(&full) - 40.0 * 20.0)).abs() < 0.01);
        for (index, piece) in pieces.iter().enumerate() {
            assert!(!overlaps(piece, &bounds(20.0, 30.0, 40.0, 20.0)));
            for other in &pieces[index + 1..] {
                assert!(!overlaps(piece, other));
            }
        }

        // A cover against one edge leaves one.
        let pieces = subtract(&full, &bounds(0.0, 0.0, 100.0, 25.0));
        assert_eq!(pieces.len(), 1);
        assert!((quad_area(&pieces[0]) - 75.0 * 100.0).abs() < 0.01);
    }

    /// Only a quad whose own pixels are fully opaque can hide an earlier quad,
    /// and a rounded one only does so inside its corner radius.
    #[test]
    fn opaque_rects_are_conservative() {
        let solid_quad = |color: gpui::Hsla| {
            let bounds = Bounds {
                origin: Point {
                    x: 0.0.into(),
                    y: 0.0.into(),
                },
                size: Size {
                    width: 100.0.into(),
                    height: 100.0.into(),
                },
            };
            Quad {
                order: 0,
                border_style: BorderStyle::Solid,
                bounds,
                content_mask: ContentMask { bounds },
                background: color.into(),
                border_color: color,
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
            }
        };

        // Plain opaque: the whole quad.
        let plain = solid_quad(gpui::red());
        assert_eq!(
            opaque_rect(&plain).map(|rect| quad_area(&rect)),
            Some(10_000.0)
        );

        // Translucent: never a cover, since what is underneath shows through.
        assert!(
            opaque_rect(&solid_quad(gpui::Hsla {
                a: 0.5,
                ..gpui::red()
            }))
            .is_none()
        );

        // Rounded: only the interior, inset by the radius plus one pixel of
        // antialiasing ramp.
        let mut rounded = solid_quad(gpui::red());
        rounded.corner_radii = Corners {
            top_left: 10.0.into(),
            top_right: 10.0.into(),
            bottom_left: 10.0.into(),
            bottom_right: 10.0.into(),
        };
        let rect = opaque_rect(&rounded).expect("a rounded opaque quad has an interior");
        assert_eq!(quad_area(&rect), 78.0 * 78.0);

        // A border does not change the outer edge: the border grows inwards and
        // the background is painted under it, so the interior stays the same.
        let mut bordered = rounded;
        bordered.border_widths = Edges {
            top: 2.0.into(),
            right: 2.0.into(),
            bottom: 2.0.into(),
            left: 2.0.into(),
        };
        assert_eq!(quad_area(&opaque_rect(&bordered).unwrap()), 78.0 * 78.0);

        // Only the background decides whether the interior is opaque.
        let mut translucent = bordered;
        translucent.background = gpui::Hsla {
            a: 0.5,
            ..gpui::red()
        }
        .into();
        assert!(opaque_rect(&translucent).is_none());
    }

    /// The rectangle a sprite is credited with must lie entirely inside the part
    /// of the sprite its fragment stage paints at full opacity, so a quad cut
    /// around it cannot lose a pixel the sprite then blends into.
    #[test]
    fn sprite_interior_stays_inside_the_opaque_part_of_the_sprite() {
        let bounds = Bounds {
            origin: Point {
                x: 0.0.into(),
                y: 0.0.into(),
            },
            size: Size {
                width: 100.0.into(),
                height: 100.0.into(),
            },
        };
        let mask = bounds;

        for radius in [0.0, 1.0, 8.0, 24.0] {
            let corners = Corners {
                top_left: radius.into(),
                top_right: radius.into(),
                bottom_left: radius.into(),
                bottom_right: radius.into(),
            };
            let rect = sprite_interior(&bounds, &corners, 1.0, &mask)
                .expect("a tile this size has an opaque interior");
            // `fs_poly_sprite` returns exactly `opacity` where the signed
            // distance is at most -0.5, so every pixel centre of the cover must
            // be that far inside the shape. Sample the edges and the corners at
            // quarter-pixel steps, like the border test does.
            let x0 = rect.origin.x.0;
            let y0 = rect.origin.y.0;
            let x1 = x0 + rect.size.width.0;
            let y1 = y0 + rect.size.height.0;
            let mut points = Vec::new();
            let mut x = x0;
            while x <= x1 {
                points.push((x, y0));
                points.push((x, y1));
                x += 0.25;
            }
            let mut y = y0;
            while y <= y1 {
                points.push((x0, y));
                points.push((x1, y));
                y += 0.25;
            }
            for (x, y) in points {
                assert!(
                    rounded_rect_sdf(&bounds, radius, x, y) <= -0.5,
                    "radius {radius}: ({x}, {y}) is not fully covered"
                );
            }
        }

        let corners = |radius: f32| Corners {
            top_left: radius.into(),
            top_right: radius.into(),
            bottom_left: radius.into(),
            bottom_right: radius.into(),
        };
        // One pixel of antialiasing ramp on the straight edges.
        let rect = sprite_interior(&bounds, &Corners::default(), 1.0, &mask)
            .expect("an unrounded tile covers its bounds inside the ramp");
        assert_eq!(orthogonal_inset(&rect), 1.0);
        // A rounded corner moves the cut in by the radius as well.
        let rect = sprite_interior(&bounds, &corners(10.0), 1.0, &mask).unwrap();
        assert_eq!(orthogonal_inset(&rect), 11.0);
        // A faded sprite blends into the fill under it, so it covers nothing.
        assert!(sprite_interior(&bounds, &corners(10.0), 0.5, &mask).is_none());
        // A radius that consumes the tile leaves no interior at all.
        assert!(sprite_interior(&bounds, &corners(50.0), 1.0, &mask).is_none());
        // The content mask clips the concrete part of the sprite as well.
        let half = Bounds {
            origin: Point {
                x: 0.0.into(),
                y: 0.0.into(),
            },
            size: Size {
                width: 50.0.into(),
                height: 100.0.into(),
            },
        };
        let rect = sprite_interior(&bounds, &Corners::default(), 1.0, &half).unwrap();
        assert_eq!(rect.size.width.0, 49.0);
        assert_eq!(rect.size.height.0, 98.0);
    }

    fn orthogonal_inset(rect: &Bounds<ScaledPixels>) -> f32 {
        assert_eq!(rect.origin.x.0, rect.origin.y.0);
        rect.origin.x.0
    }

    /// A rounded quad loses to a later opaque *quad* the same rectangle it
    /// already loses to an opaque sprite: the cover is repainted in full after
    /// it, even through the border ring and the antialiasing ramp.
    #[test]
    fn an_opaque_quad_cuts_the_interior_of_a_rounded_quad() {
        let middle = Bounds {
            origin: Point {
                x: 20.0.into(),
                y: 20.0.into(),
            },
            size: Size {
                width: 60.0.into(),
                height: 60.0.into(),
            },
        };
        let later_quad = |order: u32| {
            let mut quad = quad_with(8.0, 0.0, gpui::blue().into());
            quad.order = order;
            quad.bounds = middle;
            quad.content_mask.bounds = middle;
            quad
        };

        let mut scene = Scene::default();
        scene.insert_primitive(quad_with(8.0, 0.0, gpui::red().into()));
        scene.quads[0].order = 10;
        scene.quads.push(later_quad(20));
        scene.finish();

        // `opaque_rect` insets a rounded quad by its largest radius plus one
        // pixel, so that is the rectangle the later quad really repaints.
        let inset = 9.0;
        let cover: Bounds<ScaledPixels> = Bounds {
            origin: Point {
                x: (20.0 + inset).into(),
                y: (20.0 + inset).into(),
            },
            size: Size {
                width: (60.0 - 2.0 * inset).into(),
                height: (60.0 - 2.0 * inset).into(),
            },
        };

        let prepared = prepare_quads(&scene, &[]);
        let range = prepared.ranges[0].clone();
        let bands = &prepared.quads[range.start as usize..range.end as usize];
        assert_eq!(bands.len(), 4, "the frame around the later quad");
        let drawn: f32 = bands
            .iter()
            .map(|quad| quad_area(&quad.content_mask.bounds))
            .sum();
        assert!((drawn + quad_area(&cover) - 10_000.0).abs() < 0.01);
        for band in bands {
            assert!(!overlaps(&band.content_mask.bounds, &cover));
            // Every band keeps the geometry the shader antialiases, so the
            // rounded edge is drawn exactly as before.
            assert_eq!(band.bounds, scene.quads[0].bounds);
            assert_eq!(band.corner_radii.top_left.0, 8.0);
        }
        // The later quad itself keeps every pixel: nothing after it covers it.
        let range = prepared.ranges[1].clone();
        assert_eq!(range.end - range.start, 1);

        // Drawn the other way round, the rounded quad keeps its interior.
        let mut scene = Scene::default();
        scene.insert_primitive(quad_with(8.0, 0.0, gpui::red().into()));
        scene.quads[0].order = 20;
        scene.quads.push(later_quad(10));
        scene.finish();
        let prepared = prepare_quads(&scene, &[]);
        // The later (order 10) quad sorts first, so the rounded one is second.
        let range = prepared.ranges[1].clone();
        assert_eq!(range.end - range.start, 1);
        assert_eq!(
            prepared.quads[range.start as usize].content_mask.bounds,
            scene.quads[1].content_mask.bounds
        );
    }

    /// The quads drawn before an opaque sprite lose exactly the pixels the
    /// sprite replaces, and only when the sprite really is drawn later.
    #[test]
    fn an_opaque_sprite_cuts_the_fills_under_it() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad_with(8.0, 0.0, gpui::red().into()));
        // An explicit order makes the "drawn later" rule visible without
        // depending on the bounds tree's first ordering value.
        scene.quads[0].order = 10;
        scene.finish();
        let quad = scene.quads[0];

        let interior = Bounds {
            origin: Point {
                x: 20.0.into(),
                y: 20.0.into(),
            },
            size: Size {
                width: 60.0.into(),
                height: 60.0.into(),
            },
        };
        // A sprite of the same order is drawn after every quad of that order.
        let cover = SpriteCover {
            order: 10,
            rect: interior,
        };
        let prepared = prepare_quads(&scene, &[cover]);
        assert_eq!(prepared.quads.len(), 4, "the frame around the photo");
        let drawn: f32 = prepared
            .quads
            .iter()
            .map(|quad| quad_area(&quad.content_mask.bounds))
            .sum();
        assert!((drawn - (10_000.0 - 3_600.0)).abs() < 0.01);
        for quad in &prepared.quads {
            assert!(!overlaps(&quad.content_mask.bounds, &interior));
            // Every band keeps the geometry the shader antialiases, so the
            // rounded edge of the bubble is drawn exactly as before.
            assert_eq!(quad.bounds, scene.quads[0].bounds);
            assert_eq!(quad.corner_radii.top_left.0, 8.0);
        }

        // A sprite drawn before the quad cannot make its pixels dead.
        let earlier = SpriteCover {
            order: 9,
            rect: interior,
        };
        let prepared = prepare_quads(&scene, &[earlier]);
        assert_eq!(prepared.quads.len(), 1);
        assert_eq!(
            prepared.quads[0].content_mask.bounds,
            quad.content_mask.bounds
        );

        // A flat fill is cut through its bounds, like the quad cover path.
        let mut scene = Scene::default();
        scene.insert_primitive(quad_with(0.0, 0.0, gpui::red().into()));
        scene.quads[0].order = 10;
        scene.finish();
        let prepared = prepare_quads(
            &scene,
            &[SpriteCover {
                order: 10,
                rect: interior,
            }],
        );
        assert_eq!(prepared.quads.len(), 4);
        let drawn: f32 = prepared
            .quads
            .iter()
            .map(|quad| quad_area(&quad.bounds))
            .sum();
        assert!((drawn - (10_000.0 - 3_600.0)).abs() < 0.01);
        assert!(
            prepared
                .quads
                .iter()
                .all(|quad| !overlaps(&quad.bounds, &interior))
        );
    }

    /// The bottom-most paint of a normal frame is a full-window opaque fill; the
    /// pass clear replaces it, so the conditions for doing so have to be exact.
    #[test]
    fn a_full_window_fill_can_become_the_clear() {
        let target = |width, height| Size {
            width: DevicePixels(width),
            height: DevicePixels(height),
        };
        let base = || {
            let mut scene = Scene::default();
            scene.insert_primitive(quad_with(0.0, 0.0, gpui::red().into()));
            let mut panel = quad_with(0.0, 0.0, gpui::blue().into());
            panel.order = 10;
            panel.bounds = Bounds {
                origin: Point {
                    x: 10.0.into(),
                    y: 10.0.into(),
                },
                size: Size {
                    width: 20.0.into(),
                    height: 20.0.into(),
                },
            };
            panel.content_mask.bounds = panel.bounds;
            scene.quads.push(panel);
            scene.finish();
            scene
        };
        let scene = base();

        assert_eq!(root_fill(&scene, target(100, 100), true), Some(gpui::red()));
        // Anything that would make the clear paint a pixel the quad does not
        // paint, or a different colour, must leave the draw in place.
        assert!(root_fill(&scene, target(101, 100), true).is_none());
        assert!(root_fill(&scene, target(100, 101), true).is_none());
        assert!(root_fill(&scene, target(100, 100), false).is_none());

        let mut rounded = base();
        rounded.quads[0].corner_radii.top_left = 4.0.into();
        assert!(root_fill(&rounded, target(100, 100), true).is_none());

        let mut bordered = base();
        bordered.quads[0].border_widths.left = 1.0.into();
        assert!(root_fill(&bordered, target(100, 100), true).is_none());

        let mut translucent = base();
        translucent.quads[0].background = gpui::Hsla {
            a: 0.5,
            ..gpui::red()
        }
        .into();
        assert!(root_fill(&translucent, target(100, 100), true).is_none());

        // Outside its content mask the quad paints nothing, so a mask that
        // misses part of the window cannot be replaced by a full clear.
        let mut masked = base();
        masked.quads[0].content_mask.bounds.size.width = 90.0.into();
        assert!(root_fill(&masked, target(100, 100), true).is_none());

        // A later full-window fill covers the bottom quad completely, so the cut
        // leaves no instance of it; the clear still paints the same pixels, and
        // the range shift must handle the empty first range.
        let mut covered = base();
        let mut scrim = quad_with(0.0, 0.0, gpui::white().into());
        scrim.order = 20;
        covered.quads.push(scrim);
        covered.finish();
        let mut prepared = prepare_quads(&covered, &[]);
        assert_eq!(prepared.ranges[0], 0..0);
        assert_eq!(drop_first_quad(&mut prepared), 0);

        // A shadow of the same order is drawn before the quads of that order.
        let mut shadowed = base();
        let bounds = shadowed.quads[0].bounds;
        shadowed.shadows.push(Shadow {
            order: 0,
            blur_radius: 4.0.into(),
            bounds,
            corner_radii: Corners::default(),
            content_mask: ContentMask { bounds },
            color: gpui::red(),
            element_bounds: bounds,
            element_corner_radii: Corners::default(),
            inset: 0,
            pad: 0,
        });
        shadowed.finish();
        assert!(root_fill(&shadowed, target(100, 100), true).is_none());
    }

    /// The clear must leave the bytes `fs_quad_solid` writes, including the
    /// rounding to the 8-bit target.
    #[test]
    fn the_clear_colour_is_the_solid_pipeline_output() {
        // `hsla_to_rgba` for an opaque primary hue.
        assert_eq!(
            clear_color(gpui::red()),
            wgpu::Color {
                r: 1.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            }
        );

        // h = 0.25, s = 0.5, l = 0.4: c = 0.4, x = 0.2, m = 0.2, so the sector
        // `h * 6 = 1.5` gives (x + m, c + m, m) = (0.4, 0.6, 0.2).
        let clear = clear_color(Hsla {
            h: 0.25,
            s: 0.5,
            l: 0.4,
            a: 1.0,
        });
        assert_eq!(clear.r, 102.0 / 255.0);
        assert_eq!(clear.g, 153.0 / 255.0);
        assert_eq!(clear.b, 51.0 / 255.0);
        assert_eq!(clear.a, 1.0);

        // A mid grey lands exactly on 127.5, which rounds to the even byte.
        let clear = clear_color(Hsla {
            h: 0.0,
            s: 0.0,
            l: 0.5,
            a: 1.0,
        });
        assert_eq!(clear.r, 128.0 / 255.0);
    }

    /// Removing the first quad must not shift what the other batches draw.
    #[test]
    fn dropping_the_root_fill_keeps_the_other_ranges_in_order() {
        let quad = quad_with(0.0, 0.0, gpui::red().into());
        let mut prepared = PreparedQuads {
            quads: vec![quad; 5],
            kinds: vec![QuadKind::Solid; 5],
            ranges: vec![0..1, 1..2, 2..5],
        };

        assert_eq!(drop_first_quad(&mut prepared), 1);
        assert_eq!(prepared.ranges, vec![0..0, 0..1, 1..4]);
        assert_eq!(prepared.quads.len(), 4);
        assert_eq!(prepared.kinds.len(), 4);
    }

    /// Every settings page and dialog is `bg(panel).rounded().border_1()` drawn
    /// over the body and over a full-window scrim. The shader paints the
    /// background under the border, so the interior is opaque and both fills
    /// below it are dead; the border used to make `opaque_rect` reject it.
    #[test]
    fn a_bordered_panel_hides_the_fills_under_it() {
        let rect = |x: f32, y: f32, width: f32, height: f32| Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        let at = |mut quad: Quad, bounds: Bounds<ScaledPixels>, order: u32| {
            quad.bounds = bounds;
            quad.content_mask.bounds = bounds;
            quad.order = order;
            quad
        };
        let window = rect(0.0, 0.0, 1000.0, 1000.0);
        let body = at(quad_with(0.0, 0.0, gpui::white().into()), window, 0);
        let scrim = at(
            quad_with(
                0.0,
                0.0,
                gpui::Hsla {
                    a: 0.5,
                    ..gpui::black()
                }
                .into(),
            ),
            window,
            10,
        );
        let panel_bounds = rect(200.0, 150.0, 600.0, 700.0);
        let panel = at(quad_with(16.0, 1.0, gpui::red().into()), panel_bounds, 20);

        let scene_of = |panel: Quad| {
            let mut scene = Scene::default();
            for quad in [body, scrim, panel] {
                scene.insert_primitive(quad);
            }
            scene.finish();
            scene
        };
        // `radius + 1` inset leaves the corners and the antialiasing ramp alone.
        let inset = 17.0_f32;
        let interior = (600.0 - 2.0 * inset) * (700.0 - 2.0 * inset);
        let both_fills_cut = || {
            let prepared = prepare_quads(&scene_of(panel), &[]);
            assert_eq!(
                prepared.ranges,
                vec![0..4, 4..8, 8..9],
                "both fills are cut into four bands, the panel stays whole"
            );
            for range in [0..4u32, 4..8] {
                let pieces = &prepared.quads[range.start as usize..range.end as usize];
                // A flat quad is cut through its bounds and keeps its mask.
                let drawn: f32 = pieces.iter().map(|quad| quad_area(&quad.bounds)).sum();
                assert!((drawn - (1_000_000.0 - interior)).abs() < 0.01);
            }
            assert_eq!(prepared.quads[8].bounds, panel_bounds);
        };
        both_fills_cut();

        // The border colour does not matter: the background paints the whole
        // interior first, so even a fully transparent border leaves it opaque.
        let mut transparent_border = panel;
        transparent_border.border_color = gpui::Hsla {
            a: 0.0,
            ..gpui::red()
        };
        let prepared = prepare_quads(&scene_of(transparent_border), &[]);
        assert_eq!(prepared.ranges, vec![0..4, 4..8, 8..9]);

        // A dashed ring lets the background show through instead of the border
        // colour, which is still opaque.
        let mut dashed = panel;
        dashed.border_style = BorderStyle::Dashed;
        let prepared = prepare_quads(&scene_of(dashed), &[]);
        assert_eq!(prepared.ranges, vec![0..4, 4..8, 8..9]);

        // A panel that is still fading in is translucent, so nothing below it
        // can be dropped: its own alpha has to stay in the frame.
        let faded = at(
            quad_with(
                16.0,
                1.0,
                gpui::Hsla {
                    a: 0.9,
                    ..gpui::red()
                }
                .into(),
            ),
            panel_bounds,
            20,
        );
        let prepared = prepare_quads(&scene_of(faded), &[]);
        assert_eq!(prepared.ranges, vec![0..1, 1..2, 2..3]);
    }

    /// Distance from `(x, y)` to a rounded rectangle, negative inside.
    fn rounded_rect_sdf(bounds: &Bounds<ScaledPixels>, radius: f32, x: f32, y: f32) -> f32 {
        let half_width = bounds.size.width.0 / 2.0;
        let half_height = bounds.size.height.0 / 2.0;
        let center_x = bounds.origin.x.0 + half_width;
        let center_y = bounds.origin.y.0 + half_height;
        let qx = (x - center_x).abs() - (half_width - radius);
        let qy = (y - center_y).abs() - (half_height - radius);
        let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
        outside + qx.max(qy).min(0.0) - radius
    }

    /// Whether the general quad shader can paint a fragment at `(x, y)` when
    /// the background is fully transparent, i.e. only the border ring reaches
    /// the pixel. Mirrors `fs_quad` for a uniform border and uniform corner
    /// radius: a fragment paints when the outer SDF keeps it inside and the
    /// inner SDF is below the antialiasing threshold.
    fn border_paints(quad: &Quad, x: f32, y: f32) -> bool {
        let radius = quad
            .corner_radii
            .top_left
            .0
            .max(quad.corner_radii.top_right.0)
            .max(quad.corner_radii.bottom_left.0)
            .max(quad.corner_radii.bottom_right.0);
        let border = quad
            .border_widths
            .top
            .0
            .max(quad.border_widths.right.0)
            .max(quad.border_widths.bottom.0)
            .max(quad.border_widths.left.0);
        if rounded_rect_sdf(&quad.bounds, radius, x, y) >= 0.5 {
            return false;
        }

        // `corner_to_point` is the vector from the corner of the bounds to the
        // point, mirrored into the bottom-right quadrant; both components are
        // <= 0 inside the quad.
        let center = quad.bounds.origin
            + Point {
                x: (quad.bounds.size.width.0 / 2.0).into(),
                y: (quad.bounds.size.height.0 / 2.0).into(),
            };
        let corner_to_point = (
            (x - center.x.0).abs() - quad.bounds.size.width.0 / 2.0,
            (y - center.y.0).abs() - quad.bounds.size.height.0 / 2.0,
        );
        let corner_center_to_point = (corner_to_point.0 + radius, corner_to_point.1 + radius);

        // The shader's `reduced_border`: a zero width is replaced by
        // `-antialias_threshold` so the inner edge SDF never draws an AA ramp
        // for it; the test only exercises borders of at least 1 px.
        let reduced_border = (border, border);

        // Vector from the straight border's inner corner to the point, which
        // the shader defines before the inner-SDF branches.
        let straight = (
            corner_to_point.0 + reduced_border.0,
            corner_to_point.1 + reduced_border.1,
        );

        let inner_sdf;
        if corner_center_to_point.0 <= 0.0 || corner_center_to_point.1 <= 0.0 {
            // Straight borders: the inner edge is `border` inside the outer
            // one, and `-max(straight.x, straight.y)` is its signed distance.
            inner_sdf = -straight.0.max(straight.1);
        } else if straight.0 > 0.0 || straight.1 > 0.0 {
            // Beyond the inner edge on at least one axis: the point is in the
            // border, exactly.
            inner_sdf = -1.0;
        } else if reduced_border.0 == reduced_border.1 {
            // Circular inner edge: the shader reuses the outer SDF.
            inner_sdf = -(rounded_rect_sdf(&quad.bounds, radius, x, y) + reduced_border.0);
        } else {
            unreachable!("the test only uses uniform borders");
        }
        inner_sdf < 0.5
    }

    #[test]
    fn border_hole_keeps_every_painted_pixel() {
        for (width, height) in [(256.0, 256.0), (128.0, 200.0)] {
            for radius in [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 8.0, 12.0, 16.0, 32.0, 50.0] {
                for border in [1.0, 2.0, 3.0, 5.0, 10.0] {
                    // Pixel centres are the shader's fragment positions, and a
                    // scaled layout puts the quad on a fractional origin.
                    for offset in [0.0, 0.37, 0.5] {
                        let bounds = Bounds {
                            origin: Point {
                                x: offset.into(),
                                y: offset.into(),
                            },
                            size: Size {
                                width: width.into(),
                                height: height.into(),
                            },
                        };
                        let quad = Quad {
                            order: 0,
                            border_style: BorderStyle::Solid,
                            bounds,
                            content_mask: ContentMask { bounds },
                            background: gpui::Hsla {
                                a: 0.0,
                                ..gpui::red()
                            }
                            .into(),
                            border_color: gpui::red(),
                            corner_radii: Corners {
                                top_left: radius.into(),
                                top_right: radius.into(),
                                bottom_left: radius.into(),
                                bottom_right: radius.into(),
                            },
                            border_widths: Edges {
                                top: border.into(),
                                right: border.into(),
                                bottom: border.into(),
                                left: border.into(),
                            },
                        };
                        let Some(hole) = border_hole(&quad) else {
                            continue;
                        };

                        // The ring is only ever near the outer edge and around
                        // the rounded corners, so the hole corners and edges are
                        // where a bad inset would cut it.
                        let hole_right = hole.origin.x.0 + hole.size.width.0;
                        let hole_bottom = hole.origin.y.0 + hole.size.height.0;
                        let mut samples = Vec::new();
                        let in_hole = |x: f32, y: f32| {
                            x >= hole.origin.x.0
                                && y >= hole.origin.y.0
                                && x <= hole.origin.x.0 + hole.size.width.0
                                && y <= hole.origin.y.0 + hole.size.height.0
                        };
                        let mut x = hole.origin.x.0;
                        while x <= hole_right {
                            samples.push((x, hole.origin.y.0));
                            samples.push((x, hole_bottom));
                            x += 0.25;
                        }
                        let mut y = hole.origin.y.0;
                        while y <= hole_bottom {
                            samples.push((hole.origin.x.0, y));
                            samples.push((hole_right, y));
                            y += 0.25;
                        }
                        let corners = [
                            (hole.origin.x.0, hole.origin.y.0),
                            (hole_right, hole.origin.y.0),
                            (hole.origin.x.0, hole_bottom),
                            (hole_right, hole_bottom),
                        ];
                        for (corner_x, corner_y) in corners {
                            let mut dx = -2.0;
                            while dx <= 2.0 {
                                let mut dy = -2.0;
                                while dy <= 2.0 {
                                    samples.push((corner_x + dx, corner_y + dy));
                                    dy += 0.05;
                                }
                                dx += 0.05;
                            }
                        }

                        // Only fragments inside the hole are dropped: the bands
                        // still cover the corners outside it, where the border
                        // legitimately paints.
                        for (x, y) in samples {
                            if in_hole(x, y) {
                                assert!(
                                    !border_paints(&quad, x, y),
                                    "radius {radius}, border {border}, offset {offset}: \
                                     the hole cuts a painted fragment at ({x}, {y})"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// The bands replace the quad and must stay inside it, not overlap the
    /// hole, and not overlap each other (the border is blended once).
    #[test]
    fn border_bands_partition_the_quad_around_the_hole() {
        let bounds = Bounds {
            origin: Point {
                x: 10.0.into(),
                y: 20.0.into(),
            },
            size: Size {
                width: 400.0.into(),
                height: 300.0.into(),
            },
        };
        let quad = Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: gpui::Hsla {
                a: 0.0,
                ..gpui::red()
            }
            .into(),
            border_color: gpui::red(),
            corner_radii: Corners {
                top_left: 12.0.into(),
                top_right: 12.0.into(),
                bottom_left: 12.0.into(),
                bottom_right: 12.0.into(),
            },
            border_widths: Edges {
                top: 2.0.into(),
                right: 2.0.into(),
                bottom: 2.0.into(),
                left: 2.0.into(),
            },
        };
        let hole = border_hole(&quad).expect("a border-only quad has a hole");
        assert!(quad_area(&hole) > 0.0);

        let bands = subtract(&bounds, &hole);
        assert_eq!(bands.len(), 4);
        let total: f32 = bands.iter().map(quad_area).sum();
        assert!((total - (quad_area(&bounds) - quad_area(&hole))).abs() < 0.01);
        for (index, band) in bands.iter().enumerate() {
            assert!(!overlaps(band, &hole));
            assert!(band.origin.x.0 >= bounds.origin.x.0 - 0.01);
            assert!(band.origin.y.0 >= bounds.origin.y.0 - 0.01);
            assert!(
                band.origin.x.0 + band.size.width.0
                    <= bounds.origin.x.0 + bounds.size.width.0 + 0.01
            );
            assert!(
                band.origin.y.0 + band.size.height.0
                    <= bounds.origin.y.0 + bounds.size.height.0 + 0.01
            );
            for other in &bands[index + 1..] {
                assert!(!overlaps(band, other));
            }
        }
    }

    #[test]
    fn border_hole_only_applies_to_border_only_quads() {
        let bounds = Bounds {
            origin: Point {
                x: 0.0.into(),
                y: 0.0.into(),
            },
            size: Size {
                width: 100.0.into(),
                height: 100.0.into(),
            },
        };
        let mut quad = Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: gpui::Hsla {
                a: 0.0,
                ..gpui::red()
            }
            .into(),
            border_color: gpui::red(),
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        };

        // No border: nothing paints, so the plain path is already exact.
        assert!(border_hole(&quad).is_none());

        quad.border_widths = Edges {
            top: 1.0.into(),
            right: 1.0.into(),
            bottom: 1.0.into(),
            left: 1.0.into(),
        };
        assert!(border_hole(&quad).is_some());

        // Any opaque background paints the interior too, so it cannot be cut.
        quad.background = gpui::Hsla {
            a: 0.5,
            ..gpui::red()
        }
        .into();
        assert!(border_hole(&quad).is_none());
        quad.background = gpui::red().into();
        assert!(border_hole(&quad).is_none());

        // A quad whose ring leaves no interior has nothing to drop.
        quad.background = gpui::Hsla {
            a: 0.0,
            ..gpui::red()
        }
        .into();
        quad.corner_radii = Corners {
            top_left: 50.0.into(),
            top_right: 50.0.into(),
            bottom_left: 50.0.into(),
            bottom_right: 50.0.into(),
        };
        quad.border_widths = Edges {
            top: 50.0.into(),
            right: 50.0.into(),
            bottom: 50.0.into(),
            left: 50.0.into(),
        };
        assert!(border_hole(&quad).is_none());
    }

    fn quad_with(radius: f32, border: f32, background: gpui::Background) -> Quad {
        let bounds = Bounds {
            origin: Point {
                x: 0.0.into(),
                y: 0.0.into(),
            },
            size: Size {
                width: 100.0.into(),
                height: 100.0.into(),
            },
        };
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background,
            border_color: gpui::red(),
            corner_radii: Corners {
                top_left: radius.into(),
                top_right: radius.into(),
                bottom_right: radius.into(),
                bottom_left: radius.into(),
            },
            border_widths: Edges {
                top: border.into(),
                right: border.into(),
                bottom: border.into(),
                left: border.into(),
            },
        }
    }

    #[test]
    fn quad_classes_name_the_fragment_branch() {
        let solid = gpui::red().into();
        let translucent = gpui::Hsla {
            a: 0.5,
            ..gpui::red()
        }
        .into();
        let gradient = linear_gradient(
            0.0,
            linear_color_stop(gpui::red(), 0.0),
            linear_color_stop(gpui::blue(), 1.0),
        );

        assert_eq!(quad_class(&quad_with(0.0, 0.0, solid)), QuadClass::Plain);
        assert_eq!(
            quad_class(&quad_with(0.0, 0.0, translucent)),
            QuadClass::Translucent
        );
        assert_eq!(quad_class(&quad_with(8.0, 0.0, solid)), QuadClass::Rounded);
        // A border decides the branch even when the quad is also rounded.
        assert_eq!(quad_class(&quad_with(8.0, 1.0, solid)), QuadClass::Bordered);
        assert_eq!(
            quad_class(&quad_with(0.0, 0.0, gradient)),
            QuadClass::Gradient
        );

        // The three complex branches are exactly the sub-counters of `qc`.
        for (radius, border, background, complex) in [
            (8.0, 0.0, solid, true),
            (8.0, 1.0, solid, true),
            (0.0, 0.0, gradient, true),
            (0.0, 0.0, solid, false),
            (0.0, 0.0, translucent, false),
        ] {
            assert_eq!(
                quad_class(&quad_with(radius, border, background)).is_complex(),
                complex
            );
        }
    }

    #[test]
    fn prepare_quads_routes_rounded_solids_to_the_rounded_pipeline() {
        let solid = gpui::red().into();
        let translucent = gpui::Hsla {
            a: 0.5,
            ..gpui::red()
        }
        .into();
        let gradient = linear_gradient(
            0.0,
            linear_color_stop(gpui::red(), 0.0),
            linear_color_stop(gpui::blue(), 1.0),
        );

        let mut scene = Scene::default();
        // Side by side so no quad covers another and every one is classified
        // and drawn on its own.
        for (index, (radius, border, background)) in [
            (8.0, 0.0, solid),
            (8.0, 1.0, solid),
            (0.0, 0.0, gradient),
            (12.0, 0.0, translucent),
            (0.0, 0.0, solid),
        ]
        .into_iter()
        .enumerate()
        {
            let mut quad = quad_with(radius, border, background);
            quad.order = index as u32;
            quad.bounds.origin.x = (index as f32 * 150.0).into();
            quad.content_mask.bounds = quad.bounds;
            scene.quads.push(quad);
        }
        scene.finish();

        let prepared = prepare_quads(&scene, &[]);
        assert_eq!(
            prepared.kinds,
            vec![
                QuadKind::RoundedSolid,
                QuadKind::BorderSolid,
                QuadKind::General,
                QuadKind::RoundedSolid,
                QuadKind::Solid,
            ]
        );
        // A rounded solid keeps its full bounds: the corner radii are relative
        // to them, so the shader must see the original rectangle.
        for (quad, kind) in prepared.quads.iter().zip(&prepared.kinds) {
            if *kind == QuadKind::RoundedSolid {
                assert_eq!(quad.bounds.size.width.0, 100.0);
                assert_eq!(quad.bounds.size.height.0, 100.0);
            }
        }
    }

    #[test]
    fn rounded_solid_bands_keep_their_original_bounds() {
        let mut rounded = quad_with(8.0, 0.0, gpui::red().into());
        rounded.order = 0;
        let mut cover = quad_with(0.0, 0.0, gpui::white().into());
        cover.order = 10;
        cover.bounds.origin.x = 20.0.into();
        cover.bounds.origin.y = 20.0.into();
        cover.bounds.size.width = 20.0.into();
        cover.bounds.size.height = 20.0.into();
        cover.content_mask.bounds = cover.bounds;

        let mut scene = Scene::default();
        scene.quads.push(rounded);
        scene.quads.push(cover);
        scene.finish();

        let prepared = prepare_quads(&scene, &[]);
        let bands: Vec<_> = prepared
            .quads
            .iter()
            .zip(&prepared.kinds)
            .filter(|(_, kind)| **kind == QuadKind::RoundedSolid)
            .map(|(quad, _)| *quad)
            .collect();
        // The later opaque quad covers the middle, so the rounded quad splits
        // into the four bands around it instead of being cut into flat pieces.
        assert_eq!(bands.len(), 4);
        for band in &bands {
            assert_eq!(band.bounds, rounded.bounds);
            assert_eq!(band.corner_radii, rounded.corner_radii);
            // The band's content mask is the only thing that shrinks.
            assert!(band.content_mask.bounds != rounded.content_mask.bounds);
        }
    }

    #[test]
    fn prepare_quads_routes_solid_borders_to_the_bordered_pipeline() {
        let solid = gpui::red().into();
        let gradient = linear_gradient(
            0.0,
            linear_color_stop(gpui::red(), 0.0),
            linear_color_stop(gpui::blue(), 1.0),
        );

        let mut scene = Scene::default();
        // Side by side so no quad covers another and every one is classified
        // and drawn on its own.
        for (index, (radius, border, background)) in [
            (0.0, 1.0, solid),
            (8.0, 1.0, solid),
            (0.0, 1.0, gradient),
            (0.0, 0.0, gradient),
        ]
        .into_iter()
        .enumerate()
        {
            let mut quad = quad_with(radius, border, background);
            quad.order = index as u32;
            quad.bounds.origin.x = (index as f32 * 150.0).into();
            quad.content_mask.bounds = quad.bounds;
            scene.quads.push(quad);
        }
        scene.finish();

        let prepared = prepare_quads(&scene, &[]);
        // A solid background with a border is the bordered shader, rounded or
        // not. A gradient keeps the general shader even when it has a border:
        // the per-pixel background switch is what that pipeline exists for.
        assert_eq!(
            prepared.kinds,
            vec![
                QuadKind::BorderSolid,
                QuadKind::BorderSolid,
                QuadKind::General,
                QuadKind::General,
            ]
        );
        // Both bordered solids keep their full geometry: the ring SDF, the
        // dash layout and the corner radii are all relative to the original
        // rectangle.
        for (quad, kind) in prepared.quads.iter().zip(&prepared.kinds) {
            if *kind == QuadKind::BorderSolid {
                assert_eq!(quad.bounds.size.width.0, 100.0);
                assert_eq!(quad.bounds.size.height.0, 100.0);
                assert!(quad.border_widths.top.0 > 0.0);
            }
        }
    }

    #[test]
    fn border_solid_bands_keep_their_original_geometry() {
        // Background alpha exactly zero and a positive border: the quad paints
        // only its ring, so `border_hole` cuts it into bands. Each band is
        // still a `BorderSolid` and keeps the bounds, radii and border widths
        // its SDF is computed from.
        let mut ring_quad = quad_with(
            8.0,
            1.0,
            gpui::Hsla {
                a: 0.0,
                ..gpui::red()
            }
            .into(),
        );
        ring_quad.order = 0;
        let mut scene = Scene::default();
        scene.quads.push(ring_quad);
        scene.finish();

        let prepared = prepare_quads(&scene, &[]);
        assert!(!prepared.quads.is_empty());
        assert!(
            prepared
                .kinds
                .iter()
                .all(|kind| *kind == QuadKind::BorderSolid)
        );
        let mut band_area = 0.0;
        for band in &prepared.quads {
            assert_eq!(band.bounds, ring_quad.bounds);
            assert_eq!(band.corner_radii, ring_quad.corner_radii);
            assert_eq!(band.border_widths, ring_quad.border_widths);
            assert_ne!(band.content_mask.bounds, ring_quad.content_mask.bounds);
            band_area += quad_area(&band.content_mask.bounds);
        }
        // The hole is not rasterized any more.
        assert!(band_area < quad_area(&ring_quad.bounds));
    }

    /// The draw's `first_instance` names a record inside a binding that spans
    /// the whole instance buffer, so the shader's array stride must be exactly
    /// the Rust record size the offset is divided by.
    #[test]
    fn shader_record_strides_match_rust_record_sizes() {
        let mut layouter = naga::proc::Layouter::default();
        let storage = naga::front::wgsl::parse_str(STORAGE_BUFFER_SHADERS)
            .expect("storage shader should parse");
        layouter
            .update(storage.to_ctx())
            .expect("storage shader types should lay out");
        for (name, size) in [
            ("Quad", std::mem::size_of::<Quad>()),
            ("Shadow", std::mem::size_of::<Shadow>()),
            (
                "PathRasterizationVertex",
                std::mem::size_of::<PathRasterizationVertex>(),
            ),
            ("PathSprite", std::mem::size_of::<PathSprite>()),
            ("Underline", std::mem::size_of::<Underline>()),
            ("MonochromeSprite", std::mem::size_of::<MonochromeSprite>()),
            ("PolychromeSprite", std::mem::size_of::<PolychromeSprite>()),
        ] {
            let (handle, _) = storage
                .types
                .iter()
                .find(|(_, ty)| ty.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("{name} should be declared in the storage shader"));
            assert_eq!(
                layouter[handle].to_stride() as usize,
                size,
                "{name}: shader array stride must equal its Rust record size"
            );
        }

        layouter.clear();
        let subpixel =
            naga::front::wgsl::parse_str(SUBPIXEL_SHADERS).expect("subpixel shader should parse");
        layouter
            .update(subpixel.to_ctx())
            .expect("subpixel shader types should lay out");
        let (handle, _) = subpixel
            .types
            .iter()
            .find(|(_, ty)| ty.name.as_deref() == Some("SubpixelSprite"))
            .expect("SubpixelSprite should be declared in the subpixel shader");
        assert_eq!(
            layouter[handle].to_stride() as usize,
            std::mem::size_of::<SubpixelSprite>(),
            "SubpixelSprite: shader array stride must equal its Rust record size"
        );
    }

    /// Every allocation of a frame shares one buffer-wide binding, so its
    /// offset has to be a whole number of records and the allocations must not
    /// overlap in either transport.
    #[test]
    fn instance_slots_are_stride_aligned_and_disjoint() {
        let strides = [
            std::mem::size_of::<Quad>() as u64,
            std::mem::size_of::<Shadow>() as u64,
            std::mem::size_of::<PathRasterizationVertex>() as u64,
            std::mem::size_of::<PathSprite>() as u64,
            std::mem::size_of::<Underline>() as u64,
            std::mem::size_of::<MonochromeSprite>() as u64,
            std::mem::size_of::<PolychromeSprite>() as u64,
            std::mem::size_of::<SubpixelSprite>() as u64,
        ];
        for uses_webgl_instance_data in [false, true] {
            for alignment in [16, 256] {
                let mut cursor = 0u64;
                let mut end = 0u64;
                for (index, stride) in strides.iter().cycle().take(24).enumerate() {
                    // Sizes that are not multiples of the stride, so the
                    // rounding is exercised.
                    let size = ((index as u64 % 7) + 1) * stride - index as u64 % 3;
                    let (offset, reserved) =
                        instance_slot(cursor, size, *stride, alignment, uses_webgl_instance_data);
                    assert_eq!(
                        offset % stride,
                        0,
                        "offset {offset} is not a whole number of {stride}-byte records"
                    );
                    assert_eq!(
                        offset / stride * stride,
                        offset,
                        "first_instance * stride must be the byte offset"
                    );
                    assert!(
                        offset >= end,
                        "allocation at {offset} overlaps the previous end {end}"
                    );
                    assert!(reserved >= size.max(16));
                    if uses_webgl_instance_data {
                        assert_eq!(offset % 16, 0);
                        assert_eq!(reserved % 16, 0);
                    }
                    end = offset + reserved;
                    cursor = end;
                }
            }
        }
        // An empty array still reserves the binding minimum.
        assert_eq!(instance_slot(0, 0, 160, 256, false), (0, 16));
        assert_eq!(instance_slot(0, 0, 160, 16, true), (0, 16));
    }

    /// The instance data binding spans the whole storage buffer, so its
    /// effective size is the buffer size, which wgpu rejects unless it is a
    /// multiple of 4 (`UnalignedEffectiveBufferBindingSizeForStorage`). Device
    /// limits do not have to be rounded, so the clamp must round down.
    #[test]
    fn storage_instance_buffer_limit_rounds_down_to_binding_alignment() {
        for limit in [
            0u64,
            1,
            3,
            4,
            5,
            15,
            16,
            17,
            (16 << 20) + 3,
            (128 << 20) - 1,
            MAX_INSTANCE_BUFFER_SIZE - 1,
            u64::MAX,
        ] {
            let clamped = clamp_storage_instance_buffer_size(limit);
            assert!(clamped <= limit, "{limit} clamped up to {clamped}");
            assert_eq!(
                clamped % STORAGE_BINDING_SIZE_ALIGNMENT,
                0,
                "{limit} clamped to {clamped}, not binding-size aligned"
            );
            assert!(
                limit - clamped < STORAGE_BINDING_SIZE_ALIGNMENT,
                "{limit} clamped to {clamped} lost more than the alignment"
            );
            // Any limit that holds the 16-byte minimum allocation still does
            // after rounding down.
            assert_eq!(
                clamped >= 16,
                limit >= 16,
                "{limit} clamped to {clamped} changed the slot capacity"
            );
        }

        // The smaller device limit wins and is rounded down before use.
        assert_eq!(
            storage_instance_buffer_limit(300 << 20, (100 << 20) + 3),
            100 << 20
        );
        assert_eq!(
            storage_instance_buffer_limit(u64::MAX, u64::MAX),
            MAX_INSTANCE_BUFFER_SIZE
        );
        assert_eq!(
            storage_instance_buffer_limit(MAX_INSTANCE_BUFFER_SIZE - 1, u64::MAX),
            MAX_INSTANCE_BUFFER_SIZE - 4
        );
        // The 2 MiB initial capacity is already aligned, so a usual device
        // limit leaves the whole clamp chain unchanged.
        assert_eq!(
            storage_instance_buffer_limit(256 << 20, 128 << 20),
            128 << 20
        );
        assert_eq!(
            clamp_storage_instance_buffer_size((2 << 20).min(128 << 20)),
            2 << 20
        );
    }

    #[test]
    fn probe_period_parses_repeat_modes() {
        // Probes synchronize the GPU and must be explicitly requested.
        assert_eq!(probe_period_from(None), u32::MAX);
        assert_eq!(probe_period_from(Some("")), u32::MAX);
        assert_eq!(probe_period_from(Some("skip")), u32::MAX);
        assert_eq!(probe_period_from(Some("once")), 0);

        assert_eq!(probe_period_from(Some("repeat")), PROBE_REPEAT_FRAMES);
        assert_eq!(probe_period_from(Some(" repeat ")), PROBE_REPEAT_FRAMES);
        assert_eq!(probe_period_from(Some("repeat:1")), 1);
        assert_eq!(probe_period_from(Some("repeat: 120 ")), 120);
        // A malformed or zero period falls back to the default repeat rate
        // instead of probing every frame.
        assert_eq!(probe_period_from(Some("repeat:0")), PROBE_REPEAT_FRAMES);
        assert_eq!(probe_period_from(Some("repeat:x")), PROBE_REPEAT_FRAMES);
        assert_eq!(probe_period_from(Some("repeat:")), PROBE_REPEAT_FRAMES);
    }
}
