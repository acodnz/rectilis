// SPDX-License-Identifier: MIT OR Apache-2.0
//! The renderer on a real device. With no adapter the tests skip, unless `RECTILIS_REQUIRE_GPU=1`,
//! which makes a missing adapter a failure (the local gates set it).
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_geom::{Point, Polygon, Rect};
use rectilis_index::model::{CancelFlag, CellId, LayerKey};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{CellBox, Cut, Density, QueryEvent, ShapeBatch};
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::gpu::offscreen::{read_rgba, render_to_rgba};
use rectilis_viewer::gpu::{
    ErrorSink, LayoutRenderer, Overlay, OverlayBox, OverlayFill, OverlayLine, OverlayOutline,
    StyleSheet, TARGET_FORMAT, TileDraw, ViewTarget, scene_limit, target_bytes, tile_pixels,
};
use rectilis_viewer::scene::{BlockSlot, SceneBuilder, SlotTable, TileScene};
use rectilis_viewer::scheduler::{QueryShape, TileScheduler};
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::render_still_with;
use rectilis_viewer::style::{DEFAULT_PALETTE, DEPTH_CUT, FILL_ALPHA, LayerStyles, NEUTRAL};
use rectilis_viewer::tilekey::TileKey;

mod common;
use common::{Gpu, gpu};

const GENERATION: u64 = 7;
const BG: [u8; 3] = [20, 30, 40];

fn key(layer: u64) -> LayerKey {
    LayerKey { layer, datatype: 0 }
}

fn layer_keys(n: u64) -> Vec<LayerKey> {
    (0..n).map(key).collect()
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

fn batch(layer: u64, polygons: &[Vec<(i64, i64)>]) -> QueryEvent {
    let mut starts = vec![0u32];
    let mut points = Vec::new();
    for p in polygons {
        points.extend(p.iter().map(|&(x, y)| Point::new(x, y)));
        starts.push(points.len() as u32);
    }
    QueryEvent::Shapes(ShapeBatch {
        key: key(layer),
        starts,
        points,
    })
}

fn rect_points(x0: i64, y0: i64, x1: i64, y1: i64) -> Vec<(i64, i64)> {
    vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

fn density(layer: u64, bbox: Rect, area: u64) -> Density {
    Density {
        key: key(layer),
        bbox,
        count: 2,
        area,
    }
}

/// A scene of tile `at` over `layers` layer slots built from `events`.
fn build_at(at: TileKey, layers: u64, events: &[QueryEvent]) -> Arc<TileScene> {
    let table = SlotTable::new(layer_keys(layers));
    let always = |_: u64| true;
    let mut b = SceneBuilder::new(at, GENERATION, &table, &always);
    for e in events {
        b.event(e);
    }
    let s = b.finish();
    assert!(!s.over_budget);
    assert_eq!(s.stats.failed, 0);
    Arc::new(s)
}

fn build(layers: u64, events: &[QueryEvent]) -> Arc<TileScene> {
    build_at(
        TileKey {
            level: 0,
            ix: 0,
            iy: 0,
        },
        layers,
        events,
    )
}

/// A camera of `size` pixels at one dbu a pixel with the dbu point `(x, y)` in its middle.
fn camera(x: i64, y: i64, size: [u32; 2]) -> Camera {
    Camera::new((i128::from(x) << 16, i128::from(y) << 16), 1.0, size)
}

/// The camera that shows tile (0, 0) of level 0 exactly.
fn tile_camera() -> Camera {
    camera(128, 128, [256, 256])
}

/// A renderer that reports to the device's shared sink.
fn rendered(device: &wgpu::Device, share: u64, sink: &ErrorSink) -> LayoutRenderer {
    LayoutRenderer::with_sink(device, share, TARGET_FORMAT, 1, sink.clone())
}

struct Rig {
    device: wgpu::Device,
    queue: wgpu::Queue,
    sink: ErrorSink,
    renderer: LayoutRenderer,
    _turn: Option<MutexGuard<'static, ()>>,
}

impl Rig {
    fn new(device: wgpu::Device, queue: wgpu::Queue, sink: ErrorSink) -> Rig {
        let renderer = rendered(&device, u64::MAX, &sink);
        Rig {
            device,
            queue,
            sink,
            renderer,
            _turn: None,
        }
    }

    /// Draws `scenes` in order, every generation using the layer list `layers`.
    fn draw(
        &mut self,
        cam: &Camera,
        scenes: &[Arc<TileScene>],
        styles: &LayerStyles,
        layers: &[LayerKey],
    ) -> Vec<u8> {
        let tiles: Vec<TileDraw> = scenes.iter().cloned().map(TileDraw::new).collect();
        self.draw_tiles(cam, &tiles, styles, layers, &Overlay::default())
    }

    fn draw_tiles(
        &mut self,
        cam: &Camera,
        tiles: &[TileDraw],
        styles: &LayerStyles,
        layers: &[LayerKey],
        overlay: &Overlay,
    ) -> Vec<u8> {
        let list = Arc::new(layers.to_vec());
        let layers_of = move |_: u64| Some(list.clone());
        let sheet = StyleSheet {
            styles,
            current: layers,
            layers_of: &layers_of,
        };
        render_to_rgba(
            &mut self.renderer,
            &self.device,
            &self.queue,
            cam,
            tiles,
            &sheet,
            BG,
            overlay,
        )
        .expect("a frame")
    }
}

fn rig() -> Option<Rig> {
    gpu().map(|g| {
        let mut rig = Rig::new(g.device, g.queue, g.sink);
        rig._turn = Some(g._turn);
        rig
    })
}

/// The RGB of the pixel at screen `(x, y)` of an image `width` wide.
fn px(image: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let at = ((y * width + x) * 4) as usize;
    [image[at], image[at + 1], image[at + 2]]
}

fn close(a: [u8; 3], b: [u8; 3], by: i32) -> bool {
    a.iter()
        .zip(b)
        .all(|(&x, y)| (i32::from(x) - i32::from(y)).abs() <= by)
}

fn tint(colour: [u8; 3], alpha: f32) -> [u8; 3] {
    let mix = |c: u8, b: u8| (alpha * f32::from(c) + (1.0 - alpha) * f32::from(b)).round() as u8;
    [
        mix(colour[0], BG[0]),
        mix(colour[1], BG[1]),
        mix(colour[2], BG[2]),
    ]
}

fn all_background(image: &[u8]) -> bool {
    image
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[..3] == BG && p[3] == 255)
}

#[test]
fn rectangle_centre_has_layer_colour() {
    let Some(mut rig) = rig() else { return };
    let scene = build(2, &[batch(1, &[rect_points(64, 64, 192, 192)])]);
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let image = rig.draw(&tile_camera(), &[scene], &styles, &layers);
    assert_eq!(image.len(), 256 * 256 * 4);
    let want = tint(DEFAULT_PALETTE[1], 0.6);
    let got = px(&image, 256, 128, 128);
    assert!(close(got, want, 2), "{got:?} is not within 2 of {want:?}");
    // Outside the rectangle is the background, and the edge pixels are on its boundary.
    assert_eq!(px(&image, 256, 10, 10), BG);
    assert_eq!(px(&image, 256, 63, 128), BG);
    assert!(close(px(&image, 256, 64, 128), want, 2));
    assert!(close(px(&image, 256, 191, 128), want, 2));
    assert_eq!(px(&image, 256, 192, 128), BG);
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// A placement the reader's own depth closed is drawn apart from one the zoom summarised: its own
/// colour for the wash and the same colour for the outline, so the distinction is carried by hue
/// and by lightness and then a second time by the edge (ADR 0003).
#[test]
fn a_depth_cut_is_drawn_in_its_own_colour() {
    let Some(mut rig) = rig() else { return };
    let boxed = |cut, bbox| {
        QueryEvent::CellBoxes(vec![CellBox {
            cell: CellId(1),
            bbox,
            count: 1,
            area: None,
            child_area: 0,
            cut,
        }])
    };
    // Two boxes side by side in tile pixels, y up; the image has y down, so both sit in image
    // rows 16..128.
    let scene = build(
        2,
        &[
            boxed(Cut::Depth, rect(16, 128, 112, 240)),
            boxed(Cut::Detail, rect(144, 128, 240, 240)),
        ],
    );
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let image = rig.draw(&tile_camera(), &[scene], &styles, &layers);
    // Both are washed at the floor of a quarter coverage, each in its own colour.
    let wash = FILL_ALPHA * 0.25;
    let (depth_in, summary_in) = (px(&image, 256, 64, 64), px(&image, 256, 192, 64));
    assert!(
        close(depth_in, tint(DEPTH_CUT, wash), 2),
        "{depth_in:?} is not the depth cut's wash {:?}",
        tint(DEPTH_CUT, wash)
    );
    assert!(
        close(summary_in, tint(NEUTRAL, wash), 2),
        "{summary_in:?} is not the summary's wash {:?}",
        tint(NEUTRAL, wash)
    );
    assert!(
        !close(depth_in, tint(NEUTRAL, wash), 2),
        "the two washes are the same colour"
    );
    // The outline on the left edge of each box takes the same colour, opaque.
    let (depth_edge, summary_edge) = (px(&image, 256, 16, 64), px(&image, 256, 144, 64));
    assert!(
        close(depth_edge, DEPTH_CUT, 2),
        "{depth_edge:?} is not {DEPTH_CUT:?}"
    );
    assert!(
        close(summary_edge, NEUTRAL, 2),
        "{summary_edge:?} is not {NEUTRAL:?}"
    );
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// Every kind of mark of layer 1: a polygon, a summary and an over-cap rectangle.
fn layer_one_marks() -> Arc<TileScene> {
    let mut events = vec![
        batch(1, &[rect_points(64, 64, 192, 192)]),
        QueryEvent::Densities(vec![density(1, rect(0, 0, 64, 64), 2048)]),
    ];
    // Sixty-four other layers' summaries take the coverage slots, so layer 66's is a rectangle.
    events.push(QueryEvent::Densities(
        (0..64)
            .filter(|&l| l != 1)
            .map(|l| density(l, rect(l as i64 * 4, 240, l as i64 * 4 + 3, 243), 9))
            .collect(),
    ));
    events.push(QueryEvent::Densities(vec![density(
        66,
        rect(200, 200, 250, 250),
        2500,
    )]));
    build(70, &events)
}

#[test]
fn hidden_layer_draws_nothing() {
    let Some(mut rig) = rig() else { return };
    let scene = build(
        70,
        &[
            batch(1, &[rect_points(64, 64, 192, 192)]),
            QueryEvent::Densities(vec![density(1, rect(0, 0, 64, 64), 2048)]),
            QueryEvent::Densities(vec![density(66, rect(200, 200, 250, 250), 2500)]),
        ],
    );
    let layers = layer_keys(70);
    let mut styles = LayerStyles::new(70);
    let shown = rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    assert!(!all_background(&shown), "the layers should draw something");
    for slot in [1, 66] {
        styles.get_mut(slot).unwrap().visible = false;
    }
    let hidden = rig.draw(&tile_camera(), &[scene], &styles, &layers);
    assert!(all_background(&hidden));
    // The marks of a layer that stays shown are still there.
    let scene = layer_one_marks();
    styles.get_mut(66).unwrap().visible = true;
    let image = rig.draw(&tile_camera(), &[scene], &styles, &layers);
    assert!(!all_background(&image));
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

#[test]
fn colour_change_needs_no_new_scene() {
    let Some(mut rig) = rig() else { return };
    let scene = build(2, &[batch(1, &[rect_points(64, 64, 192, 192)])]);
    let layers = layer_keys(2);
    let mut styles = LayerStyles::new(2);
    let first = rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    let uploaded = rig.renderer.uploads();
    assert_eq!(uploaded.0, 1);

    styles.get_mut(1).unwrap().colour = [200, 100, 50];
    let second = rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    assert_eq!(rig.renderer.uploads(), uploaded, "a colour change uploaded");
    assert_ne!(first, second);
    assert!(close(
        px(&second, 256, 128, 128),
        tint([200, 100, 50], 0.6),
        2
    ));

    // The same scene made again for the next generation (what retention does) is the same
    // content: nothing is uploaded and nothing is held twice.
    let mut next = (*scene).clone();
    next.generation = GENERATION + 1;
    let next = Arc::new(next);
    let third = rig.draw(&tile_camera(), &[next], &styles, &layers);
    assert_eq!(third, second);
    assert_eq!(rig.renderer.uploads(), uploaded);
    assert_eq!(rig.renderer.resident_scenes(), 1);
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// `render`'s composite of coverage on bytes: the buffers in the order the scene lists them
/// (neutral, then the depth cut's, then by slot), each at `FILL_ALPHA x min(1, c)`.
fn composite_on_cpu(scene: &TileScene, colour_of: &dyn Fn(BlockSlot) -> [u8; 3]) -> Vec<u8> {
    let mut image = vec![0u8; 256 * 256 * 4];
    for p in image.as_chunks_mut::<4>().0 {
        *p = [BG[0], BG[1], BG[2], 255];
    }
    let mut order: Vec<BlockSlot> = Vec::new();
    for b in &scene.coverage {
        if order.last() != Some(&b.slot) {
            order.push(b.slot);
        }
    }
    for slot in order {
        let colour = colour_of(slot);
        for b in scene.coverage.iter().filter(|b| b.slot == slot) {
            for cy in 0..32usize {
                for cx in 0..32usize {
                    let c = f32::from(b.cells[cy * 32 + cx]) / 255.0;
                    if c <= 0.0 {
                        continue;
                    }
                    let (tx, ty) = (
                        i32::from(b.bx) * 32 + cx as i32,
                        i32::from(b.by) * 32 + cy as i32,
                    );
                    // The pixel of margin past the tile is for the renderer's own reading.
                    if !(0..256).contains(&tx) || !(0..256).contains(&ty) {
                        continue;
                    }
                    let (tx, ty) = (tx as usize, ty as usize);
                    let at = ((255 - ty) * 256 + tx) * 4;
                    let a = FILL_ALPHA * c.min(1.0);
                    for k in 0..3 {
                        let d = f32::from(image[at + k]);
                        image[at + k] = (d + (f32::from(colour[k]) - d) * a).round() as u8;
                    }
                }
            }
        }
    }
    image
}

#[test]
fn coverage_composite_matches_cpu() {
    let Some(mut rig) = rig() else { return };
    let scene = build(
        4,
        &[
            QueryEvent::Densities(vec![
                density(0, rect(0, 0, 128, 128), 8192),
                density(1, rect(64, 64, 192, 192), 16384),
                density(2, rect(100, 0, 230, 100), 6500),
            ]),
            QueryEvent::CellBoxes(vec![CellBox {
                cell: CellId(1),
                bbox: rect(0, 100, 255, 255),
                count: 4,
                area: Some(32768),
                child_area: 0,
                cut: Cut::Detail,
            }]),
            QueryEvent::Densities(vec![density(3, rect(30, 30, 90, 200), 5000)]),
        ],
    );
    assert!(scene.vertices.is_empty());
    assert!(
        scene.coverage.iter().any(|b| b.slot == BlockSlot::Neutral)
            && scene
                .coverage
                .iter()
                .any(|b| matches!(b.slot, BlockSlot::Layer(_)))
    );
    let layers = layer_keys(4);
    let styles = LayerStyles::new(4);
    let image = rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    let want = composite_on_cpu(&scene, &|slot| match slot {
        BlockSlot::Layer(s) => styles.colour(s as usize),
        BlockSlot::Neutral => NEUTRAL,
        BlockSlot::DepthCut => DEPTH_CUT,
    });
    let mut worst = 0;
    let mut drawn = 0;
    for (g, w) in image.as_chunks::<4>().0.iter().zip(want.as_chunks::<4>().0) {
        for k in 0..3 {
            worst = worst.max((i32::from(g[k]) - i32::from(w[k])).abs());
        }
        drawn += usize::from(g[..3] != BG);
        assert_eq!(g[3], 255);
    }
    assert!(drawn > 20_000, "only {drawn} pixels were drawn");
    // Each of up to four layers is rounded to a byte on the GPU where the CPU rounds once.
    assert!(
        worst <= 3,
        "the GPU differs from the CPU composite by {worst}"
    );
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

#[test]
fn over_cap_rectangles_match_coverage() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(70);
    let styles = LayerStyles::new(70);
    let target = density(66, rect(128, 128, 192, 192), 2048);
    // Sixty-four summaries of other layers come first and take the coverage slots, so layer 66's
    // is drawn as a rectangle at the strength it would have had.
    let capped = build(
        70,
        &[
            QueryEvent::Densities(
                (0..64)
                    .map(|l| density(l, rect(l as i64 * 4, 240, l as i64 * 4 + 3, 243), 9))
                    .collect(),
            ),
            QueryEvent::Densities(vec![target]),
        ],
    );
    assert_eq!(capped.stats.over_cap_summaries, 1);
    assert!(!capped.vertices.is_empty());
    let under = build(70, &[QueryEvent::Densities(vec![target])]);
    assert_eq!(under.stats.over_cap_summaries, 0);
    assert!(under.vertices.is_empty());

    let a = rig.draw(&tile_camera(), &[capped], &styles, &layers);
    let b = rig.draw(&tile_camera(), &[under], &styles, &layers);
    let mut checked = 0;
    for y in 64..128 {
        for x in 128..192 {
            let (pa, pb) = (px(&a, 256, x, y), px(&b, 256, x, y));
            assert!(
                close(pa, pb, 2),
                "({x}, {y}): rectangle {pa:?}, coverage {pb:?}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, 64 * 64);
    assert!(
        !close(px(&a, 256, 160, 96), BG, 2),
        "the rectangle drew nothing"
    );
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// Runs `prepare` in an encoder, then draws `renderer`'s resolved target into a fresh texture of
/// `format` and `size` through `paint` over a magenta clear, and returns the texture's bytes. With
/// `samples` above 1 the pass is multisampled and resolved, as egui's is when the window asks for
/// multisampling.
fn paint_into(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut LayoutRenderer,
    format: wgpu::TextureFormat,
    samples: u32,
    size: [u32; 2],
    prepare: impl FnOnce(&mut LayoutRenderer, &mut wgpu::CommandEncoder),
) -> Vec<u8> {
    let make = |sample_count, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test surface"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let texture = make(
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let resolved = texture.create_view(&Default::default());
    let multi = (samples > 1).then(|| {
        make(samples, wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default())
    });
    let mut encoder =
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    prepare(renderer, &mut encoder);
    {
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("test surface"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: multi.as_ref().unwrap_or(&resolved),
                resolve_target: multi.is_some().then_some(&resolved),
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 1.0,
                        g: 0.0,
                        b: 1.0,
                        a: 1.0,
                    }),
                    store: if multi.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            ..Default::default()
        });
        let mut pass = pass.forget_lifetime();
        renderer.paint(&mut pass);
    }
    queue.submit([encoder.finish()]);
    read_rgba(device, queue, &texture, size).expect("a readback")
}

#[test]
fn zero_size_target_draws_nothing() {
    let Some(mut rig) = rig() else { return };
    assert!(ViewTarget::new(&rig.device, [0, 0]).is_none());
    assert!(ViewTarget::new(&rig.device, [0, 7]).is_none());
    assert!(ViewTarget::new(&rig.device, [7, 0]).is_none());
    assert!(ViewTarget::new(&rig.device, [7, 7]).is_some());

    let scene = build(2, &[batch(1, &[rect_points(64, 64, 192, 192)])]);
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let nothing = rig.draw(
        &camera(128, 128, [0, 0]),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    assert!(nothing.is_empty());
    assert_eq!(rig.renderer.target_size(), None);
    assert!(rig.renderer.resolved().is_none());

    // Painting with no target leaves the pass as it was.
    let list = Arc::new(layers.clone());
    let layers_of = move |_: u64| Some(list.clone());
    let sheet = StyleSheet {
        styles: &styles,
        current: &layers,
        layers_of: &layers_of,
    };
    let cam = camera(128, 128, [0, 0]);
    let image = paint_into(
        &rig.device,
        &rig.queue,
        &mut rig.renderer,
        wgpu::TextureFormat::Rgba8Unorm,
        1,
        [8, 8],
        |_, _| {},
    );
    assert!(
        image
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [255, 0, 255, 255])
    );
    // A prepared 0 x 0 frame in an encoder is as harmless.
    let mut encoder = rig
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    rig.renderer.prepare(
        &rig.device,
        &rig.queue,
        &mut encoder,
        &cam,
        &[TileDraw::new(scene.clone())],
        &sheet,
        BG,
        &Overlay::default(),
    );
    rig.queue.submit([encoder.finish()]);
    assert_eq!(rig.renderer.target_size(), None);

    // A width of zero alone is the same, and a window that comes back draws normally.
    assert!(
        rig.draw(
            &camera(128, 128, [0, 100]),
            std::slice::from_ref(&scene),
            &styles,
            &layers
        )
        .is_empty()
    );
    let image = rig.draw(&tile_camera(), &[scene], &styles, &layers);
    assert!(close(
        px(&image, 256, 128, 128),
        tint(DEFAULT_PALETTE[1], 0.6),
        2
    ));
    assert_eq!(rig.renderer.target_size(), Some([256, 256]));
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// Marks of every kind in one tile: polygons, a slanted polygon, summaries and an outline.
fn busy_scene() -> Arc<TileScene> {
    build(
        3,
        &[
            batch(
                0,
                &[
                    rect_points(10, 10, 120, 70),
                    vec![(60, 100), (200, 120), (150, 230)],
                ],
            ),
            batch(1, &[rect_points(80, 40, 220, 160)]),
            QueryEvent::Densities(vec![density(2, rect(150, 0, 255, 90), 4000)]),
            QueryEvent::CellBoxes(vec![CellBox {
                cell: CellId(2),
                bbox: rect(20, 150, 100, 240),
                count: 1,
                area: None,
                child_area: 0,
                cut: Cut::Detail,
            }]),
        ],
    )
}

#[test]
fn composite_is_byte_exact() {
    let Some(mut rig) = rig() else { return };
    let scene = busy_scene();
    assert!(!scene.outlines.is_empty());
    let layers = layer_keys(3);
    let styles = LayerStyles::new(3);
    // 200 x 150 is not a multiple of anything the GPU likes, and the picture is cut off.
    let size = [200, 150];
    let cam = camera(100, 75, size);
    let still = rig.draw(&cam, std::slice::from_ref(&scene), &styles, &layers);
    assert_eq!(still.len(), 200 * 150 * 4);
    assert!(!all_background(&still));

    let on_screen = paint_into(
        &rig.device,
        &rig.queue,
        &mut rig.renderer,
        wgpu::TextureFormat::Rgba8Unorm,
        1,
        size,
        |_, _| {},
    );
    assert_eq!(on_screen, still, "the pass-through copy changed bytes");

    // A window surface is usually BGRA, and a window may be multisampled: the same colours, the
    // channels in the other order, whatever the sample count.
    let list = Arc::new(layers.clone());
    let layers_of = move |_: u64| Some(list.clone());
    let sheet = StyleSheet {
        styles: &styles,
        current: &layers,
        layers_of: &layers_of,
    };
    let tiles = [TileDraw::new(scene.clone())];
    for (format, samples) in [
        (wgpu::TextureFormat::Bgra8Unorm, 1),
        (wgpu::TextureFormat::Bgra8Unorm, 4),
        (wgpu::TextureFormat::Rgba8Unorm, 4),
    ] {
        let mut renderer =
            LayoutRenderer::with_sink(&rig.device, u64::MAX, format, samples, rig.sink.clone());
        // Drawing and painting in one encoder, as an egui callback does.
        let got = paint_into(
            &rig.device,
            &rig.queue,
            &mut renderer,
            format,
            samples,
            size,
            |r, encoder| {
                r.prepare(
                    &rig.device,
                    &rig.queue,
                    encoder,
                    &cam,
                    &tiles,
                    &sheet,
                    BG,
                    &Overlay::default(),
                );
            },
        );
        let bytes: Vec<u8> = if format == wgpu::TextureFormat::Bgra8Unorm {
            got.as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[2], p[1], p[0], p[3]])
                .collect()
        } else {
            got
        };
        assert_eq!(bytes, still, "{format:?} at {samples} samples differs");
        assert!(renderer.errors().is_empty(), "{:?}", renderer.errors());
    }
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

#[test]
fn upload_is_refused_over_the_limit_and_never_panics() {
    let Some(Gpu {
        device,
        queue,
        sink,
        _turn,
    }) = gpu()
    else {
        return;
    };
    let scene = busy_scene();
    let mut small = rendered(&device, 100, &sink);
    assert!(!small.upload(&device, &scene));
    assert_eq!(small.scene_gpu_bytes(), 0);
    assert_eq!(small.resident_scenes(), 0);
    // A scene refused for memory is left out of the frame, and the frame still draws.
    let layers = layer_keys(3);
    let styles = LayerStyles::new(3);
    let mut rig = Rig {
        device,
        queue,
        sink,
        renderer: small,
        _turn: Some(_turn),
    };
    let image = rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    assert!(all_background(&image));
    assert_eq!(rig.renderer.last_frame().not_resident, 1);

    // Room for it, and the bytes are counted; one scene is held once however often it is asked.
    let mut roomy = rendered(&rig.device, 1 << 20, &rig.sink);
    assert!(roomy.upload(&rig.device, &scene));
    assert!(roomy.upload(&rig.device, &scene));
    let held = roomy.scene_gpu_bytes();
    assert!(held >= scene.vertices.len() as u64 * 16, "{held}");
    assert_eq!(roomy.uploads().0, 1);
    assert!(roomy.gpu_bytes() >= held);
    // A flagged scene is not drawable.
    let mut flagged = (*scene).clone();
    flagged.over_budget = true;
    assert!(!roomy.upload(&rig.device, &Arc::new(flagged)));
    assert!(roomy.errors().is_empty(), "{:?}", roomy.errors());
}

#[test]
fn a_scene_over_the_frame_upload_allowance_still_lands() {
    let Some(mut rig) = rig() else { return };
    // 100,000 four-pixel squares: more than 8 MiB of vertices and indices.
    let squares: Vec<Vec<(i64, i64)>> = (0..100_000i64)
        .map(|i| {
            let (x, y) = (i % 250, (i / 250) % 250);
            rect_points(x, y, x + 4, y + 4)
        })
        .collect();
    let scene = build(1, &[batch(0, &squares)]);
    assert!(scene.bytes() > 8 << 20, "{}", scene.bytes());
    let layers = layer_keys(1);
    let styles = LayerStyles::new(1);
    let image = rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    assert!(rig.renderer.scene_gpu_bytes() > 8 << 20);
    assert_eq!(rig.renderer.last_frame().drawn, 1);
    assert!(!all_background(&image));
    // The squares overlap, so a pixel inside a few of them is tinted by more than one.
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

#[test]
fn scenes_are_dropped_from_the_gpu_with_their_cpu_side() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(3);
    let styles = LayerStyles::new(3);
    let scene = busy_scene();
    rig.draw(
        &tile_camera(),
        std::slice::from_ref(&scene),
        &styles,
        &layers,
    );
    assert!(rig.renderer.scene_gpu_bytes() > 0);
    drop(scene);
    rig.draw(&tile_camera(), &[], &styles, &layers);
    assert_eq!(rig.renderer.scene_gpu_bytes(), 0);
    assert_eq!(rig.renderer.resident_scenes(), 0);
}

#[test]
fn a_scene_whose_layer_list_is_gone_is_left_out() {
    let Some(mut rig) = rig() else { return };
    let scene = build(2, &[batch(1, &[rect_points(64, 64, 192, 192)])]);
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let layers_of = |_: u64| None;
    let sheet = StyleSheet {
        styles: &styles,
        current: &layers,
        layers_of: &layers_of,
    };
    let image = render_to_rgba(
        &mut rig.renderer,
        &rig.device,
        &rig.queue,
        &tile_camera(),
        &[TileDraw::new(scene)],
        &sheet,
        BG,
        &Overlay::default(),
    )
    .unwrap();
    assert!(all_background(&image));
    assert_eq!(rig.renderer.last_frame().no_layers, 1);
}

#[test]
fn an_older_generation_is_coloured_by_its_own_layer_list() {
    let Some(mut rig) = rig() else { return };
    // Generation 7 listed layers 5 and 9; the current list (generation 8) has 9 first. The scene
    // paints slot 1, which was layer 9 then and is slot 0 now: it must take layer 9's style.
    let old = Arc::new(vec![key(5), key(9)]);
    let current = vec![key(9), key(5), key(3)];
    let mut styles = LayerStyles::new(3);
    styles.get_mut(0).unwrap().colour = [10, 200, 10];
    styles.get_mut(1).unwrap().colour = [200, 10, 10];
    let table = SlotTable::new(old.as_ref().clone());
    let always = |_: u64| true;
    let mut b = SceneBuilder::new(
        TileKey {
            level: 0,
            ix: 0,
            iy: 0,
        },
        GENERATION,
        &table,
        &always,
    );
    b.event(&batch(9, &[rect_points(64, 64, 192, 192)]));
    let scene = Arc::new(b.finish());
    let layers_of = move |g: u64| (g == GENERATION).then(|| old.clone());
    let sheet = StyleSheet {
        styles: &styles,
        current: &current,
        layers_of: &layers_of,
    };
    let image = render_to_rgba(
        &mut rig.renderer,
        &rig.device,
        &rig.queue,
        &tile_camera(),
        &[TileDraw::new(scene)],
        &sheet,
        BG,
        &Overlay::default(),
    )
    .unwrap();
    assert!(close(
        px(&image, 256, 128, 128),
        tint([10, 200, 10], 0.6),
        2
    ));
}

#[test]
fn a_clip_cuts_the_scene() {
    let Some(mut rig) = rig() else { return };
    let scene = build(2, &[batch(1, &[rect_points(64, 64, 192, 192)])]);
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let clipped = [TileDraw::clipped(scene.clone(), [100, 0, 50, 256])];
    let image = rig.draw_tiles(
        &tile_camera(),
        &clipped,
        &styles,
        &layers,
        &Overlay::default(),
    );
    let want = tint(DEFAULT_PALETTE[1], 0.6);
    assert!(close(px(&image, 256, 100, 128), want, 2));
    assert!(close(px(&image, 256, 149, 128), want, 2));
    assert_eq!(px(&image, 256, 99, 128), BG);
    assert_eq!(px(&image, 256, 150, 128), BG);
    // A clip with nothing in the target draws nothing and is not an error.
    let off = [TileDraw::clipped(scene, [300, 0, 50, 50])];
    let image = rig.draw_tiles(&tile_camera(), &off, &styles, &layers, &Overlay::default());
    assert!(all_background(&image));
    assert_eq!(rig.renderer.last_frame().culled, 1);
}

#[test]
fn neighbouring_tiles_leave_no_seam_and_no_overlap() {
    let Some(mut rig) = rig() else { return };
    // One rectangle across the edge of tiles (0, 0) and (1, 0): each tile draws its part, cut a
    // pixel wider than itself.
    let across = batch(1, &[rect_points(200, 64, 300, 192)]);
    let at = |ix| TileKey {
        level: 0,
        ix,
        iy: 0,
    };
    let scenes = [
        build_at(at(0), 2, std::slice::from_ref(&across)),
        build_at(at(1), 2, std::slice::from_ref(&across)),
    ];
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let image = rig.draw(&camera(256, 128, [512, 256]), &scenes, &styles, &layers);
    let want = tint(DEFAULT_PALETTE[1], 0.6);
    for x in 200..300 {
        let got = px(&image, 512, x, 128);
        assert!(close(got, want, 2), "x = {x}: {got:?} is not {want:?}");
    }
    assert_eq!(px(&image, 512, 199, 128), BG);
    assert_eq!(px(&image, 512, 300, 128), BG);
}

#[test]
fn the_overlay_is_drawn_in_world_coordinates() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(1);
    let styles = LayerStyles::new(1);
    let overlay = Overlay {
        fills: Vec::new(),
        outlines: Vec::new(),
        lines: vec![OverlayLine {
            from: Point::new(10, 20),
            to: Point::new(10, 100),
            colour: [255, 255, 0, 255],
        }],
        boxes: vec![OverlayBox {
            rect: rect(50, 50, 150, 100),
            colour: [0, 255, 255, 255],
        }],
    };
    let image = rig.draw_tiles(&tile_camera(), &[], &styles, &layers, &overlay);
    // World y is up, so the corner at dbu y is on the line between screen rows 255 - y and
    // 256 - y, and the line is snapped to the row below it.
    assert_eq!(px(&image, 256, 10, 256 - 60), [255, 255, 0]);
    assert_eq!(px(&image, 256, 100, 256 - 50), [0, 255, 255]);
    assert_eq!(px(&image, 256, 50, 256 - 75), [0, 255, 255]);
    assert_eq!(px(&image, 256, 100, 256 - 75), BG);
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// The pixels of a 256-wide RGBA picture that are not `BG`, as `(column, row)`, row by row.
fn touched(image: &[u8]) -> Vec<(i64, i64)> {
    image
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, p)| [p[0], p[1], p[2]] != BG)
        .map(|(i, _)| ((i % 256) as i64, (i / 256) as i64))
        .collect()
}

fn rows_of(
    cols: std::ops::RangeInclusive<i64>,
    rows: std::ops::RangeInclusive<i64>,
) -> Vec<(i64, i64)> {
    rows.flat_map(|y| cols.clone().map(move |x| (x, y)))
        .collect()
}

fn row_order(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    v.sort_by_key(|&(x, y)| (y, x));
    v.dedup();
    v
}

/// A square ring counter-clockwise, as a finding's outline runs.
fn square_ring(x0: i64, y0: i64, x1: i64, y1: i64) -> Polygon {
    let p = Point::new;
    Polygon {
        points: vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)],
    }
}

/// Five units a pixel with the world's origin at the picture's bottom left: the picture
/// `rectilis render` draws of 0 to 1280 each way at 256 pixels.
fn five_units_a_pixel() -> Camera {
    Camera::new((640 << 16, 640 << 16), 5.0, [256, 256])
}

/// The overlay fills and outlines a piece on the pixels `rectilis render` does, at a scale where
/// no edge is on a pixel's edge or centre: the square from 13 to 37 is pixels 2.6 to 7.4 across
/// and 248.6 to 253.4 down, the one from 63 to 64 is 12.6 to 12.8 and 243.2 to 243.4, which holds
/// no pixel's centre, and the one from 100 to 150 has every edge on a pixel's edge. The pixels
/// are the ones `annotate.rs`'s tests hold the picture to for the same three squares.
#[test]
fn the_overlay_fills_and_outlines_on_the_pixels_render_does() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(1);
    let styles = LayerStyles::new(1);
    let colour = [0x00, 0x72, 0xb2, 191];
    let pieces = [
        square_ring(13, 13, 37, 37),
        square_ring(63, 63, 64, 64),
        square_ring(100, 100, 150, 150),
    ];
    let fills = Overlay {
        fills: pieces
            .iter()
            .map(|r| OverlayFill {
                rect: Rect {
                    min: r.points[0],
                    max: r.points[2],
                },
                colour,
            })
            .collect(),
        ..Overlay::default()
    };
    let image = rig.draw_tiles(&five_units_a_pixel(), &[], &styles, &layers, &fills);
    let mut want = rows_of(3..=6, 249..=252);
    want.push((12, 243));
    want.extend(rows_of(20..=29, 226..=235));
    assert_eq!(touched(&image), row_order(want), "filled");

    let outlines = Overlay {
        outlines: pieces
            .iter()
            .map(|r| OverlayOutline {
                piece: vec![r.clone()],
                colour: [0, 0x72, 0xb2, 255],
            })
            .collect(),
        ..Overlay::default()
    };
    let image = rig.draw_tiles(&five_units_a_pixel(), &[], &styles, &layers, &outlines);
    let frame = |cols: std::ops::RangeInclusive<i64>, rows: std::ops::RangeInclusive<i64>| {
        let (l, r, t, b) = (*cols.start(), *cols.end(), *rows.start(), *rows.end());
        rows_of(cols, rows)
            .into_iter()
            .filter(move |&(x, y)| x == l || x == r || y == t || y == b)
    };
    let want: Vec<_> = frame(2..=7, 248..=253)
        .chain([(12, 243)])
        .chain(frame(8..=16, 239..=247))
        .chain(frame(20..=29, 226..=235))
        .collect();
    assert_eq!(touched(&image), row_order(want), "outlined");
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

/// A fill covers the pixels whose centres it holds, blended over what is under it by its alpha in
/// the order given, as `rectilis render` blends the difference of two layouts; a line is drawn
/// over it.
#[test]
fn the_overlay_fills_blend_in_order_under_its_lines() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(1);
    let styles = LayerStyles::new(1);
    let orange = [0xe6, 0x9f, 0x00, 191];
    let blue = [0x00, 0x72, 0xb2, 191];
    let overlay = Overlay {
        fills: vec![
            OverlayFill {
                rect: rect(20, 20, 60, 40),
                colour: orange,
            },
            OverlayFill {
                rect: rect(40, 20, 80, 40),
                colour: blue,
            },
        ],
        outlines: Vec::new(),
        lines: vec![OverlayLine {
            from: Point::new(30, 0),
            to: Point::new(30, 100),
            colour: [255, 255, 0, 255],
        }],
        boxes: Vec::new(),
    };
    let image = rig.draw_tiles(&tile_camera(), &[], &styles, &layers, &overlay);
    let over = |under: [u8; 3], c: [u8; 4]| {
        let a = f32::from(c[3]) / 255.0;
        [0, 1, 2].map(|i| (f32::from(under[i]) * (1.0 - a) + f32::from(c[i]) * a).round() as u8)
    };
    let near = |got: [u8; 3], want: [u8; 3]| got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1);
    // Rows 216 to 235 hold y 20 to 40; x is the column.
    let (o, ob) = (over(BG, orange), over(over(BG, orange), blue));
    assert!(
        near(px(&image, 256, 25, 226), o),
        "{:?}",
        px(&image, 256, 25, 226)
    );
    assert!(
        near(px(&image, 256, 50, 226), ob),
        "{:?}",
        px(&image, 256, 50, 226)
    );
    assert!(near(px(&image, 256, 70, 226), over(BG, blue)));
    assert_eq!(
        px(&image, 256, 30, 226),
        [255, 255, 0],
        "the line is drawn over the fill"
    );
    assert_eq!(px(&image, 256, 85, 226), BG);
    assert_eq!(px(&image, 256, 50, 236), BG, "y below 20 is not filled");
    assert!(near(px(&image, 256, 50, 235), ob), "y 20 to 21 is filled");
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
}

// ---------------------------------------------------------------------------------------
// A real layout: the scheduler's tiles and `render_still`.
// ---------------------------------------------------------------------------------------

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn strict_file(dir: &Path, name: &str, bytes: u64) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("a fixture case");
    let seed = dir.join("seed.gds");
    fs::write(&seed, library_bytes(&case.library).unwrap()).unwrap();
    let out = dir.join(name);
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Hierarchical,
            seed: 5,
            fill: false,
        },
    )
    .unwrap();
    out
}

struct Layout {
    _dir: tempfile::TempDir,
    source: DataSource,
}

impl Layout {
    fn new() -> Layout {
        let dir = scratch();
        let path = strict_file(dir.path(), "layout.oas", 1 << 20);
        let idx = dir.path().join("layout.rctidx");
        let (index, _) = open_or_build(&path, Some(&idx), &IndexOptions::default(), &mut |_| {})
            .expect("an index");
        Layout {
            _dir: dir,
            source: DataSource::Indexed {
                index: Arc::new(index),
                cache: Arc::new(QueryCache::new(32 << 20)),
                generation: 1,
            },
        }
    }

    fn shape(&self) -> QueryShape {
        QueryShape {
            top: self.source.top_cells()[0],
            depth: u32::MAX,
            texts: false,
            filter: 0,
            pass: None,
        }
    }

    fn bbox(&self) -> Rect {
        self.source
            .cell_bbox(self.shape().top)
            .expect("a box for the top cell")
    }

    /// A camera over the whole layout, `size` pixels, at a scale that is not a power of two.
    fn camera(&self, size: [u32; 2]) -> Camera {
        let mut cam = Camera::new((0, 0), 1.0, size);
        cam.fit(self.bbox(), 8.0);
        cam
    }
}

#[test]
fn a_settled_window_is_the_still() {
    let Some(g) = gpu() else { return };
    let (device, queue) = (g.device.clone(), g.queue.clone());
    let layout = Layout::new();
    let cam = layout.camera([700, 500]);
    let shape = layout.shape();
    let styles = LayerStyles::new(layout.source.layers().len());

    let still = render_still_with(
        &device,
        &queue,
        &g.sink,
        &layout.source,
        &shape,
        &cam,
        &styles,
        BG,
    )
    .expect("a still");
    assert_eq!(still.len(), 700 * 500 * 4);
    assert!(!all_background(&still), "the layout drew nothing");
    let again = render_still_with(
        &device,
        &queue,
        &g.sink,
        &layout.source,
        &shape,
        &cam,
        &styles,
        BG,
    )
    .unwrap();
    assert_eq!(still, again, "a still is not deterministic");

    // The scheduler's scenes, drawn through the window's path, are the same picture.
    let mut sched = TileScheduler::new(256 << 20, 256 << 20, 2);
    let sizing = layout.source.sizing(shape.top, 4 << 30).unwrap();
    sched.set_source(layout.source.clone(), sizing);
    sched.set_view(&cam, shape);
    let started = Instant::now();
    let mut kept = Vec::new();
    loop {
        kept.extend(sched.poll());
        if sched.idle() {
            kept.extend(sched.poll());
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{:?}",
            sched.stats()
        );
        thread::sleep(Duration::from_millis(1));
    }
    let draw = sched.draw_list(&cam);
    assert!(!draw.is_empty());
    let tiles: Vec<TileDraw> = draw.iter().map(TileDraw::from).collect();
    let layers = layout.source.layers();
    let by_generation: HashMap<u64, Arc<Vec<LayerKey>>> = (1..=1)
        .filter_map(|g| sched.layers_of(g).map(|l| (g, l)))
        .collect();
    let layers_of = |g: u64| by_generation.get(&g).cloned();
    let sheet = StyleSheet {
        styles: &styles,
        current: &layers,
        layers_of: &layers_of,
    };
    let mut rig = Rig::new(device.clone(), queue.clone(), g.sink.clone());
    let windowed = render_to_rgba(
        &mut rig.renderer,
        &device,
        &queue,
        &cam,
        &tiles,
        &sheet,
        BG,
        &Overlay::default(),
    )
    .unwrap();
    assert_eq!(windowed, still, "the settled window differs from the still");
    assert_eq!(rig.renderer.last_frame().no_layers, 0);
    // Drawing the same list again uploads nothing.
    let uploads = rig.renderer.uploads();
    render_to_rgba(
        &mut rig.renderer,
        &device,
        &queue,
        &cam,
        &tiles,
        &sheet,
        BG,
        &Overlay::default(),
    )
    .unwrap();
    assert_eq!(rig.renderer.uploads(), uploads);

    // Nothing is drawn for a view of no size.
    let empty = Camera::new((0, 0), 1.0, [0, 0]);
    let none = render_still_with(
        &device,
        &queue,
        &g.sink,
        &layout.source,
        &shape,
        &empty,
        &styles,
        BG,
    )
    .unwrap();
    assert!(none.is_empty());
    let _ = CancelFlag::new();
}

/// One opaque-ish rectangle across the four tiles around the origin at `level`, in dbu.
fn four_tile_scenes(level: i8) -> Vec<TileDraw> {
    let unit = 1i64 << level;
    let r = 200 * unit;
    let all = batch(1, &[rect_points(-r, -r, r, r)]);
    [(-1, -1), (0, -1), (-1, 0), (0, 0)]
        .iter()
        .map(|&(ix, iy)| {
            let at = TileKey { level, ix, iy };
            TileDraw::new(build_at(at, 2, std::slice::from_ref(&all)))
        })
        .collect()
}

#[test]
fn tile_edges_are_exact_at_any_camera_position() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let list = Arc::new(layers.clone());
    let layers_of = move |_: u64| Some(list.clone());
    let sheet = StyleSheet {
        styles: &styles,
        current: &layers,
        layers_of: &layers_of,
    };
    // Over black, so a seam is as dark as it can be; the fill is 0.6 of the layer colour.
    let want = [0, 1, 2].map(|k| (0.6 * f32::from(DEFAULT_PALETTE[1][k])).round() as u8);
    let (mut cases, mut bad) = (0, Vec::new());
    for level in [0i8, 2] {
        let unit = 1i64 << level;
        let tiles = four_tile_scenes(level);
        for mul in [1.0f64, 0.75, 1.5, 0.5, 2.0 / 3.0] {
            for w in [101u32, 102, 103, 151, 200, 201] {
                for h in [99u32, 100, 101] {
                    for sub in [0i128, 1 << 15, 1 << 14, 3 << 14, 12345] {
                        let cam = Camera::new((sub, sub), unit as f64 * mul, [w, h]);
                        let image = render_to_rgba(
                            &mut rig.renderer,
                            &rig.device,
                            &rig.queue,
                            &cam,
                            &tiles,
                            &sheet,
                            [0, 0, 0],
                            &Overlay::default(),
                        )
                        .unwrap();
                        cases += 1;
                        let wrong = (h / 2 - 20..h / 2 + 20)
                            .flat_map(|y| (w / 2 - 20..w / 2 + 20).map(move |x| (x, y)))
                            .find(|&(x, y)| !close(px(&image, w, x, y), want, 2));
                        if let Some((x, y)) = wrong {
                            bad.push(format!(
                                "level {level} scale x{mul:.2} {w}x{h} centre {sub}: ({x}, {y}) is {:?}",
                                px(&image, w, x, y)
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {cases} camera positions show a seam or a double blend, e.g. {:?}",
        bad.len(),
        &bad[..bad.len().min(4)]
    );
}

#[test]
fn owned_pixels_of_neighbours_partition_the_target() {
    // No GPU: the integer rectangles alone must tile the target exactly, whatever the camera does.
    for level in [-2i8, 0, 3] {
        let unit = 2f64.powi(i32::from(level));
        for mul in [0.5, 0.75, 1.0, 1.5, 2.0] {
            for [w, h] in [[101u32, 99], [200, 151], [37, 400]] {
                for sub in [0i128, 1 << 15, 12345, -777_777] {
                    let cam = Camera::new((sub, sub * 3), unit * mul, [w, h]);
                    let mut seen = vec![0u8; (w * h) as usize];
                    let visible = cam.visible();
                    let range = rectilis_viewer::tilekey::tiles_covering(visible, level);
                    for key in range {
                        if let Some([x, y, tw, th]) = tile_pixels(&cam, key) {
                            assert!(x + tw <= w && y + th <= h);
                            for yy in y..y + th {
                                for xx in x..x + tw {
                                    seen[(yy * w + xx) as usize] += 1;
                                }
                            }
                        }
                    }
                    assert!(
                        seen.iter().all(|&n| n == 1),
                        "level {level} x{mul} {w}x{h} centre {sub}: a pixel is owned {} times",
                        seen.iter().copied().find(|&n| n != 1).unwrap_or(1)
                    );
                }
            }
        }
    }
    // Off the target, and a target of no size, own nothing.
    let cam = camera(128, 128, [256, 256]);
    let far = TileKey {
        level: 0,
        ix: 5,
        iy: 5,
    };
    assert_eq!(tile_pixels(&cam, far), None);
    assert_eq!(
        tile_pixels(
            &camera(0, 0, [0, 0]),
            TileKey {
                level: 0,
                ix: 0,
                iy: 0
            }
        ),
        None
    );
    assert_eq!(
        tile_pixels(
            &cam,
            TileKey {
                level: 0,
                ix: 0,
                iy: 0
            }
        ),
        Some([0, 0, 256, 256])
    );
}

#[test]
fn scenes_get_what_the_target_leaves_but_never_under_a_quarter() {
    // The arithmetic of the ruling, without a device.
    assert_eq!(scene_limit(1000, 0), 1000);
    assert_eq!(scene_limit(1000, 300), 700);
    assert_eq!(scene_limit(1000, 750), 250);
    assert_eq!(
        scene_limit(1000, 900),
        250,
        "the floor is a quarter of the share"
    );
    assert_eq!(scene_limit(1000, u64::MAX), 250);
    assert_eq!(scene_limit(0, 5), 0);
    // A transient multisampled texture takes no memory; otherwise it is counted in full.
    let px = 3840u64 * 2160;
    assert_eq!(target_bytes([3840, 2160], false), px * 4 * 5);
    assert_eq!(target_bytes([3840, 2160], true), px * 4);
    assert_eq!(target_bytes([0, 5], false), 0);
}

#[test]
fn a_large_window_is_reported_not_refused() {
    let Some(mut rig) = rig() else { return };
    let share = 1 << 20;
    let mut renderer = rendered(&rig.device, share, &rig.sink);
    std::mem::swap(&mut rig.renderer, &mut renderer);
    let layers = layer_keys(3);
    let styles = LayerStyles::new(3);
    let scene = busy_scene();
    // 1000 x 800 is 3.2 MB of resolved texture alone: over the 1 MiB share.
    let cam = camera(100, 75, [1000, 800]);
    let image = rig.draw(&cam, std::slice::from_ref(&scene), &styles, &layers);
    assert_eq!(rig.renderer.target_size(), Some([1000, 800]));
    assert!(
        !all_background(&image),
        "the target was refused for the share"
    );
    assert!(rig.renderer.over_share());
    let target = rig.renderer.gpu_bytes() - rig.renderer.scene_gpu_bytes();
    assert!(target >= 1000 * 800 * 4);
    // The scenes got the floor, a quarter of the share, and fitted.
    assert_eq!(rig.renderer.scene_limit(), share / 4);
    assert!(rig.renderer.scene_gpu_bytes() > 0);
    assert_eq!(rig.renderer.failures(), 0);
    assert!(
        rig.renderer.errors().is_empty(),
        "{:?}",
        rig.renderer.errors()
    );
    // The target's own bytes are honest about the multisampled texture.
    let t = ViewTarget::new(&rig.device, [640, 480]).unwrap();
    assert_eq!(t.bytes(), target_bytes([640, 480], t.is_transient()));
    // A roomy share leaves the scenes the rest.
    let roomy = rendered(&rig.device, 1 << 30, &rig.sink);
    // Before its first frame there is no target to charge: the limit is the floor.
    assert_eq!(roomy.scene_limit(), 1 << 28);
    assert!(!roomy.over_share());
}

#[test]
fn a_target_the_device_cannot_make_draws_nothing_and_recovers() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(2);
    let styles = LayerStyles::new(2);
    let scene = build(2, &[batch(1, &[rect_points(64, 64, 192, 192)])]);
    let huge = rig.device.limits().max_texture_dimension_2d + 1;
    let list = Arc::new(layers.clone());
    let layers_of = move |_: u64| Some(list.clone());
    let sheet = StyleSheet {
        styles: &styles,
        current: &layers,
        layers_of: &layers_of,
    };
    let result = render_to_rgba(
        &mut rig.renderer,
        &rig.device,
        &rig.queue,
        &camera(128, 128, [huge, 10]),
        &[TileDraw::new(scene.clone())],
        &sheet,
        BG,
        &Overlay::default(),
    );
    let message = result.expect_err("a target the device cannot make is an error");
    assert!(
        message.contains("bigger than this device can make"),
        "{message}"
    );
    assert_eq!(rig.renderer.target_size(), None);
    // Nothing is left half made: a normal frame draws.
    let image = rig.draw(&tile_camera(), &[scene], &styles, &layers);
    assert!(close(
        px(&image, 256, 128, 128),
        tint(DEFAULT_PALETTE[1], 0.6),
        2
    ));
}

#[test]
fn the_overlay_keeps_its_slope_when_an_end_is_far_away() {
    let Some(mut rig) = rig() else { return };
    let layers = layer_keys(1);
    let styles = LayerStyles::new(1);
    // From the origin towards (4e9, 2e9) dbu: a slope of one half, ending far past any clamp.
    let overlay = Overlay {
        fills: Vec::new(),
        outlines: Vec::new(),
        lines: vec![OverlayLine {
            from: Point::new(0, 0),
            to: Point::new(4_000_000_000, 2_000_000_000),
            colour: [255, 255, 0, 255],
        }],
        boxes: Vec::new(),
    };
    let image = rig.draw_tiles(&tile_camera(), &[], &styles, &layers, &overlay);
    // World (200, 100) is screen (200, 156); the line passes through it.
    let column: Vec<_> = (150..=162).map(|y| px(&image, 256, 200, y)).collect();
    let hit = column.iter().any(|p| p[0] > 150 && p[1] > 150 && p[2] < 80);
    assert!(hit, "the far end bent the line: {column:?}");
    // And it is not where a slope of one would put it: world (200, 200) is screen row 56.
    assert!((54..=58).all(|y| px(&image, 256, 200, y) == BG));
}

#[test]
fn the_multisampled_texture_is_transient_exactly_when_it_is_counted_as_free() {
    let Some(g) = gpu() else { return };
    let t = ViewTarget::new(&g.device, [64, 48]).unwrap();
    let transient = wgpu::TextureUsages::TRANSIENT_ATTACHMENT;
    // The real texture's usage, not the flag the target keeps.
    assert_eq!(t.msaa_usage().contains(transient), t.is_transient());
    assert!(
        t.msaa_usage()
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
    );
    assert_eq!(
        t.is_transient(),
        g.device.adapter_info().transient_saves_memory == Some(true)
    );
    // Transient is incompatible with every usage but RENDER_ATTACHMENT; the resolved texture is read.
    assert!(!t.resolved_usage().contains(transient));
    assert_eq!(t.bytes(), target_bytes([64, 48], t.is_transient()));
    eprintln!("transient multisampled texture: {}", t.is_transient());
}
