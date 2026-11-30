// SPDX-License-Identifier: MIT OR Apache-2.0
//! The renderer's GPU budget: the per-frame upload allowance, the share and eviction, and a lost
//! device. With no adapter the tests skip, unless `RECTILIS_REQUIRE_GPU=1`.
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rectilis_geom::Point;
use rectilis_index::model::LayerKey;
use rectilis_index::query::{QueryEvent, ShapeBatch};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::gpu::offscreen::render_to_rgba;
use rectilis_viewer::gpu::{
    DEVICE_LOST, LayoutRenderer, Overlay, StyleSheet, TARGET_FORMAT, TileDraw,
    UPLOAD_BYTES_PER_FRAME,
};
use rectilis_viewer::scene::{SceneBuilder, SlotTable, TileScene};
use rectilis_viewer::style::LayerStyles;
use rectilis_viewer::tilekey::TileKey;

mod common;
use common::{Gpu, fresh_gpu, gpu};

const BG: [u8; 3] = [20, 30, 40];

fn layer() -> Vec<LayerKey> {
    vec![LayerKey {
        layer: 0,
        datatype: 0,
    }]
}

/// A scene of tile `(ix, iy)` at level 0 made of `count` squares of side `side`, laid out on a
/// 2-dbu grid and moved right by `dx`; scenes that differ in tile or `dx` differ in content, and
/// those with the same `count` and `side` take the same number of GPU bytes.
fn squares(ix: i64, iy: i64, count: i64, side: i64, dx: i64) -> Arc<TileScene> {
    let mut starts = vec![0u32];
    let mut points = Vec::new();
    for i in 0..count {
        let x = 256 * ix + (i % 120) * 2 + dx;
        let y = 256 * iy + (i / 120 % 125) * 2;
        points.extend([
            Point::new(x, y),
            Point::new(x + side, y),
            Point::new(x + side, y + side),
            Point::new(x, y + side),
        ]);
        starts.push(points.len() as u32);
    }
    let table = SlotTable::new(layer());
    let always = |_: u64| true;
    let key = TileKey { level: 0, ix, iy };
    let mut b = SceneBuilder::new(key, 1, &table, &always);
    b.event(&QueryEvent::Shapes(ShapeBatch {
        key: layer()[0],
        starts,
        points,
    }));
    let s = b.finish();
    assert!(!s.over_budget);
    Arc::new(s)
}

fn camera(x: i64, y: i64, size: [u32; 2]) -> Camera {
    Camera::new((i128::from(x) << 16, i128::from(y) << 16), 1.0, size)
}

/// The camera that shows tile (0, 0) of level 0 exactly.
fn tile_camera() -> Camera {
    camera(128, 128, [256, 256])
}

struct Rig {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: LayoutRenderer,
}

impl Rig {
    fn new(g: &Gpu, share: u64) -> Rig {
        Rig {
            device: g.device.clone(),
            queue: g.queue.clone(),
            renderer: LayoutRenderer::with_sink(&g.device, share, TARGET_FORMAT, 1, g.sink.clone()),
        }
    }

    fn try_draw(&mut self, cam: &Camera, scenes: &[&Arc<TileScene>]) -> Result<Vec<u8>, String> {
        let layers = layer();
        let styles = LayerStyles::new(1);
        let list = Arc::new(layers.clone());
        let layers_of = move |_: u64| Some(list.clone());
        let sheet = StyleSheet {
            styles: &styles,
            current: &layers,
            layers_of: &layers_of,
        };
        let tiles: Vec<TileDraw> = scenes.iter().map(|s| TileDraw::new((*s).clone())).collect();
        render_to_rgba(
            &mut self.renderer,
            &self.device,
            &self.queue,
            cam,
            &tiles,
            &sheet,
            BG,
            &Overlay::default(),
        )
    }

    fn draw(&mut self, cam: &Camera, scenes: &[&Arc<TileScene>]) -> Vec<u8> {
        self.try_draw(cam, scenes).expect("a frame")
    }
}

fn all_background(image: &[u8]) -> bool {
    image.as_chunks::<4>().0.iter().all(|p| p[..3] == BG)
}

/// What one scene takes on the GPU, found on a renderer of its own.
fn gpu_size(g: &Gpu, scene: &Arc<TileScene>) -> u64 {
    let mut probe =
        LayoutRenderer::with_sink(&g.device, u64::MAX, TARGET_FORMAT, 1, g.sink.clone());
    assert!(probe.upload(&g.device, scene));
    probe.scene_gpu_bytes()
}

#[test]
fn upload_budget_spreads_over_frames() {
    let Some(g) = gpu() else { return };
    let mut rig = Rig::new(&g, u64::MAX);
    // Six tiles of over 3 MiB each: more than twice the allowance of one frame.
    let scenes: Vec<Arc<TileScene>> = (0..6)
        .map(|k| squares(k % 3, k / 3, 45_000, 3, k))
        .collect();
    let sizes: Vec<u64> = scenes.iter().map(|s| gpu_size(&g, s)).collect();
    let total: u64 = sizes.iter().sum();
    assert!(total > 2 * UPLOAD_BYTES_PER_FRAME, "{total}");
    assert!(
        sizes.iter().all(|&s| s < UPLOAD_BYTES_PER_FRAME),
        "{sizes:?}"
    );

    let cam = camera(384, 256, [768, 512]);
    let refs: Vec<&Arc<TileScene>> = scenes.iter().collect();
    let mut frames = 0;
    let mut previous = 0;
    loop {
        frames += 1;
        assert!(frames <= 6, "uploads did not finish");
        let image = rig.draw(&cam, &refs);
        let now = rig.renderer.uploads().1;
        let stats = rig.renderer.last_frame();
        // A frame uploads within the allowance, or one scene alone.
        assert!(
            now - previous <= UPLOAD_BYTES_PER_FRAME,
            "frame {frames} uploaded {}",
            now - previous
        );
        assert!(now > previous, "frame {frames} made no progress");
        previous = now;
        assert_eq!(stats.drawn + stats.deferred, 6, "{stats:?}");
        assert!(!all_background(&image));
        if stats.deferred == 0 {
            break;
        }
        assert!(stats.drawn < 6);
    }
    assert!(frames >= 2, "the allowance did not spread anything");
    assert_eq!(rig.renderer.uploads().0, 6);
    assert_eq!(rig.renderer.scene_gpu_bytes(), total);
    // Settled: another frame uploads nothing and draws the same picture.
    let before = rig.renderer.uploads();
    let again = rig.draw(&cam, &refs);
    assert_eq!(rig.renderer.uploads(), before);
    assert_eq!(rig.renderer.last_frame().drawn, 6);
    assert_eq!(rig.renderer.last_frame().deferred, 0);
    assert_eq!(again, rig.draw(&cam, &refs));
    assert!(g.sink.errors().is_empty(), "{:?}", g.sink.errors());
}

#[test]
fn oversized_scene_still_lands() {
    let Some(g) = gpu() else { return };
    // 100,000 squares: over the allowance on its own.
    let big = squares(0, 0, 100_000, 4, 0);
    let small = squares(0, 0, 500, 3, 0);
    let big_size = gpu_size(&g, &big);
    assert!(big_size > UPLOAD_BYTES_PER_FRAME, "{big_size}");
    let small_size = gpu_size(&g, &small);

    // Alone: it lands in the first frame, however big.
    let mut rig = Rig::new(&g, u64::MAX);
    let image = rig.draw(&tile_camera(), &[&big]);
    assert!(rig.renderer.is_resident(&big));
    assert_eq!(rig.renderer.scene_gpu_bytes(), big_size);
    assert_eq!(rig.renderer.last_frame().deferred, 0);
    assert!(!all_background(&image));

    // A small scene first, then the big one: the big one waits one frame and lands alone in the next.
    let mut rig = Rig::new(&g, u64::MAX);
    rig.draw(&tile_camera(), &[&small, &big]);
    assert!(rig.renderer.is_resident(&small));
    assert!(!rig.renderer.is_resident(&big));
    assert_eq!(rig.renderer.last_frame().deferred, 1);
    rig.draw(&tile_camera(), &[&small, &big]);
    assert!(rig.renderer.is_resident(&big));
    assert_eq!(rig.renderer.last_frame().deferred, 0);
    assert_eq!(rig.renderer.scene_gpu_bytes(), small_size + big_size);

    // The big one first: it lands and the small one waits.
    let mut rig = Rig::new(&g, u64::MAX);
    rig.draw(&tile_camera(), &[&big, &small]);
    assert!(rig.renderer.is_resident(&big));
    assert!(!rig.renderer.is_resident(&small));
    rig.draw(&tile_camera(), &[&big, &small]);
    assert!(rig.renderer.is_resident(&small));
    assert!(g.sink.errors().is_empty(), "{:?}", g.sink.errors());
}

#[test]
fn gpu_share_is_respected() {
    let Some(g) = gpu() else { return };
    // Four scenes of the same size on one tile.
    let scenes: Vec<Arc<TileScene>> = (0..4).map(|k| squares(0, 0, 12_000, 3, k)).collect();
    let b = gpu_size(&g, &scenes[0]);
    assert!(scenes[1..].iter().all(|s| gpu_size(&g, s) == b));
    let [a, bs, c, _] = [&scenes[0], &scenes[1], &scenes[2], &scenes[3]];

    let mut rig = Rig::new(&g, u64::MAX);
    let cam = tile_camera();
    // An empty frame makes the target and the frame buffers; the share leaves the scenes 2.5 scenes.
    rig.draw(&cam, &[]);
    let fixed = rig.renderer.gpu_bytes();
    let share = fixed + b * 5 / 2;
    rig.renderer.set_gpu_bytes(share);
    let limit = rig.renderer.scene_limit();
    assert_eq!(limit, b * 5 / 2, "the floor must not apply in this test");
    let within = |rig: &Rig| {
        assert!(
            rig.renderer.scene_gpu_bytes() <= rig.renderer.scene_limit(),
            "{} over {}",
            rig.renderer.scene_gpu_bytes(),
            rig.renderer.scene_limit()
        );
        assert!(!rig.renderer.over_share());
    };

    // A, then B, then C: the third needs room, and A was drawn longest ago.
    assert!(!all_background(&rig.draw(&cam, &[a])));
    assert!(!all_background(&rig.draw(&cam, &[bs])));
    assert_eq!(rig.renderer.resident_scenes(), 2);
    assert!(!all_background(&rig.draw(&cam, &[c])));
    within(&rig);
    assert!(
        !rig.renderer.is_resident(a),
        "the least recently drawn stays"
    );
    assert!(rig.renderer.is_resident(bs));
    assert!(rig.renderer.is_resident(c));
    assert_eq!(rig.renderer.last_frame().evicted, 1);
    assert_eq!(rig.renderer.evictions(), 1);

    // A comes back (uploaded again, the picture is right); B is drawn with it so C goes.
    let uploads = rig.renderer.uploads().0;
    assert!(!all_background(&rig.draw(&cam, &[a, bs])));
    within(&rig);
    assert_eq!(rig.renderer.uploads().0, uploads + 1);
    assert!(rig.renderer.is_resident(a));
    assert!(rig.renderer.is_resident(bs));
    assert!(!rig.renderer.is_resident(c));
    assert_eq!(rig.renderer.last_frame().not_resident, 0);

    // Three scenes at once do not fit: the third is left out and nothing drawn is evicted.
    let uploads = rig.renderer.uploads().0;
    rig.draw(&cam, &[a, bs, c]);
    within(&rig);
    let stats = rig.renderer.last_frame();
    assert_eq!((stats.drawn, stats.not_resident, stats.evicted), (2, 1, 0));
    assert!(rig.renderer.is_resident(a) && rig.renderer.is_resident(bs));
    assert!(!rig.renderer.is_resident(c));
    assert_eq!(rig.renderer.uploads().0, uploads);
    // And again the same answer, with no upload.
    rig.draw(&cam, &[a, bs, c]);
    assert_eq!(rig.renderer.last_frame().not_resident, 1);
    assert_eq!(rig.renderer.uploads().0, uploads);
    assert_eq!(
        rig.renderer.failed_scenes(),
        0,
        "a pinned-set refusal is not a failure"
    );
    within(&rig);

    // A larger share changes the limit: the scene is tried again and lands.
    rig.renderer.set_gpu_bytes(share + b * 2);
    rig.draw(&cam, &[a, bs, c]);
    assert!(rig.renderer.is_resident(c));
    assert_eq!(rig.renderer.last_frame().not_resident, 0);
    assert_eq!(rig.renderer.resident_scenes(), 3);
    assert_eq!(rig.renderer.resident_ids().len(), 3);

    // A smaller share evicts down to it at the next frame, keeping what is drawn.
    rig.renderer.set_gpu_bytes(share);
    rig.draw(&cam, &[c]);
    within(&rig);
    assert!(rig.renderer.is_resident(c));
    assert!(rig.renderer.resident_scenes() <= 2);
    assert!(g.sink.errors().is_empty(), "{:?}", g.sink.errors());
}

/// A rig whose share leaves the scenes room for 2.5 scenes of `b` bytes, measured after an empty
/// frame so the same numbers hold on every adapter.
fn tight_rig(g: &Gpu, cam: &Camera, b: u64) -> Rig {
    let mut rig = Rig::new(g, u64::MAX);
    rig.draw(cam, &[]);
    rig.renderer
        .set_gpu_bytes(rig.renderer.gpu_bytes() + b * 5 / 2);
    assert_eq!(
        rig.renderer.scene_limit(),
        b * 5 / 2,
        "the floor must not apply"
    );
    rig
}

#[test]
fn a_refusal_caused_by_this_frames_scenes_is_not_remembered() {
    let Some(g) = gpu() else { return };
    let scenes: Vec<Arc<TileScene>> = (0..3).map(|k| squares(0, 0, 12_000, 3, k)).collect();
    let b = gpu_size(&g, &scenes[0]);
    let [stand, a, bs] = [&scenes[0], &scenes[1], &scenes[2]];
    let cam = tile_camera();
    let mut rig = tight_rig(&g, &cam, b);
    // A stand-in and two Exacts do not fit together: the last is left out for now...
    rig.draw(&cam, &[stand, a, bs]);
    assert_eq!(rig.renderer.last_frame().not_resident, 1);
    assert!(!rig.renderer.is_resident(bs));
    // ...and when the stand-in goes it lands, with no camera move and no change of share.
    rig.draw(&cam, &[a, bs]);
    assert!(rig.renderer.is_resident(bs), "the tile stayed blank");
    assert_eq!(rig.renderer.last_frame().not_resident, 0);
    assert_eq!(rig.renderer.failed_scenes(), 0);
    assert!(g.sink.errors().is_empty(), "{:?}", g.sink.errors());
}

#[test]
fn a_scene_that_can_never_fit_is_noted_once_and_forgotten_when_things_change() {
    let Some(g) = gpu() else { return };
    let big = squares(0, 0, 12_000, 3, 0);
    let b = gpu_size(&g, &big);
    let cam = tile_camera();
    let mut rig = Rig::new(&g, u64::MAX);
    rig.draw(&cam, &[]);
    // A share whose scene limit is under the scene.
    rig.renderer.set_gpu_bytes(rig.renderer.gpu_bytes() + b / 2);
    assert!(rig.renderer.scene_limit() < b);
    let _ = rig.try_draw(&cam, &[&big]);
    assert_eq!(rig.renderer.failed_scenes(), 1);
    assert_eq!(rig.renderer.last_frame().not_resident, 1);
    let noted = rig.renderer.errors();
    assert_eq!(noted.len(), 1, "{noted:?}");
    assert!(noted[0].contains("share"), "{noted:?}");
    // Not tried or noted again while nothing changes (each frame starts with no messages).
    assert!(rig.try_draw(&cam, &[&big]).is_ok());
    assert!(rig.renderer.errors().is_empty());
    assert_eq!(rig.renderer.failed_scenes(), 1);
    // The camera going a long way forgets it, and the next sight of the scene notes it again.
    rig.draw(&camera(128_128, 128, [256, 256]), &[]);
    assert_eq!(
        rig.renderer.failed_scenes(),
        0,
        "a far move forgets failures"
    );
    let _ = rig.try_draw(&cam, &[&big]);
    assert_eq!(rig.renderer.failed_scenes(), 1);
    // A bigger share forgets it too, and the scene lands.
    rig.renderer.set_gpu_bytes(rig.renderer.gpu_bytes() + 2 * b);
    let _ = rig.try_draw(&cam, &[&big]);
    assert_eq!(rig.renderer.failed_scenes(), 0);
    assert!(rig.renderer.is_resident(&big));
    rig.renderer.clear_errors();
}

#[test]
fn a_deferred_scene_goes_first_next_frame_so_panning_cannot_starve_it() {
    let Some(g) = gpu() else { return };
    let big = squares(0, 0, 100_000, 4, 0);
    assert!(gpu_size(&g, &big) > UPLOAD_BYTES_PER_FRAME);
    let mut rig = Rig::new(&g, u64::MAX);
    let cam = tile_camera();
    // Every frame a new small scene arrives ahead of the big one in the list.
    let first = squares(0, 0, 500, 3, 0);
    rig.draw(&cam, &[&first, &big]);
    assert_eq!(rig.renderer.last_frame().deferred, 1);
    let second = squares(0, 0, 500, 3, 1);
    rig.draw(&cam, &[&second, &first, &big]);
    assert!(
        rig.renderer.is_resident(&big),
        "the deferred scene was starved"
    );
    // The newcomer waits its turn instead and lands the frame after.
    assert!(!rig.renderer.is_resident(&second));
    rig.draw(&cam, &[&second, &first, &big]);
    assert!(rig.renderer.is_resident(&second));
}

#[test]
fn renderers_on_one_device_share_the_error_sink() {
    let Some(g) = gpu() else { return };
    let mut first = Rig::new(&g, u64::MAX);
    let mut second = Rig::new(&g, u64::MAX);
    g.sink.clear();
    // The second renderer cannot make a target this wide; the first one sees the message.
    let huge = g.device.limits().max_texture_dimension_2d + 1;
    let result = second.try_draw(&camera(0, 0, [huge, 10]), &[]);
    assert!(result.is_err());
    assert!(
        first
            .renderer
            .errors()
            .iter()
            .any(|e| e.contains("bigger than this device can make")),
        "{:?}",
        first.renderer.errors()
    );
    first.renderer.clear_errors();
    assert!(second.renderer.errors().is_empty());
    assert!(!all_background(
        &first.draw(&tile_camera(), &[&squares(0, 0, 500, 3, 0)])
    ));
    assert!(g.sink.errors().is_empty(), "{:?}", g.sink.errors());
}

#[test]
fn device_lost_is_reported() {
    // A device of its own: this test destroys it.
    let Some(g) = fresh_gpu() else { return };
    let scene = squares(0, 0, 500, 3, 0);
    let mut rig = Rig::new(&g, u64::MAX);
    assert!(!all_background(&rig.draw(&tile_camera(), &[&scene])));
    assert!(!rig.renderer.is_lost());
    assert!(rig.renderer.errors().is_empty());

    g.device.destroy();
    // wgpu tells the callback when the device is polled; wait a bounded time for it.
    for _ in 0..500 {
        let _ = g.device.poll(wgpu::PollType::Poll);
        if g.sink.is_lost() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        rig.renderer.is_lost(),
        "the device-lost callback never fired"
    );

    // A frame after the loss: no panic, nothing drawn, the message says what to do.
    let result = rig.try_draw(&tile_camera(), &[&scene]);
    let message = result.expect_err("a frame on a lost device is an error");
    assert!(message.contains(DEVICE_LOST), "{message}");
    assert_eq!(DEVICE_LOST, "GPU lost; reopen the window");
    let errors = rig.renderer.errors();
    assert_eq!(
        errors.iter().filter(|e| *e == DEVICE_LOST).count(),
        1,
        "{errors:?}"
    );
    assert_eq!(errors.last().map(String::as_str), Some(DEVICE_LOST));
    assert_eq!(rig.renderer.resident_scenes(), 0);
    assert_eq!(rig.renderer.scene_gpu_bytes(), 0);
    assert_eq!(rig.renderer.target_size(), None);
    assert!(!rig.renderer.upload(&rig.device, &scene));
    // Again, and after clearing: still reported, still no panic.
    rig.renderer.clear_errors();
    assert!(rig.try_draw(&tile_camera(), &[&scene]).is_err());
    assert_eq!(rig.renderer.errors(), vec![DEVICE_LOST.to_string()]);
    // Dropping a renderer whose device is gone is quiet as well.
    drop(rig);
}
