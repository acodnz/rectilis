// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis render` of a coarse window on a flat cell whose tile parts are drawn from their stored
//! coverage grids: the parts arrive as coverage grids, not as a `Density` for every covered cell,
//! and the picture stays within the golden metric of the picture from before that change
//! (`tests/data/coarse_flat-before.png`, Task 14's metric: a pixel mismatches when a channel moves
//! by more than 48, and 1 % of pixels may). The golden was rendered by the `rectilis` of `main`
//! 5ad9f9e; `RECTILIS_BLESS_WITH=<an rectilis binary>` writes it again with that binary.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::{COARSE_FLAT_VIEW, coarse_flat_case, library_bytes};
use rectilis_index::{IndexOptions, open_or_build};
use serde_json::Value;
use tiny_skia::Pixmap;

const SIDE: u32 = 512;
const CHANNEL_TOLERANCE: u8 = 48;
const LIMIT: f64 = 1.0;

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/coarse_flat-before.png")
}

/// The fixture and its index (every cell tiled into parts of about 64 shapes) in `dir`.
fn layout(dir: &Path) -> (PathBuf, PathBuf) {
    let gds = dir.join("coarse_flat.gds");
    fs::write(&gds, library_bytes(&coarse_flat_case().library).unwrap()).unwrap();
    let idx = dir.join("coarse_flat.rctidx");
    let opts = IndexOptions {
        tile_all: true,
        leaf_target_shapes: 64,
        ..IndexOptions::default()
    };
    open_or_build(&gds, Some(&idx), &opts, &mut |_| {}).unwrap();
    (gds, idx)
}

fn render(bin: &Path, gds: &Path, idx: &Path, png: &Path) -> Value {
    let [x1, y1, x2, y2] = COARSE_FLAT_VIEW;
    let out = Command::new(bin)
        .args(["--json", "--quiet", "--index"])
        .arg(idx)
        .arg("render")
        .arg(gds)
        .args(["--top", "TOP", "--box", &format!("{x1},{y1},{x2},{y2}")])
        .args(["--width", "512", "--height", "512", "--png"])
        .arg(png)
        .output()
        .expect("run rectilis");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn rgba(path: &Path) -> Vec<u8> {
    let p = Pixmap::load_png(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!((p.width(), p.height()), (SIDE, SIDE));
    p.data().to_vec()
}

/// Per cent of pixels where some colour channel differs by more than the tolerance.
fn mismatch(a: &[u8], b: &[u8]) -> f64 {
    let bad = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > CHANNEL_TOLERANCE))
        .count();
    100.0 * bad as f64 / f64::from(SIDE * SIDE)
}

fn flipped(a: &[u8]) -> Vec<u8> {
    a.chunks(SIDE as usize * 4)
        .rev()
        .flatten()
        .copied()
        .collect()
}

#[test]
fn coarse_flat_render_matches_before() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let (gds, idx) = layout(dir.path());
    if let Some(bin) = std::env::var_os("RECTILIS_BLESS_WITH") {
        render(Path::new(&bin), &gds, &idx, &golden_path());
    }
    let png = dir.path().join("now.png");
    let json = render(Path::new(env!("CARGO_BIN_EXE_rectilis")), &gds, &idx, &png);
    let lod = &json["lod"];
    let from_coverage = lod["tiles_from_coverage"].as_u64().unwrap();
    let grids = lod["coverage_grids"].as_u64().unwrap();
    // The window is drawn from stored coverage grids, and each part drawn so is one grid.
    assert!(from_coverage > 0, "{json}");
    assert!(grids >= from_coverage, "{json}");
    assert_eq!(json["densities"].as_u64(), Some(0), "{json}");
    let before = rgba(&golden_path());
    let now = rgba(&png);
    // The comparison has to be able to fail.
    let blank: Vec<u8> = before
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|_| [0, 0, 0, 255])
        .collect();
    assert!(
        mismatch(&before, &blank) > LIMIT,
        "the golden is nearly blank"
    );
    assert!(
        mismatch(&before, &flipped(&before)) > LIMIT,
        "the golden matches its own flip"
    );
    let share = mismatch(&before, &now);
    let worst = before.iter().zip(&now).map(|(a, b)| a.abs_diff(*b)).max();
    eprintln!(
        "coarse_flat: {share:.3} % mismatched, largest channel difference {worst:?}, {from_coverage} parts from coverage, {grids} grids"
    );
    assert!(
        share <= LIMIT,
        "{share:.3} % of pixels differ by over {CHANNEL_TOLERANCE} (limit {LIMIT} %)"
    );
}
