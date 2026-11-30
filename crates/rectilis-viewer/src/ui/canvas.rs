// SPDX-License-Identifier: MIT OR Apache-2.0
//! The canvas: an egui paint callback that draws the tile scenes with the [`LayoutRenderer`].
//!
//! `prepare` runs inside egui's frame, with egui's encoder: it uploads what is missing (within the
//! frame's allowance and the GPU share) and draws every tile into the viewer's own multisampled
//! target. `paint` copies the resolved target into egui's pass, texel for texel, which is why the
//! camera is sized to exactly the pixels egui gives the callback ([`canvas_pixels`]).
//!
//! The renderer lives in the render state's callback resources, one per window, with the one
//! [`ErrorSink`](crate::gpu::ErrorSink) of the device. What it did last is copied into a
//! [`CanvasReport`] the window reads for its status bar.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use eframe::egui;
use eframe::egui_wgpu::{self, CallbackResources, ScreenDescriptor};
use rectilis_index::model::LayerKey;

use crate::camera::Camera;
use crate::gpu::{FrameStats, LayoutRenderer, Overlay, StyleSheet, TileDraw, tile_pixels};
use crate::scheduler::DrawTile;
use crate::style::LayerStyles;
use crate::tilekey::{TileKey, children, level_for_scale, parent, tiles_covering};

/// How many levels up the scheduler looks for a stand-in (its `STAND_LEVELS`).
const STAND_LEVELS: usize = 4;

/// The most visible tiles looked at, as in the scheduler.
const MAX_SCAN: usize = 1 << 16;

/// What the renderer did in the last frame, for the status bar and the tests.
#[derive(Clone, Debug, Default)]
pub struct CanvasReport {
    /// Frames prepared so far.
    pub frames: u64,
    /// What the last frame drew.
    pub last_frame: FrameStats,
    /// The renderer holds more than the GPU share (a large window at a small budget).
    pub over_share: bool,
    /// Scenes that cannot fit the GPU share even alone.
    pub failed_scenes: usize,
    /// What the renderer holds on the GPU.
    pub gpu_bytes: u64,
    /// The part of `gpu_bytes` the uploaded scenes take.
    pub scene_gpu_bytes: u64,
    /// The size of the frame target, once there is one.
    pub target_size: Option<[u32; 2]>,
    /// The CPU time of the last `prepare`, in milliseconds: uploads and the frame's draws.
    pub prepare_ms: f64,
}

/// The renderer of a window, kept in the render state's callback resources.
pub(crate) struct CanvasResources {
    pub renderer: LayoutRenderer,
    pub report: Arc<Mutex<CanvasReport>>,
}

/// One frame's drawing: everything `prepare` needs, captured when the frame was laid out.
pub(crate) struct CanvasCallback {
    pub cam: Camera,
    pub tiles: Vec<TileDraw>,
    pub styles: Arc<LayerStyles>,
    pub current: Arc<Vec<LayerKey>>,
    /// The layer list of each generation in `tiles`, taken from the scheduler at the same time as
    /// the draw list; `None` for one that is gone (its tiles are left out of the frame).
    pub layer_lists: HashMap<u64, Option<Arc<Vec<LayerKey>>>>,
    pub background: [u8; 3],
    pub overlay: Overlay,
}

impl egui_wgpu::CallbackTrait for CanvasCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = resources.get_mut::<CanvasResources>() else {
            return Vec::new();
        };
        let lists = &self.layer_lists;
        let layers_of = |g: u64| lists.get(&g).cloned().flatten();
        let sheet = StyleSheet {
            styles: &self.styles,
            current: self.current.as_slice(),
            layers_of: &layers_of,
        };
        let started = Instant::now();
        res.renderer.prepare(
            device,
            queue,
            encoder,
            &self.cam,
            &self.tiles,
            &sheet,
            self.background,
            &self.overlay,
        );
        let prepare_ms = started.elapsed().as_secs_f64() * 1e3;
        let mut report = res.report.lock().unwrap_or_else(PoisonError::into_inner);
        report.frames += 1;
        report.prepare_ms = prepare_ms;
        report.last_frame = res.renderer.last_frame();
        report.over_share = res.renderer.over_share();
        report.failed_scenes = res.renderer.failed_scenes();
        report.gpu_bytes = res.renderer.gpu_bytes();
        report.scene_gpu_bytes = res.renderer.scene_gpu_bytes();
        report.target_size = res.renderer.target_size();
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        if let Some(res) = resources.get::<CanvasResources>() {
            res.renderer.paint(pass);
        }
    }
}

/// The physical pixels egui gives a paint callback over `rect` (points): `[left, top, width,
/// height]`, rounded and clamped as egui rounds them, so the camera and the pass's viewport are
/// the same size and the composite is texel for texel.
pub fn canvas_pixels(rect: egui::Rect, pixels_per_point: f32, screen: [u32; 2]) -> [u32; 4] {
    let vp = egui::epaint::ViewportInPixels::from_points(&rect, pixels_per_point, screen);
    let n = |v: i32| u32::try_from(v).unwrap_or(0);
    [n(vp.left_px), n(vp.top_px), n(vp.width_px), n(vp.height_px)]
}

/// What to draw this frame, from the scheduler's draw list for `cam`, and how many visible tiles
/// have no exact scene of `generation` (those still loading).
///
/// An exact scene draws in its own tile, as the renderer cuts every scene to the pixels its tile
/// owns ([`tile_pixels`]). A stand-in covers more than the tile it stands for (an ancestor) or
/// less (a child), so it is drawn once for each missing tile it stands for, cut to that tile's
/// owned pixels. Owned pixels partition the target, so a stand-in meets an exact neighbour
/// without a seam and no pixel is drawn twice. Which stand-in serves which tile follows the
/// scheduler's own order: the nearest ancestor of `generation` up to four levels, else the
/// children of `generation`, else the newest scene of the same tile from an older generation.
pub fn tile_draws(cam: &Camera, generation: u64, list: &[DrawTile]) -> (Vec<TileDraw>, usize) {
    let mut exact: HashSet<TileKey> = HashSet::new();
    let mut by_key: HashMap<(TileKey, u64), usize> = HashMap::new();
    let mut older: HashMap<TileKey, (u64, usize)> = HashMap::new();
    for (i, item) in list.iter().enumerate() {
        match item {
            DrawTile::Exact(s) => {
                exact.insert(s.key);
            }
            DrawTile::Stand(s) => {
                by_key.insert((s.key, s.generation), i);
                if s.generation != generation {
                    let e = older.entry(s.key).or_insert((s.generation, i));
                    if s.generation > e.0 {
                        *e = (s.generation, i);
                    }
                }
            }
        }
    }
    let level = level_for_scale(cam.scale());
    let mut serves: Vec<Vec<TileKey>> = vec![Vec::new(); list.len()];
    let mut missing = 0;
    let [w, h] = cam.size();
    let visible = if w == 0 || h == 0 {
        Vec::new()
    } else {
        tiles_covering(cam.visible(), level)
            .take(MAX_SCAN)
            .collect::<Vec<_>>()
    };
    for &m in &visible {
        if exact.contains(&m) {
            continue;
        }
        missing += 1;
        if let Some(i) = ancestor(&by_key, m, generation) {
            serves[i].push(m);
            continue;
        }
        let kids: Vec<usize> = children(m)
            .map(|ks| {
                ks.iter()
                    .filter_map(|&k| by_key.get(&(k, generation)).copied())
                    .collect()
            })
            .unwrap_or_default();
        if !kids.is_empty() {
            for i in kids {
                serves[i].push(m);
            }
            continue;
        }
        if let Some(&(_, i)) = older.get(&m) {
            serves[i].push(m);
        }
    }
    let mut out = Vec::new();
    for (item, tiles) in list.iter().zip(&serves) {
        if let DrawTile::Stand(s) = item {
            out.extend(
                tiles
                    .iter()
                    .filter_map(|&m| tile_pixels(cam, m))
                    .map(|px| TileDraw::clipped(s.clone(), px)),
            );
        }
    }
    out.extend(list.iter().filter_map(|item| match item {
        DrawTile::Exact(s) => Some(TileDraw::new(s.clone())),
        DrawTile::Stand(_) => None,
    }));
    (out, missing)
}

fn ancestor(
    by_key: &HashMap<(TileKey, u64), usize>,
    key: TileKey,
    generation: u64,
) -> Option<usize> {
    let mut up = key;
    for _ in 0..STAND_LEVELS {
        up = parent(up)?;
        if let Some(&i) = by_key.get(&(up, generation)) {
            return Some(i);
        }
    }
    None
}
