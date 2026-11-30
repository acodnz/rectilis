// SPDX-License-Identifier: MIT OR Apache-2.0
//! The viewer's picture of a coarse window on a flat cell whose tile parts are drawn from their
//! stored coverage grids, against `rectilis render`'s picture of the same window from before those
//! parts arrived as grids (`crates/rectilis-cli/tests/data/coarse_flat-before.png`, see that
//! crate's `tests/coarse_flat.rs`). Task 14's metric: a pixel mismatches when a channel moves by
//! more than 48, and 1 % of pixels may. With no adapter the test skips, unless
//! `RECTILIS_REQUIRE_GPU=1` (see `tests/common`).
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rectilis_fixtures::{COARSE_FLAT_VIEW, coarse_flat_case, library_bytes};
use rectilis_index::qcache::QueryCache;
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::scheduler::QueryShape;
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::{render_still_with, still_scenes};
use rectilis_viewer::style::LayerStyles;

const SIDE: u32 = 512;
const CHANNEL_TOLERANCE: u8 = 48;
const LIMIT: f64 = 1.0;

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rectilis-cli/tests/data/coarse_flat-before.png")
}

fn read_png(path: &Path) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(
        fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    ));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().expect("a bounded picture")];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (SIDE, SIDE));
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => panic!("unexpected colour type {other:?}"),
    }
}

fn mismatch(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let bad = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > CHANNEL_TOLERANCE))
        .count();
    100.0 * bad as f64 / f64::from(SIDE * SIDE)
}

#[test]
fn coarse_flat_still_matches_render_before() {
    let Some(g) = common::gpu() else { return };
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let gds = dir.path().join("coarse_flat.gds");
    fs::write(&gds, library_bytes(&coarse_flat_case().library).unwrap()).unwrap();
    let opts = IndexOptions {
        tile_all: true,
        leaf_target_shapes: 64,
        ..IndexOptions::default()
    };
    let idx = dir.path().join("coarse_flat.rctidx");
    let (index, _) = open_or_build(&gds, Some(&idx), &opts, &mut |_| {}).unwrap();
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
    let [x1, y1, x2, y2] = COARSE_FLAT_VIEW;
    let centre = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi)) / 2 * (1 << 16);
    let cam = Camera::new(
        (centre(x1, x2), centre(y1, y2)),
        (x2 - x1) as f64 / f64::from(SIDE),
        [SIDE, SIDE],
    );
    // The viewer's tiles are drawn from stored coverage grids as grids.
    let scenes = still_scenes(&source, &shape, &cam).unwrap();
    let grids: u64 = scenes.iter().map(|s| s.stats.coverage_grids).sum();
    let densities: u64 = scenes.iter().map(|s| s.stats.densities).sum();
    assert!(grids > 0, "no coverage grids in {} tiles", scenes.len());
    assert_eq!(densities, 0);
    let styles = LayerStyles::new(source.layers().len());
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
    let golden = read_png(&golden_path());
    let share = mismatch(&still, &golden);
    let worst = still.iter().zip(&golden).map(|(a, b)| a.abs_diff(*b)).max();
    eprintln!(
        "coarse_flat: viewer against render {share:.3} % mismatched, largest channel difference {worst:?}, {grids} grids"
    );
    assert!(
        share <= LIMIT,
        "{share:.3} % of pixels differ by over {CHANNEL_TOLERANCE} (limit {LIMIT} %)"
    );
}
