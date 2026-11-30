// SPDX-License-Identifier: MIT OR Apache-2.0
//! The viewer's pictures against `rectilis render`'s, on the synthetic fixtures. The goldens in
//! `tests/golden/` are `rectilis render` output (`scripts/regen-viewer-goldens.sh`, no GPU), so this
//! is the viewer measured against the reference renderer, not against itself. Every view is 512 x
//! 512 pixels with a box 512 x 2^k dbu wide (`tests/golden/views.txt`). Each fixture has the whole
//! top, centred and padded, and its central eighth, then a content view centred on something in
//! it; two fixtures add views far enough out for the index to answer with cell boxes, densities and
//! coverage grids, which the test asserts from what the viewer's queries returned. A view fails
//! when more than its share of pixels differ by over 48 in some channel (4 % for a whole top, 1 %
//! for the others); the pictures involved are then written under `target/golden-failures/`.
//!
//! A golden has to be able to fail: against an empty picture and against its own y-flip it must
//! differ by more than its limit (`every_golden_can_fail`), or `views.txt` marks the view
//! `nonbinding` (it is still compared) and every fixture keeps at least one binding view.
//!
//! With no adapter the tests skip, unless `RECTILIS_REQUIRE_GPU=1` (see `tests/common`).
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rectilis_fixtures::{cases, library_bytes, viewer_cases};
use rectilis_index::qcache::QueryCache;
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::scheduler::QueryShape;
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::{render_still_with, still_scenes};
use rectilis_viewer::style::{DEFAULT_PALETTE, FILL_ALPHA, LayerStyles};

use common::pictures::{
    CHANNEL_TOLERANCE, EIGHTH_LIMIT, SIDE, difference, failure_dir, mismatch, read_png, rule,
    write_png,
};

/// The most mismatched pixels, in per cent, in the whole top.
const TOP_LIMIT: f64 = 4.0;

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// One line of `views.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    fixture: String,
    top: String,
    name: String,
    /// `x1, y1, x2, y2` in dbu.
    bbox: [i64; 4],
    /// A view that cannot fail (see `every_golden_can_fail`) is still compared but does not bind.
    binding: bool,
    /// The kinds of item the index's query has to return for this view.
    needs: Vec<String>,
}

impl View {
    /// The whole top has the loose limit of 4 %; the central eighth and every other view (content
    /// and summary views) are held to 1 %.
    fn limit(&self) -> f64 {
        if self.name == "top" {
            TOP_LIMIT
        } else {
            EIGHTH_LIMIT
        }
    }

    fn camera(&self) -> Camera {
        let [x1, y1, x2, y2] = self.bbox;
        let centre = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi)) / 2 * (1 << 16);
        let scale = (x2 - x1) as f64 / f64::from(SIDE);
        Camera::new((centre(x1, x2), centre(y1, y2)), scale, [SIDE, SIDE])
    }
}

fn views() -> Vec<View> {
    let text = fs::read_to_string(golden_dir().join("views.txt")).expect("views.txt");
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            assert!(f.len() >= 9, "bad line in views.txt: {l:?}");
            let n = |i: usize| f[i].parse::<i64>().expect("a number in views.txt");
            View {
                fixture: f[0].to_string(),
                top: f[1].to_string(),
                name: f[2].to_string(),
                bbox: [n(3), n(4), n(5), n(6)],
                binding: match f[7] {
                    "binding" => true,
                    "nonbinding" => false,
                    other => panic!("binding or nonbinding, not {other:?}: {l:?}"),
                },
                needs: f[8]
                    .split(',')
                    .filter(|w| *w != "-")
                    .map(str::to_string)
                    .collect(),
            }
        })
        .collect()
}

fn views_of(fixture: &str) -> Vec<View> {
    let found: Vec<View> = views()
        .into_iter()
        .filter(|v| v.fixture == fixture)
        .collect();
    assert!(
        found.len() >= 3,
        "{fixture} needs a top, an eighth and a content view"
    );
    found
}

struct Layout {
    _dir: tempfile::TempDir,
    source: DataSource,
}

impl Layout {
    fn new(fixture: &str) -> Layout {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let case = cases()
            .into_iter()
            .chain(viewer_cases())
            .find(|c| c.name == fixture)
            .unwrap_or_else(|| panic!("no fixture named {fixture}"));
        let path = dir.path().join(format!("{fixture}.gds"));
        fs::write(&path, library_bytes(&case.library).expect("GDSII bytes")).unwrap();
        let idx = dir.path().join(format!("{fixture}.rctidx"));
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

    fn shape(&self, top: &str) -> QueryShape {
        QueryShape {
            top: self.source.cell_by_name(top).expect("the top cell"),
            depth: u32::MAX,
            texts: false,
            filter: 0,
            pass: None,
        }
    }
}

fn check_fixture(fixture: &str) {
    let Some(g) = common::gpu() else { return };
    let layout = Layout::new(fixture);
    let styles = LayerStyles::new(layout.source.layers().len());
    let mut failures = Vec::new();
    for view in views_of(fixture) {
        let still = render_still_with(
            &g.device,
            &g.queue,
            &g.sink,
            &layout.source,
            &layout.shape(&view.top),
            &view.camera(),
            &styles,
            [0, 0, 0],
        )
        .unwrap_or_else(|e| panic!("{fixture} {}: {e}", view.name));
        let name = format!("{fixture}-{}", view.name);
        let got = items(&layout, &view);
        for kind in &view.needs {
            if !has(&got, kind) {
                failures.push(format!("{name}: the query returned no {kind} ({got:?})"));
            }
        }
        let golden_path = golden_dir().join(format!("{name}.png"));
        let golden = read_png(&golden_path);
        let share = mismatch(&still, &golden);
        eprintln!(
            "{name}: {share:.3} % mismatched (limit {} %), items {got:?}",
            view.limit()
        );
        if share > view.limit() {
            let dir = failure_dir();
            write_png(&dir.join(format!("{name}-viewer.png")), &still);
            write_png(&dir.join(format!("{name}-render.png")), &golden);
            write_png(
                &dir.join(format!("{name}-diff.png")),
                &difference(&still, &golden),
            );
            failures.push(format!(
                "{name}: {share:.3} % of pixels differ by over {CHANNEL_TOLERANCE}, limit {} %",
                view.limit()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{}; pictures in {}",
        failures.join("; "),
        failure_dir().display()
    );
}

macro_rules! golden {
    ($($fixture:ident),* $(,)?) => {$(
        #[test]
        fn $fixture() {
            check_fixture(stringify!($fixture));
        }
    )*};
}

mod golden_fixtures {
    use super::check_fixture;

    golden!(
        boxes_layers,
        aref_grid,
        aref_skewed,
        sref_mag_angle,
        sref_orthogonal,
        polygons_any_angle,
        paths_round_and_diagonal,
        big_polygon_multi_xy,
        dense_tile,
        deep_hierarchy,
        summary_blocks,
        fine_lattice,
    );
}

#[test]
fn views_follow_the_rule() {
    let all = views();
    let fixtures: std::collections::BTreeSet<String> =
        all.iter().map(|v| v.fixture.clone()).collect();
    assert_eq!(fixtures.len(), 12, "ten fixtures and the two for summaries");
    for fixture in fixtures {
        let found = views_of(&fixture);
        let layout = Layout::new(&fixture);
        let bbox = layout
            .source
            .cell_bbox(layout.source.cell_by_name(&found[0].top).unwrap())
            .expect("a box for the top");
        let want = rule([bbox.min.x, bbox.min.y, bbox.max.x, bbox.max.y]);
        assert!(
            found.iter().any(|v| v.binding),
            "{fixture} has no binding view"
        );
        assert_eq!(found[0].name, "top");
        assert_eq!(found[1].name, "eighth");
        assert_eq!(found[0].bbox, want[0], "{fixture} top view");
        assert_eq!(found[1].bbox, want[1], "{fixture} eighth view");
        // Any further view is 512 x 2^k dbu wide and square, on a whole-dbu centre.
        for v in &found {
            let [x1, y1, x2, y2] = v.bbox;
            let (w, h) = (x2 - x1, y2 - y1);
            assert_eq!(w, h, "{fixture}-{} is not square", v.name);
            assert!(
                w > 0 && (512 % w == 0 || (w % 512 == 0 && (w as u64 / 512).is_power_of_two())),
                "{fixture}-{} is not 512 x 2^k dbu wide",
                v.name
            );
            assert!((x1 + x2) % 2 == 0 && (y1 + y2) % 2 == 0);
        }
    }
}

#[test]
fn mismatch_counts_pixels_over_the_tolerance() {
    let a = vec![10u8; 4 * 100];
    let mut b = a.clone();
    // Ten pixels at exactly the tolerance do not count; five just over it do.
    for p in 0..10 {
        b[p * 4 + 1] += CHANNEL_TOLERANCE;
    }
    for p in 10..15 {
        b[p * 4 + 2] += CHANNEL_TOLERANCE + 1;
    }
    assert_eq!(mismatch(&a, &b), 5.0);
    assert_eq!(mismatch(&a, &a), 0.0);
}

/// `rgba` flipped top to bottom.
fn flipped(rgba: &[u8]) -> Vec<u8> {
    let row = SIDE as usize * 4;
    rgba.chunks(row).rev().flatten().copied().collect()
}

/// A golden has to be able to fail: against an empty picture and against its own y-flip it must
/// mismatch by more than its limit, or a viewer that drew nothing (or drew upside down) would pass.
/// A view that cannot is marked `nonbinding` in views.txt (it is still compared); that mark has to
/// be true, so a view that now passes the guard must lose it.
#[test]
fn every_golden_can_fail() {
    let blank: Vec<u8> = [0, 0, 0, 255].repeat((SIDE * SIDE) as usize);
    let mut wrong = Vec::new();
    for v in views() {
        let golden = read_png(&golden_dir().join(format!("{}-{}.png", v.fixture, v.name)));
        let (vs_blank, vs_flip) = (
            mismatch(&golden, &blank),
            mismatch(&golden, &flipped(&golden)),
        );
        eprintln!(
            "{}-{}: blank {vs_blank:.3} %, flip {vs_flip:.3} % (limit {}, {})",
            v.fixture,
            v.name,
            v.limit(),
            if v.binding { "binding" } else { "nonbinding" }
        );
        let sensitive = vs_blank > v.limit() && vs_flip > v.limit();
        if sensitive != v.binding {
            wrong.push(format!(
                "{}-{} is {} but marked {}",
                v.fixture,
                v.name,
                if sensitive {
                    "sensitive"
                } else {
                    "insensitive"
                },
                if v.binding { "binding" } else { "nonbinding" }
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// What the queries behind a view returned, summed over the view's tiles, as the scene builder
/// counted it: the viewer's own queries (`still_scenes`), not a copy of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Items {
    polygons: u64,
    cell_boxes: u64,
    densities: u64,
    coverage_grids: u64,
}

fn items(layout: &Layout, view: &View) -> Items {
    let scenes = still_scenes(&layout.source, &layout.shape(&view.top), &view.camera())
        .expect("the scenes of a view");
    let mut n = Items::default();
    for s in &scenes {
        n.polygons += s.stats.polygons;
        n.cell_boxes += s.stats.cell_boxes;
        n.densities += s.stats.densities;
        n.coverage_grids += s.stats.coverage_grids;
    }
    n
}

/// Whether the query returned items of the kind `needs` names.
fn has(n: &Items, kind: &str) -> bool {
    match kind {
        "polygons" => n.polygons > 0,
        "cell_boxes" => n.cell_boxes > 0,
        "densities" => n.densities > 0,
        "coverage_grids" => n.coverage_grids > 0,
        other => panic!("unknown item kind {other:?} in views.txt"),
    }
}

/// The share of `[lo, hi]` (dbu) that 4 dbu stripes cover: those starting at multiples of 8
/// (`first` true: `[8m, 8m + 4)`) or those starting 4 on.
fn stripe_share(lo: f64, hi: f64, first: bool) -> f64 {
    let mut covered = 0.0;
    let mut at = lo;
    while at < hi {
        let cell = (at / 4.0).floor();
        let end = ((cell + 1.0) * 4.0).min(hi);
        if (cell as i64).rem_euclid(2) == i64::from(!first) {
            covered += end - at;
        }
        at = end;
    }
    covered / (hi - lo)
}

/// The picture does not depend on where the camera sits against the tile's pixel grid. The
/// `PAIR` array of `summary_blocks` is layers 2 and 3 in a checkerboard of 4 dbu squares, so at
/// 4 dbu a pixel every pixel holds a known share of each (the product of the shares along x and
/// along y). The camera is moved by fractions of a pixel, in x and y, across tile boundaries, and
/// every pixel in the middle of the array must be the blend those shares give, the way `rectilis
/// render` draws it from the exact area.
#[test]
fn coverage_is_independent_of_camera_phase() {
    let Some(g) = common::gpu() else { return };
    let layout = Layout::new("summary_blocks");
    let styles = LayerStyles::new(layout.source.layers().len());
    let shape = layout.shape("TOP");
    let layers = layout.source.layers();
    let slot = |layer: u64| layers.iter().position(|k| k.layer == layer).unwrap();
    let (green, blue) = (DEFAULT_PALETTE[slot(2)], DEFAULT_PALETTE[slot(3)]);
    let scale = 4.0;
    let half = f64::from(SIDE) / 2.0 * scale;
    let mut worst = 0u8;
    for step in 0..16 {
        let (px, py) = (f64::from(step) / 16.0, f64::from((step * 5) % 16) / 16.0);
        let (cx, cy) = (6144.0 + px * scale, 2048.0 + py * scale);
        let cam = Camera::new(
            (
                (cx * 65_536.0).round() as i128,
                (cy * 65_536.0).round() as i128,
            ),
            scale,
            [SIDE, SIDE],
        );
        let still = render_still_with(
            &g.device,
            &g.queue,
            &g.sink,
            &layout.source,
            &shape,
            &cam,
            &styles,
            [0, 0, 0],
        )
        .expect("a still");
        for row in 8..SIDE as usize - 8 {
            let (yhi, ylo) = (
                cy + half - row as f64 * scale,
                cy + half - (row + 1) as f64 * scale,
            );
            for col in 8..SIDE as usize - 8 {
                let (xlo, xhi) = (
                    cx - half + col as f64 * scale,
                    cx - half + (col + 1) as f64 * scale,
                );
                let (fx, fy) = (stripe_share(xlo, xhi, true), stripe_share(ylo, yhi, true));
                let a2 = FILL_ALPHA * (fx * fy + (1.0 - fx) * (1.0 - fy)) as f32;
                let a3 = FILL_ALPHA * (fx * (1.0 - fy) + (1.0 - fx) * fy) as f32;
                let got = &still[(row * SIDE as usize + col) * 4..][..3];
                for c in 0..3 {
                    let after_green = f32::from(green[c]) * a2;
                    let want = after_green * (1.0 - a3) + f32::from(blue[c]) * a3;
                    worst = worst.max((f32::from(got[c]) - want).abs().round() as u8);
                }
            }
        }
        assert!(
            worst <= 3,
            "phase ({px}, {py}): a pixel differs from the exact blend by {worst}"
        );
    }
}
