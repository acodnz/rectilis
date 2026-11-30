// SPDX-License-Identifier: MIT OR Apache-2.0
//! A still whose scenes come to more than one frame's upload allowance: `render_still` draws
//! until every scene has landed, so its picture is the settled one, byte for byte. With no
//! adapter the tests skip, unless `RECTILIS_REQUIRE_GPU=1` (see `tests/common`).
mod common;

use std::fs;
use std::sync::Arc;

use rectilis_fixtures::{DENSE_RECTS_VIEW, dense_rects_case, library_bytes};
use rectilis_index::qcache::QueryCache;
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::gpu::offscreen::render_to_rgba;
use rectilis_viewer::gpu::{
    LayoutRenderer, Overlay, StyleSheet, TARGET_FORMAT, TileDraw, UPLOAD_BYTES_PER_FRAME,
    scene_gpu_size,
};
use rectilis_viewer::scheduler::QueryShape;
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::{render_still_with, still_scenes};
use rectilis_viewer::style::LayerStyles;

const SIDE: u32 = 512;

#[test]
fn a_still_over_the_upload_allowance_is_the_settled_picture() {
    let Some(g) = common::gpu() else { return };
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let gds = dir.path().join("dense_rects.gds");
    fs::write(&gds, library_bytes(&dense_rects_case().library).unwrap()).unwrap();
    let idx = dir.path().join("dense_rects.rctidx");
    let (index, _) =
        open_or_build(&gds, Some(&idx), &IndexOptions::default(), &mut |_| {}).unwrap();
    let source = DataSource::Indexed {
        index: Arc::new(index),
        cache: Arc::new(QueryCache::new(32 << 20)),
        generation: 1,
    };
    let shape = QueryShape {
        top: source.cell_by_name("TOP").unwrap(),
        depth: u32::MAX,
        texts: false,
        filter: 0,
        pass: None,
    };
    let [x1, y1, x2, y2] = DENSE_RECTS_VIEW;
    let centre = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi)) / 2 * (1 << 16);
    let cam = Camera::new(
        (centre(x1, x2), centre(y1, y2)),
        (x2 - x1) as f64 / f64::from(SIDE),
        [SIDE, SIDE],
    );
    let styles = LayerStyles::new(source.layers().len());

    // The scenes need more than one frame to land.
    let scenes = still_scenes(&source, &shape, &cam).unwrap();
    let bytes: u64 = scenes.iter().map(|s| scene_gpu_size(s)).sum();
    assert!(
        bytes > UPLOAD_BYTES_PER_FRAME,
        "{bytes} bytes of scenes in {} tiles is within one frame",
        scenes.len()
    );

    // The settled picture: the same scenes drawn by one renderer, frame after frame, until none
    // waits for the allowance.
    let layers = Arc::new(source.layers());
    let list = layers.clone();
    let generation = source.generation();
    let layers_of = move |g: u64| (g == generation).then(|| list.clone());
    let sheet = StyleSheet {
        styles: &styles,
        current: layers.as_slice(),
        layers_of: &layers_of,
    };
    let tiles: Vec<TileDraw> = scenes.into_iter().map(TileDraw::new).collect();
    let mut renderer =
        LayoutRenderer::with_sink(&g.device, u64::MAX, TARGET_FORMAT, 1, g.sink.clone());
    let mut frames = 0;
    let settled = loop {
        frames += 1;
        let image = render_to_rgba(
            &mut renderer,
            &g.device,
            &g.queue,
            &cam,
            &tiles,
            &sheet,
            [0, 0, 0],
            &Overlay::default(),
        )
        .unwrap();
        if renderer.last_frame().deferred == 0 {
            break image;
        }
        assert!(frames < 64, "the scenes never landed");
    };
    assert!(frames > 1, "everything landed in one frame");

    let still = render_still_with(
        &g.device,
        &g.queue,
        &g.sink,
        &source,
        &shape,
        &cam,
        &styles,
        [0, 0, 0],
    )
    .unwrap();
    let differ = still
        .chunks(4)
        .zip(settled.chunks(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        differ == 0,
        "{differ} of {} pixels differ from the picture settled after {frames} frames",
        SIDE * SIDE
    );
}
