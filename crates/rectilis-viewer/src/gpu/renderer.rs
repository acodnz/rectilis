// SPDX-License-Identifier: MIT OR Apache-2.0
//! Draws tile scenes into the viewer's own target.
//!
//! A frame is one render pass in the encoder it is given: the background is cleared, then each
//! tile in list order draws its triangles (`fill.wgsl`), its coverage blocks (`coverage.wgsl`) and
//! its outlines (`lines.wgsl`), then the overlay, and the 4x multisampled result is resolved into
//! the single-sample texture. [`LayoutRenderer::paint`] copies that texture into any other pass
//! (egui's, or a test's) texel for texel, so the bytes on screen are the bytes of the resolved
//! texture, which are what `render_still` returns.
//!
//! - **Colour.** A scene stores layer slots, not colours. Each frame a colour table is built from
//!   the styles, and a scene's slots are read through the layer list of its own generation
//!   ([`StyleSheet::layers_of`]), so a stand-in from an older generation is coloured by the
//!   layers it was made with. Changing a colour or hiding a layer therefore touches no scene.
//! - **Scenes on the GPU** are kept by content: two scenes with the same geometry (a preview's
//!   scene moved to the next generation, or two empty tiles) share one set of buffers, and a
//!   scene that is already resident is never uploaded again. A scene whose [`Arc`] is gone is
//!   dropped from the GPU at the next frame.
//! - **Upload allowance.** A frame (the time from one `prepare` to the end of the next) puts at
//!   most [`UPLOAD_BYTES_PER_FRAME`] of new scenes on the GPU; the rest wait for later frames and
//!   are counted in [`FrameStats::deferred`]. The first scene of a frame always lands, however
//!   big, so a scene over the allowance goes up alone in a frame and is never starved.
//! - **The GPU share.** Scenes stay within [`LayoutRenderer::scene_limit`]. To make room the
//!   scenes not drawn this frame are evicted, least recently drawn first; a scene drawn this
//!   frame is never evicted. A scene that cannot fit even so is remembered as failed, and is not
//!   hashed or tried again until the share or the target changes or the view moves substantially
//!   (see [`LayoutRenderer::prepare`]).
//! - **Blending** is done on `Rgba8Unorm` bytes, `src * a + dst * (1 - a)` with the destination's
//!   alpha left alone, in the order polygons arrive and coverage blocks are listed.
//! - **Instanced runs.** A scene's repeated shapes ([`InstanceRun`]s) are drawn with
//!   `fill.wgsl`'s `vs_instanced`, each between the scene's own triangles where its copies would
//!   have been, so blending keeps its order. Their buffers count in the scene's GPU bytes.
//! - **Tile edges.** A scene is cut a pixel wider than its tile so that edges stay smooth. Each
//!   tile draws only the pixels whose centres lie in its own 256 x 256, so neighbours neither
//!   overlap nor leave a seam.
//! - **Clip.** [`TileDraw::clip`] is a rectangle of target pixels the tile is cut to. A stand-in
//!   from a coarser level covers more than the tile it stands for; the caller clips it.
//! - **Errors.** Nothing panics on a device error. Resource creation runs in error scopes and the
//!   device's errors go to an [`ErrorSink`], one per device and shared by its renderers; [`errors`]
//!   lists what was collected. When the device is lost, `prepare` does nothing, `paint` draws
//!   nothing and [`errors`] ends with `GPU lost; reopen the window`.
//!
//! [`errors`]: LayoutRenderer::errors
use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use rectilis_geom::{Point, Polygon, Rect};
use rectilis_index::model::LayerKey;
use rectilis_index::style::{
    CONTEXT_DIM, alpha_byte, edge_pixels, mark_box, outline_shown, pixel_span,
};
use wgpu::util::DeviceExt;
use xxhash_rust::xxh3::Xxh3;
use zerocopy::{Immutable, IntoBytes};

use super::sink::ErrorSink;
use super::target::ViewTarget;
use super::{SAMPLE_COUNT, TARGET_FORMAT, poll_once};
use crate::camera::Camera;
use crate::scene::{
    BlockSlot, FrameEdge, InstanceRun, InstanceVertex, RunFrameEdge, RunOffsets, SceneVertex,
    TileScene, hash_run,
};
use crate::scheduler::DrawTile;
use crate::style::{DEPTH_CUT, FILL_ALPHA, LayerStyles, NEUTRAL, Stipple, default_colour};
use crate::tilekey::{TILE_PX, TileKey};

const COMMON: &str = include_str!("shaders/common.wgsl");
const FILL: &str = include_str!("shaders/fill.wgsl");
const RUNS: &str = include_str!("shaders/runs.wgsl");
const COVERAGE: &str = include_str!("shaders/coverage.wgsl");
const LINES: &str = include_str!("shaders/lines.wgsl");
const COMPOSITE: &str = include_str!("shaders/composite.wgsl");

/// Words of one coverage block in the blocks buffer: a header of 16 words (slot, `bx + 1`, `by + 1`,
/// a spare word, the positions in this buffer of the 3 x 3 blocks around it, the block itself in
/// the middle, then three spare) and the 1,024 coverage bytes. Must match `BLOCK_WORDS` in
/// `coverage.wgsl`.
const BLOCK_WORDS: usize = 16 + 256;
/// A neighbour block that is not in the buffer; `ABSENT` in `coverage.wgsl`.
const NO_BLOCK: u32 = u32::MAX;
/// The most bytes of new scenes put on the GPU in a frame (Task 0: an 8 MiB upload per frame keeps
/// the frame time; larger uploads are spread over frames). A scene over it still lands, alone.
pub const UPLOAD_BYTES_PER_FRAME: u64 = 8 << 20;
/// The fewest tiles and colours a frame buffer is made for.
const MIN_TILES: usize = 64;
const MIN_COLOURS: usize = 1024;

/// A line of the overlay between two world points, in the colour `[r, g, b, a]`.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayLine {
    /// Where it starts, in world coordinates.
    pub from: Point,
    /// Where it ends.
    pub to: Point,
    /// Its colour, as red, green, blue and alpha.
    pub colour: [u8; 4],
}

/// The outline of a world rectangle, one pixel wide.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayBox {
    /// The box, in world coordinates.
    pub rect: Rect,
    /// Its colour, as red, green, blue and alpha.
    pub colour: [u8; 4],
}

/// A world rectangle filled in a colour, blended over what is under it by the colour's alpha.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayFill {
    /// The rectangle, in world coordinates.
    pub rect: Rect,
    /// Its colour, as red, green, blue and alpha.
    pub colour: [u8; 4],
}

/// A finding's piece outlined as `rectilis render` outlines one: each edge on the row or column of
/// pixels just inside the piece ([`edge_pixels`]), and boxed as well when the piece is too small
/// to see ([`mark_box`]).
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayOutline {
    /// The piece's rings, in world coordinates: the outline counter-clockwise, holes clockwise.
    pub piece: Vec<Polygon>,
    /// Its colour, as red, green, blue and alpha.
    pub colour: [u8; 4],
}

/// What is drawn over the layout, in world coordinates: measurement rulers, selections, the box
/// being dragged, the difference of two layouts. Drawn after every tile: the fills first, in
/// order, each covering the pixels [`pixel_span`] says, then the outlines on the pixels the
/// shared rules say, then the lines and boxes one pixel wide, snapped to pixel centres.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overlay {
    /// The rectangles to fill over the layout, in the order they are blended.
    pub fills: Vec<OverlayFill>,
    /// The findings' pieces to outline over the fills.
    pub outlines: Vec<OverlayOutline>,
    /// The lines to draw over the layout.
    pub lines: Vec<OverlayLine>,
    /// The boxes to draw over it.
    pub boxes: Vec<OverlayBox>,
}

/// One scene to draw.
#[derive(Clone, Debug)]
pub struct TileDraw {
    /// The scene to draw.
    pub scene: Arc<TileScene>,
    /// The part of the target the scene may draw in, `[x, y, width, height]` in physical pixels
    /// from the top left. `None` is the whole target.
    pub clip: Option<[u32; 4]>,
    /// Drawn dimmed: every colour taken [`CONTEXT_DIM`] of the way towards the background, as
    /// the context around the cell a view looks into is.
    pub dimmed: bool,
}

impl TileDraw {
    /// A draw of the whole scene.
    pub fn new(scene: Arc<TileScene>) -> TileDraw {
        TileDraw {
            scene,
            clip: None,
            dimmed: false,
        }
    }

    /// A draw kept inside `clip`, which is what a tile at the edge of the canvas
    /// needs.
    pub fn clipped(scene: Arc<TileScene>, clip: [u32; 4]) -> TileDraw {
        TileDraw {
            scene,
            clip: Some(clip),
            dimmed: false,
        }
    }

    /// The same draw, dimmed or not.
    pub fn dimmed(self, dimmed: bool) -> TileDraw {
        TileDraw { dimmed, ..self }
    }
}

impl From<&DrawTile> for TileDraw {
    /// The scene of either kind, unclipped: a stand-in needs [`TileDraw::clipped`] from its
    /// caller.
    fn from(t: &DrawTile) -> TileDraw {
        match t {
            DrawTile::Exact(s) | DrawTile::Stand(s) => TileDraw::new(s.clone()),
        }
    }
}

/// How layers are coloured this frame.
pub struct StyleSheet<'a> {
    /// The styles of the layers of `current`, in the same order.
    pub styles: &'a LayerStyles,
    /// The layer list of the generation the styles belong to.
    pub current: &'a [LayerKey],
    /// The layer list of a scene's generation (`TileScheduler::layers_of`). `None` means the
    /// list is no longer known, and the scene is not drawn this frame.
    pub layers_of: &'a dyn Fn(u64) -> Option<Arc<Vec<LayerKey>>>,
}

/// What the last [`LayoutRenderer::prepare`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Scenes drawn.
    pub drawn: usize,
    /// Scenes wholly outside the target or its clip.
    pub culled: usize,
    /// Scenes left out because the layer list of their generation was gone.
    pub no_layers: usize,
    /// Scenes left out because they are not on the GPU and could not be put there.
    pub not_resident: usize,
    /// Scenes left out because this frame's upload allowance was spent; they land in a later frame.
    pub deferred: usize,
    /// Scenes evicted from the GPU since the previous `prepare` ended: those this frame made room
    /// by, and any `upload()` did between frames.
    pub evicted: usize,
}

#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable)]
struct TileUniform {
    clip: [f32; 4],
    scale: [f32; 2],
    offset: [f32; 2],
    colour_base: u32,
    colour_count: u32,
    /// The target's size in pixels, which the coverage shader needs to know how many tile pixels
    /// one pixel of the target spans. Also fills the struct out to the 48 bytes WGSL gives it.
    view: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable)]
struct OverlayVertex {
    clip: [f32; 2],
    colour: [u8; 4],
}

const TILE_UNIFORM_BYTES: u64 = size_of::<TileUniform>() as u64;

/// A run as `fill.wgsl` reads it (`Run` there).
#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable)]
struct GpuRun {
    col: [i32; 2],
    row: [i32; 2],
    rows: u32,
    list: u32,
    spare: [u32; 2],
}

/// A run whose copies are a grid; `NO_LIST` in `fill.wgsl`.
const NO_LIST: u32 = u32::MAX;

/// The buffers of a scene's runs, and the runs, to issue their draws.
struct GpuRuns {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    _runs: wgpu::Buffer,
    _offsets: wgpu::Buffer,
    _frames: wgpu::Buffer,
    bind: wgpu::BindGroup,
    runs: Vec<InstanceRun>,
}

/// One scene's buffers.
struct GpuScene {
    vertices: Option<wgpu::Buffer>,
    indices: Option<wgpu::Buffer>,
    index_count: u32,
    blocks: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    block_count: u32,
    lines: Option<wgpu::Buffer>,
    line_vertices: u32,
    /// The edges of outlined polygons, one instance each.
    frames: Option<wgpu::Buffer>,
    frame_count: u32,
    runs: Option<GpuRuns>,
    bytes: u64,
    /// The frame number of the last frame that drew it; 0 for a scene never drawn.
    last_drawn: u64,
}

/// A scene the renderer has seen, by address. The weak pointer keeps the allocation's address from
/// being reused while the entry exists, so an address that is found is the same scene.
struct Alias {
    scene: Weak<TileScene>,
    id: u128,
}

/// A buffer that grows by doubling.
struct Grown {
    buffer: wgpu::Buffer,
    capacity: usize,
}

struct Frame {
    uniforms: Grown,
    colours: Grown,
    /// The looks of the colour table's rows (`looks` in `common.wgsl`), in words.
    looks: Grown,
    overlay: Grown,
    bind: wgpu::BindGroup,
}

struct Pipelines {
    fill: wgpu::RenderPipeline,
    fill_instanced: wgpu::RenderPipeline,
    coverage: wgpu::RenderPipeline,
    tile_lines: wgpu::RenderPipeline,
    tile_frames: wgpu::RenderPipeline,
    run_frames: wgpu::RenderPipeline,
    overlay_fills: wgpu::RenderPipeline,
    overlay_lines: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    frame_layout: wgpu::BindGroupLayout,
    blocks_layout: wgpu::BindGroupLayout,
    runs_layout: wgpu::BindGroupLayout,
    composite_layout: wgpu::BindGroupLayout,
}

/// The tile scenes of a view on the GPU, and the pipelines that draw them.
pub struct LayoutRenderer {
    pipelines: Pipelines,
    /// The pipelines could not be made: nothing is drawn.
    broken: bool,
    frame: Option<Frame>,
    uniform_stride: u64,
    scenes: HashMap<u128, GpuScene>,
    aliases: HashMap<usize, Alias>,
    scene_bytes: u64,
    limit: u64,
    /// Frames prepared so far; the number of the current frame.
    frames: u64,
    /// Inside `prepare`: scenes made or found now were drawn in the current frame.
    in_frame: bool,
    /// Where the camera was at the first failure (see [`FailState`]).
    view: Option<ViewMark>,
    /// Bytes of scenes uploaded since the last `prepare` ended.
    spent: u64,
    /// Content ids that could not be put on the GPU, and the state they failed in.
    failed: HashSet<u128>,
    failed_state: Option<FailState>,
    evictions: u64,
    /// `evictions` as of the end of the last `prepare`.
    evictions_marked: u64,
    /// Content ids deferred by the last frame's allowance: they go first in the next.
    deferred: HashSet<u128>,
    target: Option<ViewTarget>,
    composite_bind: Option<wgpu::BindGroup>,
    /// The target size the composite bind group was made for.
    bound_size: Option<[u32; 2]>,
    sink: ErrorSink,
    uploads: u64,
    uploaded_bytes: u64,
    /// Scenes and buffers the device refused to make.
    failures: AtomicU64,
    last_frame: FrameStats,
}

/// What a failed scene was refused under. The failure is forgotten when the scene limit differs,
/// or when the view has moved substantially from where it was at the first failure: the camera's
/// scale changed by a factor of 2 or more, or its centre moved by more than half the view's width
/// or height.
#[derive(Clone, Copy, Debug)]
struct FailState {
    limit: u64,
    view: Option<ViewMark>,
}

#[derive(Clone, Copy, Debug)]
struct ViewMark {
    centre: (i128, i128),
    scale: f64,
}

impl ViewMark {
    fn of(cam: &Camera) -> ViewMark {
        ViewMark {
            centre: cam.centre(),
            scale: cam.scale(),
        }
    }

    /// Whether `cam` is far from this view: the scale at least doubled or halved, or the centre
    /// moved more than half a view across (1/65,536 dbu units against the camera's scale).
    fn moved_to(&self, cam: &Camera) -> bool {
        const FIX: f64 = 65_536.0;
        let ratio = cam.scale() / self.scale;
        if !(0.5..2.0).contains(&ratio) {
            return true;
        }
        let [w, h] = cam.size().map(f64::from);
        let (cx, cy) = cam.centre();
        let dx = (cx - self.centre.0) as f64 / FIX / cam.scale();
        let dy = (cy - self.centre.1) as f64 / FIX / cam.scale();
        dx.abs() > w / 2.0 || dy.abs() > h / 2.0
    }
}

/// The result of asking for a scene to be on the GPU.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Residence {
    Resident,
    /// The frame's upload allowance is spent; try again next frame.
    Deferred,
    /// It cannot be put there now.
    Refused,
}

/// Words a row of the `looks` buffer of `common.wgsl` takes: its stipple, its outline, and its
/// outline's line style as a length and a pattern.
const LOOK_WORDS: usize = 4;

/// The shader source of `parts`, with the core's constants written into it: the outline shader
/// repeats the core's formulas (`rectilis_index::style::frame_end` and `frame_pixels`) and takes
/// their constants from here, so the two cannot drift apart in a number.
pub(crate) fn shader_source(parts: &[&str]) -> String {
    let alpha = format!("{FILL_ALPHA:?}");
    let bias = format!("{:?}", rectilis_index::style::FRAME_BIAS as f32);
    let step = format!("{:?}", rectilis_index::style::FRAME_STEP as f32);
    let least = format!(
        "{:?}",
        (rectilis_index::style::OUTLINE_MIN_PX - rectilis_index::style::OUTLINE_MIN_SLACK) as f32
    );
    parts
        .join("\n")
        .replace("{{FILL_ALPHA}}", &alpha)
        .replace("{{FRAME_BIAS}}", &bias)
        .replace("{{FRAME_STEP}}", &step)
        .replace("{{OUTLINE_MIN}}", &least)
}

fn shader(device: &wgpu::Device, label: &str, parts: &[&str]) -> wgpu::ShaderModule {
    let source = shader_source(parts);
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

/// Runs `f` in a validation and an out-of-memory error scope and keeps what they caught. The
/// flag says whether either caught something: what `f` made is then not to be used, because
/// binding an invalid resource invalidates the whole command encoder (and in an egui callback that
/// is egui's, so the window would stop drawing).
fn scoped<T>(errors: &ErrorSink, device: &wgpu::Device, f: impl FnOnce() -> T) -> (T, bool) {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let out = f();
    let mut failed = false;
    for guard in [memory, validation] {
        if let Some(Some(e)) = poll_once(guard.pop()) {
            errors.note(e.to_string());
            failed = true;
        }
    }
    (out, failed)
}

const ALPHA_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

const SCENE_VERTEX: [wgpu::VertexAttribute; 3] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32, 2 => Float32];
const INSTANCE_VERTEX: [wgpu::VertexAttribute; 3] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32, 2 => Uint32];
const POINT_VERTEX: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32];
const FRAME_EDGE: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Uint32, 3 => Float32];
const OVERLAY_VERTEX: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Unorm8x4];

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

impl Pipelines {
    fn new(device: &wgpu::Device, surface: wgpu::TextureFormat, surface_samples: u32) -> Pipelines {
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rectilis frame"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: NonZeroU64::new(TILE_UNIFORM_BYTES),
                    },
                    count: None,
                },
                storage_entry(1),
                storage_entry(2),
            ],
        });
        let blocks_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rectilis blocks"),
            entries: &[storage_entry(0)],
        });
        let runs_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rectilis runs"),
            entries: &[storage_entry(0), storage_entry(1), storage_entry(2)],
        });
        let composite_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rectilis composite"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let layout = |label, groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let msaa = wgpu::MultisampleState {
            count: SAMPLE_COUNT,
            mask: !0,
            alpha_to_coverage_enabled: false,
        };
        let scene_target = [Some(wgpu::ColorTargetState {
            format: TARGET_FORMAT,
            blend: Some(ALPHA_BLEND),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let make = |label: &str,
                    layout: &wgpu::PipelineLayout,
                    module: &wgpu::ShaderModule,
                    vs: &str,
                    fs: &str,
                    buffers: &[Option<wgpu::VertexBufferLayout>],
                    topology: wgpu::PrimitiveTopology| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers,
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &scene_target,
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: msaa,
                multiview_mask: None,
                cache: None,
            })
        };
        let fill_layout = layout("rectilis fill", &[Some(&frame_layout)]);
        let coverage_layout = layout(
            "rectilis coverage",
            &[Some(&frame_layout), Some(&blocks_layout)],
        );
        let overlay_layout = layout("rectilis overlay", &[]);
        let fill_module = shader(device, "rectilis fill", &[COMMON, RUNS, FILL]);
        let fill = make(
            "rectilis fill",
            &fill_layout,
            &fill_module,
            "vs_main",
            "fs_main",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<SceneVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &SCENE_VERTEX,
            })],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let instanced_layout = layout(
            "rectilis fill instanced",
            &[Some(&frame_layout), Some(&runs_layout)],
        );
        let fill_instanced = make(
            "rectilis fill instanced",
            &instanced_layout,
            &fill_module,
            "vs_instanced",
            "fs_main",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<InstanceVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &INSTANCE_VERTEX,
            })],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let coverage = make(
            "rectilis coverage",
            &coverage_layout,
            &shader(device, "rectilis coverage", &[COMMON, COVERAGE]),
            "vs_main",
            "fs_main",
            &[],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let lines_module = shader(device, "rectilis lines", &[COMMON, RUNS, LINES]);
        let tile_lines = make(
            "rectilis tile lines",
            &fill_layout,
            &lines_module,
            "vs_tile",
            "fs_tile",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<OutlinePoint>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &POINT_VERTEX,
            })],
            wgpu::PrimitiveTopology::LineList,
        );
        let tile_frames = make(
            "rectilis tile frames",
            &fill_layout,
            &lines_module,
            "vs_frame",
            "fs_frame",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<FrameEdge>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &FRAME_EDGE,
            })],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let run_frames = make(
            "rectilis run frames",
            &instanced_layout,
            &lines_module,
            "vs_run_frame",
            "fs_frame",
            &[],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let overlay_fills = make(
            "rectilis overlay fills",
            &overlay_layout,
            &lines_module,
            "vs_overlay",
            "fs_overlay",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<OverlayVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &OVERLAY_VERTEX,
            })],
            wgpu::PrimitiveTopology::TriangleList,
        );
        let overlay_lines = make(
            "rectilis overlay lines",
            &overlay_layout,
            &lines_module,
            "vs_overlay",
            "fs_overlay",
            &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<OverlayVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &OVERLAY_VERTEX,
            })],
            wgpu::PrimitiveTopology::LineList,
        );
        let composite_module = shader(device, "rectilis composite", &[COMPOSITE]);
        let composite_pl = layout("rectilis composite", &[Some(&composite_layout)]);
        let composite = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rectilis composite"),
            layout: Some(&composite_pl),
            vertex: wgpu::VertexState {
                module: &composite_module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &composite_module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            // The pass this is drawn into is egui's: single-sampled unless the window asks for
            // multisampling. A copy of an already resolved texture gives every sample the same
            // texel, so the result is exact at any count.
            multisample: wgpu::MultisampleState {
                count: surface_samples,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview_mask: None,
            cache: None,
        });
        Pipelines {
            fill,
            fill_instanced,
            coverage,
            tile_lines,
            tile_frames,
            run_frames,
            overlay_fills,
            overlay_lines,
            composite,
            frame_layout,
            blocks_layout,
            runs_layout,
            composite_layout,
        }
    }
}

/// The 128-bit hash of what a scene puts on the GPU: its geometry, coverage and outlines.
fn content_id(s: &TileScene) -> u128 {
    let mut h = Xxh3::new();
    h.update(&(s.vertices.len() as u64).to_le_bytes());
    h.update(s.vertices.as_slice().as_bytes());
    h.update(&(s.indices.len() as u64).to_le_bytes());
    h.update(s.indices.as_slice().as_bytes());
    h.update(&(s.coverage.len() as u64).to_le_bytes());
    for b in &s.coverage {
        h.update(&b.slot.code().to_le_bytes());
        h.update(&[b.bx as u8, b.by as u8]);
        h.update(&b.cells[..]);
    }
    h.update(&(s.outlines.len() as u64).to_le_bytes());
    for o in &s.outlines {
        h.update(o.rect.as_bytes());
        h.update(&[u8::from(o.depth_cut)]);
    }
    // A scene with no outlined polygon keeps the id it had before outlines existed.
    if !s.frames.is_empty() {
        h.update(&(s.frames.len() as u64).to_le_bytes());
        h.update(s.frames.as_slice().as_bytes());
    }
    // A scene with nothing instanced keeps the id it had before runs existed.
    if !s.runs.is_empty() {
        h.update(&(s.inst_vertices.len() as u64).to_le_bytes());
        h.update(s.inst_vertices.as_slice().as_bytes());
        h.update(&(s.inst_indices.len() as u64).to_le_bytes());
        h.update(s.inst_indices.as_slice().as_bytes());
        h.update(&(s.runs.len() as u64).to_le_bytes());
        for r in &s.runs {
            hash_run(&mut h, r);
        }
        h.update(&(s.run_offsets.len() as u64).to_le_bytes());
        h.update(s.run_offsets.as_slice().as_bytes());
    }
    // A scene with no outlined run keeps the id it had before runs were outlined.
    if !s.run_frames.is_empty() {
        h.update(&(s.run_frames.len() as u64).to_le_bytes());
        h.update(s.run_frames.as_slice().as_bytes());
    }
    h.digest128()
}

/// What a scene takes on the GPU: its vertex, index, coverage-block and outline buffers, and for
/// its instanced runs their vertices, indices, run records and offsets, each rounded up to 4
/// bytes. Worked out from the lengths, so a scene can be priced before it is built.
pub fn scene_gpu_size(s: &TileScene) -> u64 {
    let round = |n: usize| (n as u64).next_multiple_of(4);
    let runs = if s.runs.is_empty() {
        0
    } else {
        let (v, i, r, o, f) = run_lengths(s);
        round(v) + round(i) + round(r) + round(o) + round(f)
    };
    round(size_of_val(s.vertices.as_slice()))
        + round(size_of_val(s.indices.as_slice()))
        + round(s.coverage.len() * BLOCK_WORDS * size_of::<u32>())
        + round(s.outlines.len() * 8 * size_of::<OutlinePoint>())
        + round(size_of_val(s.frames.as_slice()))
        + runs
}

/// The bytes of a scene's instanced vertices, indices, run records, offsets and outline edges on
/// the GPU. A binding cannot be empty, so the offsets take one entry when no run lists them, and
/// the edges one when no run is outlined.
fn run_lengths(s: &TileScene) -> (usize, usize, usize, usize, usize) {
    (
        size_of_val(s.inst_vertices.as_slice()),
        size_of_val(s.inst_indices.as_slice()),
        s.runs.len() * size_of::<GpuRun>(),
        s.run_offsets.len().max(1) * size_of::<[i32; 2]>(),
        s.run_frames.len().max(1) * size_of::<RunFrameEdge>(),
    )
}

/// The runs as `fill.wgsl` reads them.
fn gpu_runs(s: &TileScene) -> Vec<GpuRun> {
    s.runs
        .iter()
        .map(|r| match r.offsets {
            RunOffsets::Grid { rows, col, row } => GpuRun {
                col,
                row,
                rows: rows.max(1),
                list: NO_LIST,
                spare: [0; 2],
            },
            RunOffsets::List { first } => GpuRun {
                col: [0; 2],
                row: [0; 2],
                rows: 1,
                list: first,
                spare: [0; 2],
            },
        })
        .collect()
}

/// The coverage blocks of a scene as the words `coverage.wgsl` reads. Each block names the blocks
/// around it (of the same slot) so that the shader can read the pixels just past its edges.
fn block_words(s: &TileScene) -> Vec<u32> {
    let at: HashMap<(BlockSlot, i8, i8), u32> = s
        .coverage
        .iter()
        .enumerate()
        .map(|(i, b)| ((b.slot, b.bx, b.by), i as u32))
        .collect();
    let mut words = Vec::with_capacity(s.coverage.len() * BLOCK_WORDS);
    for b in &s.coverage {
        words.extend([
            b.slot.code(),
            (i32::from(b.bx) + 1) as u32,
            (i32::from(b.by) + 1) as u32,
            0,
        ]);
        for dy in -1i8..=1 {
            for dx in -1i8..=1 {
                words.push(
                    at.get(&(b.slot, b.bx + dx, b.by + dy))
                        .copied()
                        .unwrap_or(NO_BLOCK),
                );
            }
        }
        words.extend([0; 3]);
        words.extend(
            b.cells
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c)),
        );
    }
    words
}

/// One end of an outline segment: where it is in tile pixels, and whether the outline belongs to
/// a depth cut, which `lines.wgsl` reads to pick the colour. Both ends of a segment carry the
/// same value, so nothing is interpolated across it.
#[repr(C)]
#[derive(Clone, Copy, IntoBytes, Immutable)]
struct OutlinePoint {
    pos: [f32; 2],
    depth_cut: f32,
}

/// The four sides of each outline as line segments, in tile pixels.
fn outline_points(s: &TileScene) -> Vec<OutlinePoint> {
    let mut points = Vec::with_capacity(s.outlines.len() * 8);
    for o in &s.outlines {
        let [x0, y0, x1, y1] = o.rect;
        let depth_cut = f32::from(u8::from(o.depth_cut));
        points.extend(
            [
                [x0, y0],
                [x1, y0],
                [x1, y0],
                [x1, y1],
                [x1, y1],
                [x0, y1],
                [x0, y1],
                [x0, y0],
            ]
            .map(|pos| OutlinePoint { pos, depth_cut }),
        );
    }
    points
}

/// Where a tile's pixels land in the target as clip-space `scale` and `offset`
/// (`clip = tile_px * scale + offset`), and the target-pixel box it spans; `None` when the tile
/// cannot be placed or lies wholly outside the target.
///
/// A tile pixel is `2^level` dbu and a target pixel is `cam.scale()` dbu. The tile's origin is
/// worked out in `i128` fixed point (1/65,536 dbu) against the camera's centre, so a tile far from
/// the origin keeps its place to a fraction of a pixel.
fn place_tile(cam: &Camera, key: TileKey) -> Option<([f32; 2], [f32; 2], [f64; 4])> {
    const FIX: f64 = 65_536.0;
    let [w, h] = cam.size().map(f64::from);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let level = i32::from(key.level);
    // A tile is 2^(level + 8) dbu across, and the fixed point adds 16 bits.
    let shift = u32::try_from(level + 8 + 16).ok()?;
    let unit = 1i128.checked_shl(shift)?;
    let ox_fixed = i128::from(key.ix).checked_mul(unit)?;
    let oy_fixed = i128::from(key.iy).checked_mul(unit)?;
    let (cx, cy) = cam.centre();
    let dx = ox_fixed.checked_sub(cx)?;
    let dy = oy_fixed.checked_sub(cy)?;
    let ratio = 2f64.powi(level) / cam.scale();
    // The screen position of the tile's origin (its bottom left, y up in the tile).
    let sx = dx as f64 / FIX / cam.scale() + w / 2.0;
    let sy = h / 2.0 - dy as f64 / FIX / cam.scale();
    let side = f64::from(TILE_PX) * ratio;
    let reach = ratio; // the margin pixel
    let bounds = [sx - reach, sy - side - reach, sx + side + reach, sy + reach];
    if !(bounds.iter().all(|v| v.is_finite()) && ratio.is_finite() && ratio > 0.0) {
        return None;
    }
    if bounds[2] <= 0.0 || bounds[3] <= 0.0 || bounds[0] >= w || bounds[1] >= h {
        return None;
    }
    let scale = [(2.0 * ratio / w) as f32, (2.0 * ratio / h) as f32];
    let offset = [(2.0 * sx / w - 1.0) as f32, (1.0 - 2.0 * sy / h) as f32];
    Some((scale, offset, bounds))
}

/// The target pixels a tile owns, `[x, y, width, height]` from the top left; `None` when it owns
/// none (it is off the target, or finer than a pixel and between two pixel centres).
///
/// A pixel belongs to the tile whose edges enclose its centre. Each edge comes from one function of
/// the integer tile index, so the right edge of tile `ix` and the left edge of tile `ix + 1` are the
/// same number and the owned pixels of neighbours partition the target exactly, with no seam and no
/// pixel drawn twice, whatever the camera does. The renderer cuts every tile (and every outline) to
/// this rectangle, so anything that clips a coarser tile's scene to the area of finer ones (a
/// `Stand`) must use it as well, to meet an exact neighbour without a seam.
pub fn tile_pixels(cam: &Camera, key: TileKey) -> Option<[u32; 4]> {
    const FIX: f64 = 65_536.0;
    let [w, h] = cam.size();
    if w == 0 || h == 0 {
        return None;
    }
    let level = i32::from(key.level);
    let shift = u32::try_from(level + 8 + 16).ok()?;
    let unit = 1i128.checked_shl(shift)?;
    let (cx, cy) = cam.centre();
    let scale = cam.scale();
    // The screen position of the edge after `i` tiles, along x and along y (y is up in the world).
    let edge_x = |i: i128| -> Option<f64> {
        let d = i.checked_mul(unit)?.checked_sub(cx)?;
        Some(d as f64 / FIX / scale + f64::from(w) / 2.0)
    };
    let edge_y = |i: i128| -> Option<f64> {
        let d = i.checked_mul(unit)?.checked_sub(cy)?;
        Some(f64::from(h) / 2.0 - d as f64 / FIX / scale)
    };
    let (ix, iy) = (i128::from(key.ix), i128::from(key.iy));
    // Columns i with left <= i + 0.5 < right, which is [ceil(left - 0.5), ceil(right - 0.5)).
    let owned = |lo: f64, hi: f64, limit: u32| -> Option<(u32, u32)> {
        if !(lo.is_finite() && hi.is_finite()) {
            return None;
        }
        let first = (lo - 0.5).ceil().clamp(0.0, f64::from(limit)) as u32;
        let end = (hi - 0.5).ceil().clamp(0.0, f64::from(limit)) as u32;
        (first < end).then_some((first, end))
    };
    let (x0, x1) = owned(edge_x(ix)?, edge_x(ix + 1)?, w)?;
    // The tile's top edge on the screen is the edge after it in y.
    let (y0, y1) = owned(edge_y(iy + 1)?, edge_y(iy)?, h)?;
    Some([x0, y0, x1 - x0, y1 - y0])
}

/// The part of `a` that is also in `b`, both `[x, y, width, height]`.
fn intersect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[0].saturating_add(a[2]).min(b[0].saturating_add(b[2]));
    let y1 = a[1].saturating_add(a[3]).min(b[1].saturating_add(b[3]));
    (x0 < x1 && y0 < y1).then(|| [x0, y0, x1 - x0, y1 - y0])
}

/// What the scenes may take of the GPU share `share` when the target and frame buffers, `fixed`
/// bytes together, are charged first: what is left, but never less than a quarter of the share. The
/// floor keeps a large window drawing at a small `--memory-budget`; the excess shows in
/// [`LayoutRenderer::over_share`] and is not refused.
pub fn scene_limit(share: u64, fixed: u64) -> u64 {
    share.saturating_sub(fixed).max(share / 4)
}

/// `clip` cut to a target of `size`, or `None` when nothing is left.
fn clip_rect(clip: Option<[u32; 4]>, size: [u32; 2]) -> Option<[u32; 4]> {
    let [x, y, w, h] = clip.unwrap_or([0, 0, size[0], size[1]]);
    let x1 = x.saturating_add(w).min(size[0]);
    let y1 = y.saturating_add(h).min(size[1]);
    (x < x1 && y < y1).then(|| [x, y, x1 - x, y1 - y])
}

impl LayoutRenderer {
    /// A renderer for a surface of `TARGET_FORMAT`, which is what `render_still` and the tests
    /// copy into. `gpu_bytes` is the most scene data it keeps on the GPU.
    ///
    /// This installs an [`ErrorSink`] on the device, replacing the one it has: use it only for a
    /// device this renderer has to itself. For a device with more than one renderer, make the sink
    /// once and use [`with_sink`](LayoutRenderer::with_sink).
    pub fn standalone(device: &wgpu::Device, gpu_bytes: u64) -> LayoutRenderer {
        LayoutRenderer::standalone_with_surface_format(device, gpu_bytes, TARGET_FORMAT, 1)
    }

    /// A renderer whose [`paint`](LayoutRenderer::paint) draws into a pass of `surface` format and
    /// `samples` samples per pixel: egui's `RenderState::target_format` and the multisampling
    /// the window was opened with (1 unless it asked for more). The format is not sRGB (confirmed
    /// in Task 0); if it were, the colours on screen would come out lighter than the bytes
    /// `render_still` returns, and an error says so.
    ///
    /// `gpu_bytes` is the GPU share. The target and the frame buffers are charged to it first, the
    /// scenes get what is left but at least a quarter of it, and [`over_share`] says when the
    /// whole is more than the share.
    ///
    /// One renderer serves one view: its frame buffers are written by `prepare` and read when the
    /// encoder runs, so two `prepare`s before a submit would share them. A second view (a minimap)
    /// needs its own renderer.
    ///
    /// This installs a new [`ErrorSink`] on the device. A device has one uncaptured-error handler
    /// and one device-lost callback, so with several renderers on a device (or `render_still` on
    /// the window's) install the sink once with [`ErrorSink::install`] and make each renderer with
    /// [`with_sink`](LayoutRenderer::with_sink).
    ///
    /// [`over_share`]: LayoutRenderer::over_share
    pub fn standalone_with_surface_format(
        device: &wgpu::Device,
        gpu_bytes: u64,
        surface: wgpu::TextureFormat,
        samples: u32,
    ) -> LayoutRenderer {
        let sink = ErrorSink::install(device);
        LayoutRenderer::with_sink(device, gpu_bytes, surface, samples, sink)
    }

    /// Like [`standalone_with_surface_format`](LayoutRenderer::standalone_with_surface_format), reporting to `sink`,
    /// which must have been installed on `device` ([`ErrorSink::install`]). Renderers on one device
    /// share its sink, so [`errors`](LayoutRenderer::errors) and `clear_errors` are the device's.
    pub fn with_sink(
        device: &wgpu::Device,
        gpu_bytes: u64,
        surface: wgpu::TextureFormat,
        samples: u32,
        sink: ErrorSink,
    ) -> LayoutRenderer {
        let errors = sink;
        let (pipelines, broken) = scoped(&errors, device, || {
            Pipelines::new(device, surface, samples.max(1))
        });
        if surface.is_srgb() {
            errors.note(format!(
                "the surface format {surface:?} is sRGB: colours will not match render_still"
            ));
        }
        LayoutRenderer {
            pipelines,
            broken,
            frame: None,
            uniform_stride: u64::from(device.limits().min_uniform_buffer_offset_alignment)
                .max(TILE_UNIFORM_BYTES),
            scenes: HashMap::new(),
            aliases: HashMap::new(),
            scene_bytes: 0,
            limit: gpu_bytes,
            frames: 0,
            in_frame: false,
            view: None,
            spent: 0,
            failed: HashSet::new(),
            failed_state: None,
            evictions: 0,
            evictions_marked: 0,
            deferred: HashSet::new(),
            target: None,
            bound_size: None,
            composite_bind: None,
            sink: errors,
            uploads: 0,
            uploaded_bytes: 0,
            failures: AtomicU64::new(0),
            last_frame: FrameStats::default(),
        }
    }

    /// What the target and the frame's buffers take: they follow the window, not the layout.
    fn fixed_bytes(&self) -> u64 {
        let frame = self.frame.as_ref().map_or(0, |f| {
            f.uniforms.capacity as u64 * self.uniform_stride
                + f.colours.capacity as u64 * size_of::<[f32; 4]>() as u64
                + f.overlay.capacity as u64
        });
        self.target.as_ref().map_or(0, ViewTarget::bytes) + frame
    }

    /// Everything the renderer holds on the GPU: scenes, the target and the frame's buffers. A
    /// multisampled texture that is transient (see [`ViewTarget`]) is not counted.
    pub fn gpu_bytes(&self) -> u64 {
        self.scene_bytes + self.fixed_bytes()
    }

    /// What the uploaded scenes take.
    pub fn scene_gpu_bytes(&self) -> u64 {
        self.scene_bytes
    }

    /// The most scene bytes that may be resident now: [`scene_limit`] of the share and what the
    /// target and frame buffers take. Before the first `prepare` there is no target to charge
    /// yet, so the limit is the floor, a quarter of the share: whatever is uploaded before the
    /// first frame then fits the limit of every later frame, and an early upload cannot take room
    /// the window turns out to need.
    pub fn scene_limit(&self) -> u64 {
        if self.frames == 0 {
            self.limit / 4
        } else {
            scene_limit(self.limit, self.fixed_bytes())
        }
    }

    /// Changes the GPU share. The next `prepare` evicts down to the new limit, and scenes that
    /// were refused under the old one are tried again.
    pub fn set_gpu_bytes(&mut self, gpu_bytes: u64) {
        self.limit = gpu_bytes;
    }

    /// Whether the renderer holds more than its share: the window is large for the budget. The
    /// target is never refused for this; Task 17 turns it into a notice.
    pub fn over_share(&self) -> bool {
        self.gpu_bytes() > self.limit
    }

    /// Scenes and buffers the device refused to make (out of memory or a validation error).
    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    /// The messages the device reported or the renderer's own checks made, oldest first.
    /// The device's sink is shared, so this is every renderer's on the device. Once the device is
    /// lost the last message is always `GPU lost; reopen the window`.
    pub fn errors(&self) -> Vec<String> {
        self.sink.errors()
    }

    /// Forgets the messages collected so far (a lost device stays reported).
    pub fn clear_errors(&self) {
        self.sink.clear();
    }

    /// Whether the device is gone. `prepare` then does nothing and nothing is drawn; the window
    /// has to be reopened.
    pub fn is_lost(&self) -> bool {
        self.sink.is_lost()
    }

    /// Scenes whose content was put on the GPU, and the bytes of them; a scene already resident
    /// (by content) adds to neither.
    pub fn uploads(&self) -> (u64, u64) {
        (self.uploads, self.uploaded_bytes)
    }

    /// Distinct scene contents on the GPU.
    pub fn resident_scenes(&self) -> usize {
        self.scenes.len()
    }

    /// The content ids of the scenes on the GPU, in no particular order.
    pub fn resident_ids(&self) -> Vec<u128> {
        self.scenes.keys().copied().collect()
    }

    /// Whether `scene` is on the GPU now (its content, not only its address, is resident).
    pub fn is_resident(&self, scene: &Arc<TileScene>) -> bool {
        self.aliases
            .get(&(Arc::as_ptr(scene) as usize))
            .is_some_and(|a| self.scenes.contains_key(&a.id))
    }

    /// Scenes remembered as unable to be put on the GPU (see [`prepare`](LayoutRenderer::prepare)).
    pub fn failed_scenes(&self) -> usize {
        self.failed.len()
    }

    /// Scenes evicted from the GPU to stay within the share, over the renderer's life.
    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    /// What the last [`prepare`](LayoutRenderer::prepare) drew and left out.
    pub fn last_frame(&self) -> FrameStats {
        self.last_frame
    }

    /// The size of the target in pixels; `None` when the last frame was 0 x 0 or too big.
    pub fn target_size(&self) -> Option<[u32; 2]> {
        self.target.as_ref().map(ViewTarget::size)
    }

    /// The texture the last frame resolved to.
    pub fn resolved(&self) -> Option<&wgpu::Texture> {
        self.target.as_ref().map(ViewTarget::resolved)
    }

    /// Puts `scene` on the GPU unless its content is there already, evicting scenes not drawn in
    /// the latest frame (least recently drawn first) to make room. Returns whether it is resident
    /// afterwards. `false` means it is not there now: it would not fit the share even with
    /// everything else gone, it is too big for the device, it is flagged `over_budget`, the device
    /// is lost, it failed before and nothing has changed since, or the frame's upload allowance
    /// ([`UPLOAD_BYTES_PER_FRAME`]) is spent (try again after the next `prepare`). A scene bigger
    /// than the allowance is not refused for that: it lands when nothing else was uploaded.
    /// Never panics.
    pub fn upload(&mut self, device: &wgpu::Device, scene: &Arc<TileScene>) -> bool {
        if self.sink.is_lost() {
            return false;
        }
        let Some(id) = self.id_of(scene) else {
            return false;
        };
        self.forget_failures(None);
        self.ensure_resident(device, id, scene) == Residence::Resident
    }

    /// The content id of `scene`. The hash is taken once per scene (by address) and kept, so a
    /// scene that is deferred, evicted or refused is not hashed again; `None` for a scene flagged
    /// `over_budget`, which is never drawn.
    fn id_of(&mut self, scene: &Arc<TileScene>) -> Option<u128> {
        let address = Arc::as_ptr(scene) as usize;
        if let Some(a) = self.aliases.get(&address) {
            return Some(a.id);
        }
        if scene.over_budget {
            return None;
        }
        let id = content_id(scene);
        self.aliases.insert(
            address,
            Alias {
                scene: Arc::downgrade(scene),
                id,
            },
        );
        Some(id)
    }

    /// Makes the scene of content `id` resident if the allowance and the share allow.
    fn ensure_resident(&mut self, device: &wgpu::Device, id: u128, scene: &TileScene) -> Residence {
        let frame = self.frames;
        if let Some(s) = self.scenes.get_mut(&id) {
            if frame > 0 && self.in_frame {
                s.last_drawn = frame;
            }
            return Residence::Resident;
        }
        if self.failed.contains(&id) {
            return Residence::Refused;
        }
        let bytes = scene_gpu_size(scene);
        // The first upload of a window always goes, however big; the rest must fit the allowance.
        if self.spent > 0 && self.spent.saturating_add(bytes) > UPLOAD_BYTES_PER_FRAME {
            return Residence::Deferred;
        }
        let limit = self.scene_limit();
        if bytes > limit {
            // Too big for the share on its own, whatever else is drawn: a lasting failure.
            if self.refuse(id) {
                self.sink.note(format!(
                    "tile {:?}: a scene of {bytes} bytes is over the GPU share's scene limit of \
                     {limit} bytes; raise the memory budget or use a smaller window",
                    scene.key
                ));
            }
            return Residence::Refused;
        }
        if self.scene_bytes.saturating_add(bytes) > limit {
            // Only what was drawn this frame is safe from eviction. If that and the newcomer do
            // not fit, evicting the rest would not help; but this depends on what else is in
            // the frame (a stand-in goes when its tiles arrive), so it is not remembered.
            let pinned: u64 = self
                .scenes
                .values()
                .filter(|s| self.drawn_now(s))
                .map(|s| s.bytes)
                .sum();
            if pinned.saturating_add(bytes) > limit {
                return Residence::Refused;
            }
            self.evict_until(limit.saturating_sub(bytes));
        }
        let Some(mut gpu) = self.make_scene(device, scene) else {
            self.refuse(id);
            return Residence::Refused;
        };
        gpu.last_drawn = if self.in_frame { frame } else { 0 };
        self.scene_bytes += gpu.bytes;
        self.spent += gpu.bytes;
        self.uploads += 1;
        self.uploaded_bytes += gpu.bytes;
        self.scenes.insert(id, gpu);
        Residence::Resident
    }

    /// Remembers that `id` can not be put on the GPU however the frame looks, so it is not tried
    /// every frame. Returns whether it is new to the list.
    fn refuse(&mut self, id: u128) -> bool {
        if self.failed_state.is_none() {
            self.failed_state = Some(FailState {
                limit: self.scene_limit(),
                view: self.view,
            });
        }
        self.failed.insert(id)
    }

    /// Forgets the failed scenes when the scene limit has changed since the first of them failed
    /// (the share changed, or the target did), or `cam` is far from the view it failed in.
    fn forget_failures(&mut self, cam: Option<&Camera>) {
        let Some(state) = self.failed_state else {
            return;
        };
        let moved = match (state.view, cam) {
            (Some(mark), Some(cam)) => mark.moved_to(cam),
            _ => false,
        };
        if moved || state.limit != self.scene_limit() {
            self.failed.clear();
            self.failed_state = None;
        }
    }

    /// Whether `s` was drawn in the current frame (and so must not be evicted).
    fn drawn_now(&self, s: &GpuScene) -> bool {
        self.frames > 0 && s.last_drawn == self.frames
    }

    /// Evicts scenes not drawn this frame, least recently drawn first, until the scenes take at
    /// most `target` bytes or only drawn ones are left. The aliases stay: they hold the hash, and
    /// a scene whose content is not resident is uploaded again when it is asked for.
    fn evict_until(&mut self, target: u64) {
        if self.scene_bytes <= target {
            return;
        }
        let mut order: Vec<(u64, u128)> = self
            .scenes
            .iter()
            .filter(|(_, s)| !self.drawn_now(s))
            .map(|(id, s)| (s.last_drawn, *id))
            .collect();
        order.sort_unstable();
        for (_, id) in order {
            if self.scene_bytes <= target {
                break;
            }
            if let Some(s) = self.scenes.remove(&id) {
                self.scene_bytes -= s.bytes;
                self.evictions += 1;
            }
        }
    }

    fn make_scene(&self, device: &wgpu::Device, s: &TileScene) -> Option<GpuScene> {
        // The sizes come from the lengths, so a scene too big for a buffer is refused before any
        // CPU copy of it is made.
        let bytes = scene_gpu_size(s);
        let limits = device.limits();
        let vertex_len = size_of_val(s.vertices.as_slice()) as u64;
        let index_len = size_of_val(s.indices.as_slice()) as u64;
        let line_len = (s.outlines.len() * 8 * size_of::<OutlinePoint>()) as u64;
        let frame_len = size_of_val(s.frames.as_slice()) as u64;
        let block_len = (s.coverage.len() * BLOCK_WORDS * size_of::<u32>()) as u64;
        let (inst_v, inst_i, run_len, offset_len, run_frame_len) = run_lengths(s);
        let storage = limits.max_storage_buffer_binding_size;
        if vertex_len
            .max(index_len)
            .max(line_len)
            .max(frame_len)
            .max(inst_v as u64)
            .max(inst_i as u64)
            > limits.max_buffer_size
            || block_len > storage
            || run_len as u64 > storage
            || offset_len as u64 > storage
            || run_frame_len as u64 > storage
        {
            self.sink.note(format!(
                "tile {:?}: a scene of {bytes} bytes does not fit one GPU buffer",
                s.key
            ));
            return None;
        }
        let blocks = block_words(s);
        let lines = outline_points(s);
        let runs = gpu_runs(s);
        let no_offsets = [[0i32; 2]];
        let offsets: &[[i32; 2]] = if s.run_offsets.is_empty() {
            &no_offsets
        } else {
            &s.run_offsets
        };
        let no_frames = [RunFrameEdge {
            a: [0.0; 2],
            b: [0.0; 2],
            slot: 0,
            run: 0,
        }];
        let run_frames: &[RunFrameEdge] = if s.run_frames.is_empty() {
            &no_frames
        } else {
            &s.run_frames
        };
        let vertex_bytes = s.vertices.as_slice().as_bytes();
        let index_bytes = s.indices.as_slice().as_bytes();
        let block_bytes = blocks.as_slice().as_bytes();
        let line_bytes = lines.as_slice().as_bytes();
        let buffer = |label, contents: &[u8], usage| {
            (!contents.is_empty()).then(|| {
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents,
                    usage,
                })
            })
        };
        let (made, failed) = scoped(&self.sink, device, || {
            let blocks_buffer = buffer("rectilis blocks", block_bytes, wgpu::BufferUsages::STORAGE);
            let blocks = blocks_buffer.map(|b| {
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("rectilis blocks"),
                    layout: &self.pipelines.blocks_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: b.as_entire_binding(),
                    }],
                });
                (b, bind)
            });
            let runs = (!s.runs.is_empty()).then(|| {
                let make = |label, contents: &[u8], usage| {
                    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some(label),
                        contents,
                        usage,
                    })
                };
                let records = make(
                    "rectilis runs",
                    runs.as_slice().as_bytes(),
                    wgpu::BufferUsages::STORAGE,
                );
                let offsets = make(
                    "rectilis run offsets",
                    offsets.as_bytes(),
                    wgpu::BufferUsages::STORAGE,
                );
                let frames = make(
                    "rectilis run frames",
                    run_frames.as_bytes(),
                    wgpu::BufferUsages::STORAGE,
                );
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("rectilis runs"),
                    layout: &self.pipelines.runs_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: records.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: offsets.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: frames.as_entire_binding(),
                        },
                    ],
                });
                GpuRuns {
                    vertices: make(
                        "rectilis instanced vertices",
                        s.inst_vertices.as_slice().as_bytes(),
                        wgpu::BufferUsages::VERTEX,
                    ),
                    indices: make(
                        "rectilis instanced indices",
                        s.inst_indices.as_slice().as_bytes(),
                        wgpu::BufferUsages::INDEX,
                    ),
                    _runs: records,
                    _offsets: offsets,
                    _frames: frames,
                    bind,
                    runs: s.runs.clone(),
                }
            });
            GpuScene {
                runs,
                vertices: buffer(
                    "rectilis vertices",
                    vertex_bytes,
                    wgpu::BufferUsages::VERTEX,
                ),
                indices: buffer("rectilis indices", index_bytes, wgpu::BufferUsages::INDEX),
                index_count: s.indices.len() as u32,
                blocks,
                block_count: s.coverage.len() as u32,
                lines: buffer("rectilis outlines", line_bytes, wgpu::BufferUsages::VERTEX),
                line_vertices: lines.len() as u32,
                frames: buffer(
                    "rectilis frames",
                    s.frames.as_slice().as_bytes(),
                    wgpu::BufferUsages::VERTEX,
                ),
                frame_count: s.frames.len() as u32,
                bytes,
                last_drawn: 0,
            }
        });
        if failed {
            self.failures.fetch_add(1, Ordering::Relaxed);
            // Buffers that failed to be made are invalid: binding one would spoil the frame.
            return None;
        }
        Some(made)
    }

    /// Drops the scenes nothing refers to any more.
    fn prune(&mut self) {
        self.aliases.retain(|_, a| a.scene.strong_count() > 0);
        let live: std::collections::HashSet<u128> = self.aliases.values().map(|a| a.id).collect();
        let before = self.scenes.len();
        self.scenes.retain(|id, _| live.contains(id));
        self.failed.retain(|id| live.contains(id));
        if self.scenes.len() != before {
            self.scene_bytes = self.scenes.values().map(|s| s.bytes).sum();
        }
    }

    /// Makes room for `tiles`, `colours` and `overlay_bytes` in the frame's buffers.
    fn ensure_frame(
        &mut self,
        device: &wgpu::Device,
        tiles: usize,
        colours: usize,
        looks: usize,
        overlay_bytes: usize,
    ) -> bool {
        let need_tiles = tiles.max(MIN_TILES);
        let need_colours = colours.max(MIN_COLOURS);
        let need_looks = looks.max(LOOK_WORDS * MIN_COLOURS);
        let need_overlay = overlay_bytes.max(4096);
        let fits = self.frame.as_ref().is_some_and(|f| {
            f.uniforms.capacity >= need_tiles
                && f.colours.capacity >= need_colours
                && f.looks.capacity >= need_looks
                && f.overlay.capacity >= need_overlay
        });
        if fits {
            return true;
        }
        let old = self.frame.take();
        let grow = |old: Option<&Grown>, need: usize, unit: u64, usage, label| -> Grown {
            if let Some(g) = old
                && g.capacity >= need
            {
                return Grown {
                    buffer: g.buffer.clone(),
                    capacity: g.capacity,
                };
            }
            let capacity = need.next_power_of_two();
            Grown {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: capacity as u64 * unit,
                    usage: usage | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                capacity,
            }
        };
        let stride = self.uniform_stride;
        let (frame, failed) = scoped(&self.sink, device, || {
            let uniforms = grow(
                old.as_ref().map(|f| &f.uniforms),
                need_tiles,
                stride,
                wgpu::BufferUsages::UNIFORM,
                "rectilis tiles",
            );
            let colours = grow(
                old.as_ref().map(|f| &f.colours),
                need_colours,
                size_of::<[f32; 4]>() as u64,
                wgpu::BufferUsages::STORAGE,
                "rectilis colours",
            );
            let looks = grow(
                old.as_ref().map(|f| &f.looks),
                need_looks,
                size_of::<u32>() as u64,
                wgpu::BufferUsages::STORAGE,
                "rectilis looks",
            );
            let overlay = grow(
                old.as_ref().map(|f| &f.overlay),
                need_overlay,
                1,
                wgpu::BufferUsages::VERTEX,
                "rectilis overlay",
            );
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rectilis frame"),
                layout: &self.pipelines.frame_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &uniforms.buffer,
                            offset: 0,
                            size: NonZeroU64::new(TILE_UNIFORM_BYTES),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: colours.buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: looks.buffer.as_entire_binding(),
                    },
                ],
            });
            Frame {
                uniforms,
                colours,
                looks,
                overlay,
                bind,
            }
        });
        if failed {
            // The buffers are invalid; a pass that bound them would spoil the encoder.
            self.failures.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.frame = Some(frame);
        true
    }

    /// Draws `tiles` into the view target, in the order given (a later one over an earlier), and
    /// resolves it. Run it inside egui's `CallbackTrait::prepare` with the encoder egui gives, or
    /// with an encoder of your own. A camera of size 0 x 0 (or one too big for the device) draws
    /// nothing and leaves no target, and [`paint`](LayoutRenderer::paint) then does nothing.
    ///
    /// A scene not yet on the GPU is uploaded first, within the frame's allowance
    /// ([`UPLOAD_BYTES_PER_FRAME`], with the first scene always allowed) and the share: scenes not
    /// drawn this frame are evicted, least recently drawn first, to make room, and one that still
    /// cannot fit is left out and remembered as failed. A failed scene is not tried again until the
    /// scene limit changes (the share, or the window size) or the camera has moved substantially
    /// from where the first failure happened (its scale at least doubled or halved, or its
    /// centre moved more than half the view's width or height), which empties the whole list.
    /// A scene waiting for the allowance is not a failure and is tried every frame. A tile whose
    /// generation has no layer list (`StyleSheet::layers_of` gives `None`) is left out this frame.
    ///
    /// When the device is lost this does nothing (and [`errors`](LayoutRenderer::errors) says so).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        cam: &Camera,
        tiles: &[TileDraw],
        styles: &StyleSheet<'_>,
        background: [u8; 3],
        overlay: &Overlay,
    ) {
        // A non-blocking poll runs the device-lost callback if the loss has happened, so a frame
        // after a loss does not start by calling into a dead device.
        let _ = device.poll(wgpu::PollType::Poll);
        self.frames += 1;
        self.in_frame = true;
        self.prepare_frame(
            device, queue, encoder, cam, tiles, styles, background, overlay,
        );
        self.in_frame = false;
        self.last_frame.evicted = (self.evictions - self.evictions_marked) as usize;
        self.evictions_marked = self.evictions;
        // The allowance starts afresh for whatever uploads before the next frame ends.
        self.spent = 0;
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        cam: &Camera,
        tiles: &[TileDraw],
        styles: &StyleSheet<'_>,
        background: [u8; 3],
        overlay: &Overlay,
    ) {
        self.last_frame = FrameStats::default();
        if self.sink.is_lost() {
            self.release_all();
            return;
        }
        self.prune();
        let size = cam.size();
        let (made, failed) = scoped(&self.sink, device, || {
            ViewTarget::ensure(&mut self.target, device, size)
        });
        if failed {
            // A texture the device refused is invalid: do not keep it or draw into it.
            self.target = None;
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
        if !made || failed || self.broken {
            self.composite_bind = None;
            self.bound_size = None;
            if !failed && !self.broken && size[0] != 0 && size[1] != 0 {
                self.sink.note(format!(
                    "a {} x {} target is bigger than this device can make",
                    size[0], size[1]
                ));
            }
            return;
        }
        if self.composite_bind.is_none() || self.bound_size != self.target_size() {
            self.composite_bind = self.target.as_ref().map(|t| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("rectilis composite"),
                    layout: &self.pipelines.composite_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&t.resolve_view),
                    }],
                })
            });
            self.bound_size = self.target_size();
        }

        // Which scenes can be drawn, where, and in which colours. First every tile is placed and
        // its scene found, so that the scenes already resident are marked as drawn this frame
        // before anything is evicted for a newcomer.
        struct Wanted {
            tile: usize,
            id: u128,
            clip: [u32; 4],
            /// A tile pixel in target pixels.
            ratio: f64,
            scale: [f32; 2],
            offset: [f32; 2],
            base: u32,
            count: u32,
        }
        struct Planned {
            id: u128,
            uniform: usize,
            clip: [u32; 4],
            ratio: f64,
        }
        let mut stats = FrameStats::default();
        let mut tables = ColourTables::new(styles, background);
        let mut wanted: Vec<Wanted> = Vec::with_capacity(tiles.len());
        self.forget_failures(Some(cam));
        self.view = Some(ViewMark::of(cam));
        for (tile, t) in tiles.iter().enumerate() {
            // The pixels the tile owns, within the clip the caller gave.
            let owned = tile_pixels(cam, t.scene.key)
                .and_then(|own| clip_rect(t.clip, size).and_then(|clip| intersect(own, clip)));
            let (Some(clip), Some((scale, offset, _))) = (owned, place_tile(cam, t.scene.key))
            else {
                stats.culled += 1;
                continue;
            };
            let Some((base, count)) = tables.of(t.scene.generation, t.dimmed) else {
                stats.no_layers += 1;
                continue;
            };
            let Some(id) = self.id_of(&t.scene) else {
                stats.not_resident += 1;
                continue;
            };
            let frame = self.frames;
            if let Some(s) = self.scenes.get_mut(&id) {
                s.last_drawn = frame;
            }
            wanted.push(Wanted {
                tile,
                id,
                clip,
                ratio: 2f64.powi(i32::from(t.scene.key.level)) / cam.scale(),
                scale,
                offset,
                base,
                count,
            });
        }
        // A larger window may have left the scenes over the limit.
        let limit = self.scene_limit();
        self.evict_until(limit);
        // Scenes deferred last frame are tried first, so a scene too big to share a frame with
        // others is not pushed back for ever by newcomers ahead of it in the list.
        let mut order: Vec<usize> = (0..wanted.len()).collect();
        order.sort_by_key(|&i| !self.deferred.contains(&wanted[i].id));
        let mut residence = vec![Residence::Refused; wanted.len()];
        let mut deferred_now: HashSet<u128> = HashSet::new();
        for i in order {
            let w = &wanted[i];
            residence[i] = self.ensure_resident(device, w.id, &tiles[w.tile].scene);
            if residence[i] == Residence::Deferred {
                deferred_now.insert(w.id);
            }
        }
        self.deferred = deferred_now;
        let mut planned: Vec<Planned> = Vec::with_capacity(wanted.len());
        let mut uniforms: Vec<u8> = Vec::new();
        for (w, r) in wanted.iter().zip(&residence) {
            match r {
                Residence::Resident => {}
                Residence::Deferred => {
                    stats.deferred += 1;
                    continue;
                }
                Residence::Refused => {
                    stats.not_resident += 1;
                    continue;
                }
            }
            let uniform = planned.len();
            let [cx, cy, cw, ch] = w.clip.map(|v| v as f32);
            let u = TileUniform {
                clip: [cx, cy, cx + cw, cy + ch],
                view: size.map(|v| v as f32),
                scale: w.scale,
                offset: w.offset,
                colour_base: w.base,
                colour_count: w.count,
            };
            uniforms.resize((uniform + 1) * self.uniform_stride as usize, 0);
            let at = uniform * self.uniform_stride as usize;
            uniforms[at..at + size_of::<TileUniform>()].copy_from_slice(u.as_bytes());
            planned.push(Planned {
                id: w.id,
                uniform,
                clip: w.clip,
                ratio: w.ratio,
            });
        }
        stats.drawn = planned.len();
        self.last_frame = stats;

        let (overlay_vertices, fill_vertices) = overlay_vertices(cam, overlay);
        let overlay_bytes = overlay_vertices.as_slice().as_bytes();
        let looks = tables.looks();
        if !self.ensure_frame(
            device,
            planned.len(),
            tables.rows.len(),
            looks.len(),
            overlay_bytes.len(),
        ) {
            return;
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        if !uniforms.is_empty() {
            queue.write_buffer(&frame.uniforms.buffer, 0, &uniforms);
        }
        if !tables.rows.is_empty() {
            queue.write_buffer(&frame.colours.buffer, 0, tables.rows.as_slice().as_bytes());
            queue.write_buffer(&frame.looks.buffer, 0, looks.as_slice().as_bytes());
        }
        if !overlay_bytes.is_empty() {
            queue.write_buffer(&frame.overlay.buffer, 0, overlay_bytes);
        }

        let Some(target) = self.target.as_ref() else {
            return;
        };
        let [r, g, b] = background.map(|v| f64::from(v) / 255.0);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("rectilis tiles"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.msaa_view,
                resolve_target: Some(&target.resolve_view),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                    // Only the resolved texture is kept.
                    store: wgpu::StoreOp::Discard,
                },
            })],
            ..Default::default()
        });
        for p in &planned {
            let Some(scene) = self.scenes.get(&p.id) else {
                continue;
            };
            let offset = [(p.uniform as u64 * self.uniform_stride) as u32];
            let [x, y, w, h] = p.clip;
            pass.set_scissor_rect(x, y, w, h);
            // The scene's own triangles, broken where a run is drawn among them.
            let own = |pass: &mut wgpu::RenderPass<'_>, from: u32, to: u32| {
                if let (Some(v), Some(i)) = (&scene.vertices, &scene.indices)
                    && to > from
                {
                    pass.set_pipeline(&self.pipelines.fill);
                    pass.set_bind_group(0, &frame.bind, &offset);
                    pass.set_vertex_buffer(0, v.slice(..));
                    pass.set_index_buffer(i.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(from..to, 0, 0..1);
                }
            };
            let mut drawn = 0;
            if let Some(runs) = &scene.runs {
                for r in &runs.runs {
                    let at = r.at.min(scene.index_count);
                    own(&mut pass, drawn, at);
                    drawn = drawn.max(at);
                    pass.set_pipeline(&self.pipelines.fill_instanced);
                    pass.set_bind_group(0, &frame.bind, &offset);
                    pass.set_bind_group(1, &runs.bind, &[]);
                    pass.set_vertex_buffer(0, runs.vertices.slice(..));
                    pass.set_index_buffer(runs.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(
                        r.first_index..r.first_index + r.index_count,
                        0,
                        0..r.instances,
                    );
                }
            }
            own(&mut pass, drawn, scene.index_count);
            if let Some((_, bind)) = &scene.blocks {
                pass.set_pipeline(&self.pipelines.coverage);
                pass.set_bind_group(0, &frame.bind, &offset);
                pass.set_bind_group(1, bind, &[]);
                pass.draw(0..6, 0..scene.block_count);
            }
            if let Some(l) = &scene.lines {
                pass.set_pipeline(&self.pipelines.tile_lines);
                pass.set_bind_group(0, &frame.bind, &offset);
                pass.set_vertex_buffer(0, l.slice(..));
                pass.draw(0..scene.line_vertices, 0..1);
            }
            // Outlines last, over every fill of the tile, as `rectilis render` draws them over
            // every fill of the picture: the scene's own edges, broken where a run's are drawn
            // among them. A run whose copies are too small on screen has none drawn.
            let own_frames = |pass: &mut wgpu::RenderPass<'_>, from: u32, to: u32| {
                if let Some(f) = &scene.frames
                    && to > from
                {
                    pass.set_pipeline(&self.pipelines.tile_frames);
                    pass.set_bind_group(0, &frame.bind, &offset);
                    pass.set_vertex_buffer(0, f.slice(..));
                    pass.draw(0..6, from..to);
                }
            };
            let mut framed = 0;
            if let Some(runs) = &scene.runs {
                for (r, rf) in runs
                    .runs
                    .iter()
                    .filter_map(|r| r.frame.map(|rf| (r, rf)))
                    .filter(|(_, rf)| outline_shown(f64::from(rf.size) * p.ratio))
                {
                    let at = rf.at.min(scene.frame_count);
                    own_frames(&mut pass, framed, at);
                    framed = framed.max(at);
                    pass.set_pipeline(&self.pipelines.run_frames);
                    pass.set_bind_group(0, &frame.bind, &offset);
                    pass.set_bind_group(1, &runs.bind, &[]);
                    pass.draw(rf.first * 6..(rf.first + rf.count) * 6, 0..r.instances);
                }
            }
            own_frames(&mut pass, framed, scene.frame_count);
        }
        if !overlay_vertices.is_empty() {
            pass.set_scissor_rect(0, 0, size[0], size[1]);
            pass.set_vertex_buffer(0, frame.overlay.buffer.slice(..overlay_bytes.len() as u64));
            let fills = fill_vertices as u32;
            if fills > 0 {
                pass.set_pipeline(&self.pipelines.overlay_fills);
                pass.draw(0..fills, 0..1);
            }
            pass.set_pipeline(&self.pipelines.overlay_lines);
            pass.draw(fills..overlay_vertices.len() as u32, 0..1);
        }
    }

    /// Lets go of everything on the GPU (the device is gone).
    fn release_all(&mut self) {
        self.scenes.clear();
        self.aliases.clear();
        self.scene_bytes = 0;
        self.frame = None;
        self.target = None;
        self.composite_bind = None;
        self.bound_size = None;
        self.failed.clear();
        self.failed_state = None;
    }

    /// Draws the resolved target as one quad into `pass`, over the pass's viewport, texel for
    /// texel. Does nothing before the first frame and after a frame of size 0 x 0. The pass
    /// is egui's, whatever its sample count.
    pub fn paint(&self, pass: &mut wgpu::RenderPass<'static>) {
        let Some(bind) = &self.composite_bind else {
            return;
        };
        pass.set_pipeline(&self.pipelines.composite);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..6, 0..1);
    }
}

/// The colour of each layer slot for each generation drawn this frame.
struct ColourTables<'a> {
    sheet: &'a StyleSheet<'a>,
    /// Position of each layer of `sheet.current`.
    positions: Option<BTreeMap<LayerKey, usize>>,
    /// The colours of every table, `[r, g, b, visible]`, a table being its slots and then the
    /// neutral and depth-cut colours.
    rows: Vec<[f32; 4]>,
    /// Two words for each row: its stipple (an index into `stipples`, plus one; 0 for a solid
    /// fill) and its outline (`frame_word`).
    heads: Vec<[u32; LOOK_WORDS]>,
    /// Each different stipple of this frame once: width, height, then its rows.
    stipples: Vec<u32>,
    /// Where each stipple starts in `stipples`.
    stipple_at: HashMap<Stipple, u32>,
    by_generation: HashMap<(u64, bool), Option<(u32, u32)>>,
    /// What a dimmed table's colours are taken towards.
    background: [u8; 3],
}

impl<'a> ColourTables<'a> {
    fn new(sheet: &'a StyleSheet<'a>, background: [u8; 3]) -> ColourTables<'a> {
        ColourTables {
            sheet,
            positions: None,
            rows: Vec::new(),
            heads: Vec::new(),
            stipples: Vec::new(),
            stipple_at: HashMap::new(),
            by_generation: HashMap::new(),
            background,
        }
    }

    /// Where the table of `generation` starts and how many slots it has; `None` when the layer
    /// list of the generation is gone.
    fn of(&mut self, generation: u64, dimmed: bool) -> Option<(u32, u32)> {
        if let Some(t) = self.by_generation.get(&(generation, dimmed)) {
            return *t;
        }
        let table = self.make(generation, dimmed);
        self.by_generation.insert((generation, dimmed), table);
        table
    }

    /// `colour` as a table holds it: taken [`CONTEXT_DIM`] of the way towards the background
    /// when the table is dimmed, by the byte the strength is carried in as `rectilis render`
    /// dims by it.
    fn shade(&self, colour: [u8; 3], dimmed: bool) -> [f32; 3] {
        let a = if dimmed {
            f32::from(alpha_byte(CONTEXT_DIM)) / 255.0
        } else {
            0.0
        };
        let mut out = [0.0; 3];
        for ((o, c), b) in out.iter_mut().zip(colour).zip(self.background) {
            *o = (f32::from(c) * (1.0 - a) + f32::from(b) * a) / 255.0;
        }
        out
    }

    fn make(&mut self, generation: u64, dimmed: bool) -> Option<(u32, u32)> {
        let layers = (self.sheet.layers_of)(generation)?;
        let same = layers.as_slice() == self.sheet.current;
        if !same && self.positions.is_none() {
            let mut positions = BTreeMap::new();
            for (i, key) in self.sheet.current.iter().enumerate() {
                positions.entry(*key).or_insert(i);
            }
            self.positions = Some(positions);
        }
        let base = u32::try_from(self.rows.len()).ok()?;
        let slots = layers.len().max(1);
        for slot in 0..slots {
            let at = if same {
                Some(slot)
            } else {
                layers
                    .get(slot)
                    .and_then(|k| self.positions.as_ref().and_then(|p| p.get(k).copied()))
            };
            let style = at.and_then(|i| self.sheet.styles.get(i));
            let (colour, visible) = match at {
                Some(i) => (self.sheet.styles.colour(i), self.sheet.styles.visible(i)),
                None => (default_colour(slot), true),
            };
            let [r, g, b] = self.shade(colour, dimmed);
            self.rows.push([r, g, b, f32::from(u8::from(visible))]);
            let stipple = match style {
                Some(s) if !s.stipple.is_solid() => self.stipple(&s.stipple),
                _ => 0,
            };
            // A dimmed table's outlines are dimmed with its fills, as `rectilis render` dims both.
            let frame = style.map_or(0, |s| {
                let colour = s.frame.map(|c| {
                    self.shade(c, dimmed)
                        .map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8)
                });
                frame_word(colour, s.width)
            });
            // A solid line is a pattern of one drawn pixel.
            let (length, bits) = style.map_or((1, 1), |s| (s.line.length(), s.line.bits()));
            self.heads.push([stipple, frame, length, bits]);
        }
        // The two rows past the slots, in the order `common.wgsl` reads them: the neutral colour
        // at `colour_count`, then the depth cut's at `colour_count + 1`.
        for colour in [NEUTRAL, DEPTH_CUT] {
            let [r, g, b] = self.shade(colour, dimmed);
            self.rows.push([r, g, b, 1.0]);
            self.heads.push([0, 0, 1, 1]);
        }
        Some((base, u32::try_from(slots).ok()?))
    }
}

impl ColourTables<'_> {
    /// Where `stipple` is in `stipples`, plus one, putting it there the first time.
    fn stipple(&mut self, stipple: &Stipple) -> u32 {
        if let Some(at) = self.stipple_at.get(stipple) {
            return *at + 1;
        }
        let at = self.stipples.len() as u32;
        self.stipples.push(stipple.width());
        self.stipples.push(stipple.height());
        self.stipples.extend_from_slice(stipple.rows());
        self.stipple_at.insert(stipple.clone(), at);
        at + 1
    }

    /// The `looks` buffer of `common.wgsl`: the heads of every row, then the stipples, each head
    /// naming where its stipple is in the whole buffer.
    fn looks(&self) -> Vec<u32> {
        let start = (self.heads.len() * LOOK_WORDS) as u32;
        let mut out = Vec::with_capacity(self.heads.len() * LOOK_WORDS + self.stipples.len());
        for [stipple, frame, length, bits] in &self.heads {
            out.push(if *stipple == 0 {
                0
            } else {
                start + stipple - 1
            });
            out.extend([*frame, *length, *bits]);
        }
        out.extend_from_slice(&self.stipples);
        out
    }
}

/// An outline as one word: red, green and blue in the low three bytes and the width in pixels in
/// the top one, 0 for none.
fn frame_word(frame: Option<[u8; 3]>, width: u32) -> u32 {
    match frame {
        Some([r, g, b]) => {
            u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16 | width.clamp(1, 255) << 24
        }
        None => 0,
    }
}

/// The part of the segment `a`-`b` (target pixels) inside `[lo, hi]` on both axes, by parametric
/// clipping, so a far endpoint keeps the segment's slope instead of being pulled in per axis.
fn clip_segment(
    a: [f64; 2],
    b: [f64; 2],
    lo: [f64; 2],
    hi: [f64; 2],
) -> Option<([f64; 2], [f64; 2])> {
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for axis in 0..2 {
        let d = b[axis] - a[axis];
        for (p, q) in [(-d, a[axis] - lo[axis]), (d, hi[axis] - a[axis])] {
            if p == 0.0 {
                if q < 0.0 {
                    return None;
                }
            } else {
                let r = q / p;
                if p < 0.0 {
                    t0 = t0.max(r);
                } else {
                    t1 = t1.min(r);
                }
            }
        }
    }
    (t0 <= t1).then(|| {
        let at = |t: f64| [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
        (at(t0), at(t1))
    })
}

/// The two triangles that cover the pixels `[x0, y0, x1, y1]` (half-open, in target pixels) in
/// `colour`, on a target `w` by `h`.
fn quad(out: &mut Vec<OverlayVertex>, [w, h]: [f64; 2], px: [f64; 4], colour: [u8; 4]) {
    let [x0, y0, x1, y1] = px;
    for [x, y] in [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]] {
        out.push(OverlayVertex {
            clip: [(x * 2.0 / w - 1.0) as f32, (1.0 - y * 2.0 / h) as f32],
            colour,
        });
    }
}

/// The overlay's vertices in clip space, with how many of them come first as the triangles of its
/// fills and outlines; the rest are a line list, snapped to pixel centres, each segment cut to the
/// target (and a pixel around it) first.
fn overlay_vertices(cam: &Camera, overlay: &Overlay) -> (Vec<OverlayVertex>, usize) {
    let [w, h] = cam.size().map(f64::from);
    if w <= 0.0 || h <= 0.0 {
        return (Vec::new(), 0);
    }
    let mut out = Vec::new();
    for f in &overlay.fills {
        let (a, b) = (
            cam.world_to_screen(Point::new(f.rect.min.x, f.rect.max.y)),
            cam.world_to_screen(Point::new(f.rect.max.x, f.rect.min.y)),
        );
        if !(a.iter().chain(&b).all(|v| v.is_finite())) {
            continue;
        }
        // On the whole pixels the rule covers, cut to the target so a rectangle far bigger than
        // the screen stays in range.
        let span = |lo: f64, hi: f64, size: f64| {
            let (first, end) = pixel_span(lo.clamp(-1.0, size + 1.0), hi.clamp(-1.0, size + 1.0));
            (first as f64, end as f64)
        };
        let (x0, x1) = span(a[0], b[0], w);
        let (y0, y1) = span(a[1], b[1], h);
        quad(&mut out, [w, h], [x0, y0, x1, y1], f.colour);
    }
    // Past a pixel beyond the target nothing shows, so a coordinate is cut there first and a
    // piece far bigger than the screen stays in range.
    let held = |p: [f64; 2]| [p[0].clamp(-2.0, w + 2.0), p[1].clamp(-2.0, h + 2.0)];
    for o in &overlay.outlines {
        let mut corners: Option<([f64; 2], [f64; 2])> = None;
        for ring in &o.piece {
            let pts: Vec<[f64; 2]> = ring
                .points
                .iter()
                .map(|&p| cam.world_to_screen(p))
                .collect();
            if !pts.iter().flatten().all(|v| v.is_finite()) {
                continue;
            }
            for (i, &from) in pts.iter().enumerate() {
                let to = pts[(i + 1) % pts.len()];
                corners = Some(corners.map_or((from, from), |(lo, hi)| {
                    (
                        [lo[0].min(from[0]), lo[1].min(from[1])],
                        [hi[0].max(from[0]), hi[1].max(from[1])],
                    )
                }));
                // Only a rectilinear ring has an inside row or column; another edge (not one a
                // check or a difference writes) is drawn as a line below.
                if let Some(px) = edge_pixels(held(from), held(to)) {
                    quad(&mut out, [w, h], px.map(|v| v as f64), o.colour);
                }
            }
        }
        if let Some((lo, hi)) = corners
            && let Some([l, t, r, b]) = mark_box(lo, hi)
        {
            let (l, t, r, b) = (l as f64, t as f64, r as f64, b as f64);
            for side in [
                [l, t, r + 1.0, t + 1.0],
                [l, b, r + 1.0, b + 1.0],
                [l, t, l + 1.0, b + 1.0],
                [r, t, r + 1.0, b + 1.0],
            ] {
                quad(&mut out, [w, h], side, o.colour);
            }
        }
    }
    let fills = out.len();
    let snap = |v: f64| v.floor() + 0.5;
    let clip = |p: [f64; 2]| {
        [
            (snap(p[0]) * 2.0 / w - 1.0) as f32,
            (1.0 - snap(p[1]) * 2.0 / h) as f32,
        ]
    };
    let mut segment = |a: Point, b: Point, colour: [u8; 4]| {
        let (a, b) = (cam.world_to_screen(a), cam.world_to_screen(b));
        if !(a.iter().chain(&b).all(|v| v.is_finite())) {
            return;
        }
        if let Some((a, b)) = clip_segment(a, b, [-1.0, -1.0], [w + 1.0, h + 1.0]) {
            out.push(OverlayVertex {
                clip: clip(a),
                colour,
            });
            out.push(OverlayVertex {
                clip: clip(b),
                colour,
            });
        }
    };
    for o in &overlay.outlines {
        for ring in &o.piece {
            let pts = &ring.points;
            for (i, &from) in pts.iter().enumerate() {
                let to = pts[(i + 1) % pts.len()];
                if from.x != to.x && from.y != to.y {
                    segment(from, to, o.colour);
                }
            }
        }
    }
    for l in &overlay.lines {
        segment(l.from, l.to, l.colour);
    }
    for b in &overlay.boxes {
        let r = b.rect;
        let corners = [
            Point::new(r.min.x, r.min.y),
            Point::new(r.max.x, r.min.y),
            Point::new(r.max.x, r.max.y),
            Point::new(r.min.x, r.max.y),
        ];
        for i in 0..4 {
            segment(corners[i], corners[(i + 1) % 4], b.colour);
        }
    }
    (out, fills)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `BlockSlot::code` writes the word a coverage block's header carries, and `coverage.wgsl`
    /// reads it back by two literals of its own. A shader reading a different word draws a
    /// layer's colour where a summary belongs, and nothing type-checks it: the shaders are text.
    #[test]
    fn the_slot_sentinels_match_the_shaders() {
        assert_eq!(BlockSlot::Neutral.code(), 0xffff_ffff);
        assert_eq!(BlockSlot::DepthCut.code(), 0xffff_fffe);
        assert_eq!(BlockSlot::Layer(7).code(), 7);
        assert!(COVERAGE.contains("const NEUTRAL_SLOT: u32 = 0xffffffffu;"));
        assert!(COVERAGE.contains("const DEPTH_SLOT: u32 = 0xfffffffeu;"));
        // No layer slot can reach either sentinel: a tile has at most `MAX_SCENE_SLOTS` of them.
        assert!((crate::scene::MAX_SCENE_SLOTS as u32) < BlockSlot::DepthCut.code());
    }

    fn cam(x: i64, y: i64, scale: f64) -> Camera {
        Camera::new(
            (i128::from(x) << 16, i128::from(y) << 16),
            scale,
            [200, 100],
        )
    }

    #[test]
    fn a_view_has_moved_when_it_zoomed_a_factor_of_two_or_went_half_a_view_across() {
        let mark = ViewMark::of(&cam(0, 0, 1.0));
        assert!(!mark.moved_to(&cam(0, 0, 1.0)));
        assert!(!mark.moved_to(&cam(99, 49, 1.0)), "under half a view");
        assert!(mark.moved_to(&cam(101, 0, 1.0)), "more than half the width");
        assert!(
            mark.moved_to(&cam(0, -51, 1.0)),
            "more than half the height"
        );
        assert!(!mark.moved_to(&cam(0, 0, 1.9)));
        assert!(!mark.moved_to(&cam(0, 0, 0.6)));
        assert!(mark.moved_to(&cam(0, 0, 2.0)));
        assert!(mark.moved_to(&cam(0, 0, 0.4)));
    }

    /// The outline shader repeats the core's rule for placing an outline's ends, with the core's
    /// constants written in: the shader text holds the formula, and the formula in `f32`, as the
    /// shader evaluates it, gives the core's numbers.
    #[test]
    fn the_outline_shader_places_ends_by_the_core_rule() {
        use rectilis_index::style::{FRAME_BIAS, FRAME_STEP, frame_end};
        let src = super::shader_source(&[super::COMMON, super::RUNS, super::LINES]);
        assert!(!src.contains("{{"), "every constant is written in");
        assert!(src.contains(&format!("const FRAME_STEP: f32 = {:?};", FRAME_STEP as f32)));
        assert!(src.contains(&format!("const FRAME_BIAS: f32 = {:?};", FRAME_BIAS as f32)));
        assert!(src.contains(&format!(
            "const OUTLINE_MIN: f32 = {:?};",
            (rectilis_index::style::OUTLINE_MIN_PX - rectilis_index::style::OUTLINE_MIN_SLACK)
                as f32
        )));
        assert!(src.contains("return floor(v * FRAME_STEP + 0.5) / FRAME_STEP;"));
        assert!(src.contains("return floor(v + 0.5 + FRAME_BIAS);"));
        let shader = |v: f32| (v * FRAME_STEP as f32 + 0.5).floor() / FRAME_STEP as f32;
        for v in [
            0.0, 10.06, 10.0625, 3.3, 255.9375, -0.0625, 511.97, 1000.123,
        ] {
            assert_eq!(f64::from(shader(v as f32)), frame_end(v), "{v}");
        }
    }
}
