// SPDX-License-Identifier: MIT OR Apache-2.0
//! Coarse windows on a large flat cell. A window a level in from the whole cell shows tile parts
//! a couple of pixels to a few dozen pixels across: too big to be summed whole, small enough to be
//! drawn from their stored coverage grids. Those grids reach the caller as grids, not as one
//! `Density` per covered cell, so the window costs about what the whole cell costs, and the picture
//! they make is the one the per-cell items made.
//!
//! The picture is modelled here as `rectilis render` and the viewer fold summaries: every `Density`
//! and every grid cell adds its share of each pixel it covers, times how full it is, to its layer's
//! coverage. A layer's coverage, capped at one, shows at 60 % of full strength, so a pixel
//! mismatches (as in the viewer's golden test) when a layer's value there moves by more than 48 of
//! 255. `tests/data/coarse_flat_before.bin` is that picture from before the grids were delivered
//! whole (written with `RECTILIS_BLESS=1`).
use std::fs;
use std::path::PathBuf;

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{Control, LayerKey};
use rectilis_index::query::{CoverageGrid, Density, Query, QueryEvent, QueryOptions, QueryStats};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, OasisLibrary, Rectangle, Validation, WriteOptions, write_oasis,
};

/// Pixels across the modelled picture.
const SIDE: usize = 32;
/// Layers of the fixture (1 and 2).
const LAYERS: usize = 2;
/// A layer's value in a pixel that moves by more than this (of 255) mismatches.
const CHANNEL_TOLERANCE: u8 = 48;
/// The share of mismatched pixels allowed, in per cent: the golden test's limit for a content view.
const LIMIT: f64 = 1.0;
/// How strongly a fully covered pixel shows a layer.
const ALPHA: f64 = 0.6;

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
}

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

/// One flat cell, `TOP`: 120 x 120 sites at a pitch of 100. Each site has a square of 20 to 80
/// units on layer 1, its size changing in bands; layer 2 has an 80 x 80 square at the sites of a
/// checkerboard of 8 x 8 site blocks, so the picture has structure a blank or flipped one would not
/// match.
fn fixture() -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..120i64 {
        for j in 0..120i64 {
            let s = (20 + 15 * ((i / 4 + j / 6) % 5)) as u64;
            els.push(rectangle(1, 100 * i, 100 * j, s, s));
            if (i / 8 + j / 8) % 2 == 0 {
                els.push(rectangle(2, 100 * i + 10, 100 * j + 10, 80, 80));
            }
        }
    }
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements: els,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    bytes
}

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

/// The fixture indexed with every cell tiled into parts of about 64 shapes, so the cell has stored
/// coverage grids at several tile levels.
fn built() -> Built {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("flat.oas");
    fs::write(&src, fixture()).unwrap();
    let opts = IndexOptions {
        tile_all: true,
        leaf_target_shapes: 64,
        ..IndexOptions::default()
    };
    let (idx, _) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

#[derive(Default)]
struct Out {
    dens: Vec<Density>,
    grids: Vec<CoverageGrid>,
    shapes: Vec<(LayerKey, Rect)>,
}

/// A view of `region` at `SIDE` pixels, as a viewer tile asks for it.
fn view(idx: &Index, region: Rect) -> (Out, QueryStats) {
    let top = idx.cell_by_name("TOP").unwrap();
    let q = Query {
        region: Some(region),
        min_feature: (region.max_side() / SIDE as u64).max(1),
        texts: false,
        ..Query::flat(top)
    };
    let mut out = Out::default();
    let stats = idx
        .query(&q, &QueryOptions::with_lod(), &mut |e| {
            match e {
                QueryEvent::Densities(d) => out.dens.extend(d),
                QueryEvent::Coverage(g) => out.grids.extend(g),
                QueryEvent::Shapes(b) => {
                    for w in b.starts.windows(2) {
                        let pts = &b.points[w[0] as usize..w[1] as usize];
                        out.shapes
                            .push((b.key, Rect::bounding(pts.iter().copied()).unwrap()));
                    }
                }
                _ => {}
            }
            Control::Continue
        })
        .unwrap();
    (out, stats)
}

/// The die as a square of its longer side, from its lower left corner.
fn whole(idx: &Index) -> Rect {
    let top = idx.cell_by_name("TOP").unwrap();
    let die = idx.cell(top).unwrap().bbox.unwrap();
    let side = die.max_side() as i64;
    rect(die.min.x, die.min.y, die.min.x + side, die.min.y + side)
}

/// A window one level in: half the whole window's side, centred on it.
fn one_in(idx: &Index) -> Rect {
    let w = whole(idx);
    let side = w.max_side() as i64;
    let (x, y) = (w.min.x + side / 4, w.min.y + side / 4);
    rect(x, y, x + side / 2, y + side / 2)
}

/// Adds `weight` times the share of each pixel `r` covers to `plane`, `region` spread over
/// `SIDE` x `SIDE` pixels (y up, as `render` lays it out).
fn splat(plane: &mut [f64], region: &Rect, r: &Rect, weight: f64) {
    let px = region.max_side() as f64 / SIDE as f64;
    let to = |v: i64, lo: i64| (v - lo) as f64 / px;
    let (x0, x1) = (to(r.min.x, region.min.x), to(r.max.x, region.min.x));
    let (y0, y1) = (to(r.min.y, region.min.y), to(r.max.y, region.min.y));
    let span = |lo: f64, hi: f64| {
        let first = lo.max(0.0).floor() as usize;
        let last = (hi.min(SIDE as f64).ceil().max(0.0) as usize).min(SIDE);
        (first..last).map(move |p| (p, (hi.min(p as f64 + 1.0) - lo.max(p as f64)).max(0.0)))
    };
    for (py, sy) in span(y0, y1) {
        for (pxl, sx) in span(x0, x1) {
            plane[py * SIDE + pxl] += sx * sy * weight;
        }
    }
}

/// The modelled picture of a view: a byte per layer per pixel, the layer's strength there.
fn picture(region: &Rect, out: &Out) -> Vec<u8> {
    let mut planes = vec![vec![0f64; SIDE * SIDE]; LAYERS];
    let plane_of = |key: LayerKey| (key.layer as usize).checked_sub(1).filter(|&k| k < LAYERS);
    for d in &out.dens {
        let Some(k) = plane_of(d.key) else { continue };
        let cover = (d.area as f64 / d.bbox.area().max(1) as f64).min(1.0);
        splat(&mut planes[k], region, &d.bbox, cover);
    }
    for g in &out.grids {
        let n = g.side as usize;
        for (k, layer) in g.layers.iter().enumerate() {
            let Some(p) = layer.key.and_then(plane_of) else {
                continue;
            };
            let top = f64::from(layer.top.max(1));
            for oy in 0..n {
                for ox in 0..n {
                    let v = g.value(k, ox, oy);
                    if v > 0 {
                        splat(
                            &mut planes[p],
                            region,
                            &g.cell_rect(ox, oy),
                            f64::from(v) / top,
                        );
                    }
                }
            }
        }
    }
    for (key, r) in &out.shapes {
        if let Some(k) = plane_of(*key) {
            splat(&mut planes[k], region, r, 1.0);
        }
    }
    planes
        .iter()
        .flatten()
        .map(|&c| (255.0 * ALPHA * c.min(1.0)).round() as u8)
        .collect()
}

/// Per cent of pixels where some layer's strength differs by more than the tolerance.
fn mismatch(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let bad = (0..SIDE * SIDE)
        .filter(|&p| {
            (0..LAYERS).any(|k| {
                a[k * SIDE * SIDE + p].abs_diff(b[k * SIDE * SIDE + p]) > CHANNEL_TOLERANCE
            })
        })
        .count();
    100.0 * bad as f64 / (SIDE * SIDE) as f64
}

/// `pic` upside down.
fn flipped(pic: &[u8]) -> Vec<u8> {
    pic.chunks(SIDE)
        .collect::<Vec<_>>()
        .chunks(SIDE)
        .flat_map(|plane| plane.iter().rev().flat_map(|row| row.iter().copied()))
        .collect()
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/coarse_flat_before.bin")
}

#[test]
fn coarse_flat_window_uses_stored_coverage() {
    let b = built();
    let (_, at0) = view(&b.idx, whole(&b.idx));
    let (_, at1) = view(&b.idx, one_in(&b.idx));
    // The window a level in is drawn from stored coverage grids, not from the parts' shapes.
    assert!(at1.tiles_from_coverage > 0, "{at1:?}");
    // Each part drawn from its stored grid arrives as one grid.
    assert!(at1.coverage_grids >= at1.tiles_from_coverage, "{at1:?}");
    // Not one `Density` for each covered cell of a grid: no more items than the whole cell.
    assert!(
        at1.densities <= at0.densities,
        "a level in: {} densities; the whole cell: {}\n{at0:?}\n{at1:?}",
        at1.densities,
        at0.densities
    );
}

#[test]
fn coarse_flat_render_matches_before() {
    let b = built();
    let region = one_in(&b.idx);
    let (out, stats) = view(&b.idx, region);
    assert!(stats.tiles_from_coverage > 0, "{stats:?}");
    let now = picture(&region, &out);
    let path = golden_path();
    if std::env::var_os("RECTILIS_BLESS").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &now).unwrap();
    }
    let before = fs::read(&path).expect("the golden picture (write it with RECTILIS_BLESS=1)");
    // The comparison has to be able to fail.
    let blank = vec![0u8; before.len()];
    assert!(
        mismatch(&before, &blank) > LIMIT,
        "the golden is nearly blank"
    );
    assert!(
        mismatch(&before, &flipped(&before)) > LIMIT,
        "the golden matches its own flip"
    );
    let share = mismatch(&before, &now);
    let worst = before
        .iter()
        .zip(&now)
        .map(|(a, c)| a.abs_diff(*c))
        .max()
        .unwrap_or(0);
    assert!(
        share <= LIMIT,
        "{share:.3} % of pixels differ by over {CHANNEL_TOLERANCE} (limit {LIMIT} %), worst {worst}"
    );
}
