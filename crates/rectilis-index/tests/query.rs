// SPDX-License-Identifier: MIT OR Apache-2.0
//! The query API against the flattener: flat results equal `flatten` (whole, by region, by layer),
//! level of detail conserves what it summarises, huge repetitions in small windows stay cheap, and
//! a corrupt hierarchy is an error rather than a stack overflow.
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rectilis_fixtures::{
    Exactness, cases, library_bytes, oasis_cases, oasis_raw_cases, random_library, random_top,
};
use rectilis_gds::{
    Boundary, Element as GdsElement, FlatLayout, FlattenOptions, Library, Sref, Strans, Structure,
    flatten,
};
use rectilis_geom::{Point, Polygon, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::format::{
    CellRecord, Header, InstanceBlockRecord, SECTION_CHECK_CRC, SectionEntry, section,
};
use rectilis_index::iblocks::BlockEncoder;
use rectilis_index::model::{
    CellContent, CellId, Control, Instance, InstanceRef, LayerKey, Rep, rep_bbox,
};
use rectilis_index::query::{
    CellBox, CellItem, Density, InstanceHit, LayerFilter, Query, QueryEvent, QueryOptions,
    QueryStats, ResultForm, grid_index_range, offsets_in, tile_peak, tile_peak_reset,
};
use rectilis_index::source::{CellName, Source, SourceEvent};
use rectilis_index::{Index, IndexError, open_or_build};
use rectilis_oasis::{
    Cell, ConvertOptions, Element, NameMode, NameRef, OasisLibrary, ReadOptions, Rectangle,
    Repetition, Validation, WriteOptions, parse_oasis, to_gds_library, write_oasis,
};
use zerocopy::{FromBytes, IntoBytes};

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

struct Built {
    dir: tempfile::TempDir,
    idx: Index,
}

fn build_bytes(bytes: &[u8], tile_all: bool) -> Built {
    let dir = scratch();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let opts = IndexOptions {
        tile_all,
        ..IndexOptions::default()
    };
    let (idx, _) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    Built { dir, idx }
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: pt(x0, y0),
        max: pt(x1, y1),
    }
}

// ---------------------------------------------------------------------------------------
// Collecting a query.
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Out {
    shapes: BTreeMap<LayerKey, Vec<Vec<Point>>>,
    texts: Vec<(LayerKey, String, Point)>,
    boxes: Vec<CellBox>,
    dens: Vec<Density>,
    hits: Vec<InstanceHit>,
    rounded: Vec<rectilis_index::query::Rounded>,
    events: usize,
}

fn run(idx: &Index, q: &Query, opts: &QueryOptions) -> (Out, QueryStats) {
    let mut out = Out::default();
    let stats = idx
        .query(q, opts, &mut |e: QueryEvent| {
            out.events += 1;
            match e {
                QueryEvent::Shapes(b) => {
                    assert_eq!(b.starts.first(), Some(&0));
                    assert_eq!(b.starts.last().copied(), Some(b.points.len() as u32));
                    for w in b.starts.windows(2) {
                        out.shapes
                            .entry(b.key)
                            .or_default()
                            .push(b.points[w[0] as usize..w[1] as usize].to_vec());
                    }
                }
                QueryEvent::Texts(t) => {
                    out.texts
                        .extend(t.into_iter().map(|h| (h.key, h.string, h.at)));
                }
                QueryEvent::CellBoxes(b) => out.boxes.extend(b),
                QueryEvent::Densities(d) => out.dens.extend(d),
                QueryEvent::Instances(i) => out.hits.extend(i),
                QueryEvent::Rounded(r) => out.rounded.extend(r),
                // Only a query with the level of detail on sends grids.
                QueryEvent::Coverage(_) => {}
                QueryEvent::Repeated(_) => panic!("repetitions are kept only when asked"),
            }
            Control::Continue
        })
        .unwrap();
    (out, stats)
}

fn run_default(idx: &Index, q: &Query) -> (Out, QueryStats) {
    run(idx, q, &QueryOptions::default())
}

// ---------------------------------------------------------------------------------------
// Comparison with the flattener.
// ---------------------------------------------------------------------------------------

fn twice_area_is_negative(v: &[(i64, i64)]) -> bool {
    let n = v.len();
    let mut sum = 0i128;
    for i in 0..n {
        let (a, b) = (v[i], v[(i + 1) % n]);
        sum += i128::from(a.0) * i128::from(b.1) - i128::from(b.0) * i128::from(a.1);
    }
    sum < 0
}

/// A polygon in a form independent of its start vertex, winding and a repeated closing vertex.
fn canonical(points: &[Point]) -> Vec<(i64, i64)> {
    let mut v: Vec<(i64, i64)> = points.iter().map(|p| (p.x, p.y)).collect();
    if v.len() > 1 && v.first() == v.last() {
        v.pop();
    }
    if twice_area_is_negative(&v) {
        v.reverse();
    }
    if let Some(start) = (0..v.len()).min_by_key(|&i| v[i]) {
        v.rotate_left(start);
    }
    v
}

type Canon = BTreeMap<LayerKey, Vec<Vec<(i64, i64)>>>;

fn key_of(k: (u16, u16)) -> LayerKey {
    LayerKey {
        layer: u64::from(k.0),
        datatype: u64::from(k.1),
    }
}

fn canon_of<'a>(polys: impl Iterator<Item = (LayerKey, &'a [Point])>) -> Canon {
    let mut c = Canon::new();
    for (k, p) in polys {
        c.entry(k).or_default().push(canonical(p));
    }
    for v in c.values_mut() {
        v.sort();
    }
    c
}

fn flat_canon(flat: &FlatLayout, keep: &dyn Fn(LayerKey, &Polygon) -> bool) -> Canon {
    canon_of(flat.shapes.iter().flat_map(|(&k, polys)| {
        let k = key_of(k);
        polys
            .iter()
            .filter(move |p| keep(k, p))
            .map(move |p| (k, p.points.as_slice()))
    }))
}

fn out_canon(out: &Out) -> Canon {
    canon_of(
        out.shapes
            .iter()
            .flat_map(|(&k, polys)| polys.iter().map(move |p| (k, p.as_slice()))),
    )
}

type TextTuple = (u64, u64, String, i64, i64);

fn flat_texts(flat: &FlatLayout, keep: &dyn Fn(LayerKey, Point) -> bool) -> Vec<TextTuple> {
    let mut v: Vec<TextTuple> = flat
        .texts
        .iter()
        .filter(|t| keep(key_of((t.layer, t.texttype)), t.origin))
        .map(|t| {
            (
                u64::from(t.layer),
                u64::from(t.texttype),
                t.string.clone(),
                t.origin.x,
                t.origin.y,
            )
        })
        .collect();
    v.sort();
    v
}

fn out_texts(out: &Out) -> Vec<TextTuple> {
    let mut v: Vec<TextTuple> = out
        .texts
        .iter()
        .map(|(k, s, at)| (k.layer, k.datatype, s.clone(), at.x, at.y))
        .collect();
    v.sort();
    v
}

fn bbox_of(polys: &[Vec<(i64, i64)>]) -> Option<Rect> {
    Rect::bounding(polys.iter().flatten().map(|&(x, y)| pt(x, y)))
}

fn poly_of(v: &[(i64, i64)]) -> Polygon {
    Polygon {
        points: v.iter().map(|&(x, y)| pt(x, y)).collect(),
    }
}

/// The Approx rule: per layer the same polygon count, areas within twice the perimeter, bounding
/// boxes within two database units.
fn same_approx(label: &str, got: &Canon, want: &Canon) {
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>(),
        "{label}: layers"
    );
    for (k, w) in want {
        let g = &got[k];
        assert_eq!(g.len(), w.len(), "{label} {k:?}: polygon count");
        let area =
            |v: &[Vec<(i64, i64)>]| -> i128 { v.iter().map(|p| poly_of(p).area2().abs()).sum() };
        let perimeter: u128 = w.iter().map(|p| poly_of(p).perimeter2()).sum();
        let diff = (area(g) - area(w)).unsigned_abs();
        assert!(
            diff <= 2 * perimeter,
            "{label} {k:?}: area {} vs {}",
            area(g),
            area(w)
        );
        let (gb, wb) = (bbox_of(g), bbox_of(w));
        match (gb, wb) {
            (Some(a), Some(b)) => assert!(
                a.min.x.abs_diff(b.min.x) <= 2
                    && a.min.y.abs_diff(b.min.y) <= 2
                    && a.max.x.abs_diff(b.max.x) <= 2
                    && a.max.y.abs_diff(b.max.y) <= 2,
                "{label} {k:?}: {a:?} vs {b:?}"
            ),
            (a, b) => assert_eq!(a, b, "{label} {k:?}"),
        }
    }
}

fn compare(
    label: &str,
    out: &Out,
    flat: &FlatLayout,
    exactness: Exactness,
    keep_layer: &dyn Fn(LayerKey) -> bool,
) {
    let want = flat_canon(flat, &|k, _| keep_layer(k));
    let got = out_canon(out);
    match exactness {
        Exactness::Exact => assert_eq!(got, want, "{label}"),
        Exactness::Approx => same_approx(label, &got, &want),
    }
    assert_eq!(
        out_texts(out),
        flat_texts(flat, &|k, _| keep_layer(k)),
        "{label}: texts"
    );
}

struct Fx {
    label: String,
    bytes: Vec<u8>,
    lib: Library,
    top: String,
    exactness: Exactness,
    /// Whether the source is GDSII with plain string names, which the content test relies on.
    plain_names: bool,
}

fn write_options(names: NameMode, strict: bool, cblocks: bool) -> WriteOptions {
    WriteOptions {
        names,
        strict,
        cblocks,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    }
}

fn fixtures() -> Vec<Fx> {
    let mut out = Vec::new();
    for case in cases() {
        if matches!(case.name, "duplicate_structure_names" | "strans_abs_flags") {
            continue;
        }
        out.push(Fx {
            label: case.name.to_string(),
            bytes: library_bytes(&case.library).unwrap(),
            lib: case.library,
            top: case.top,
            exactness: case.exactness,
            plain_names: true,
        });
    }
    for seed in 0..20 {
        let lib = random_library(seed);
        let top = random_top(&lib);
        out.push(Fx {
            label: format!("random_{seed}"),
            bytes: library_bytes(&lib).unwrap(),
            lib,
            top,
            exactness: Exactness::Exact,
            plain_names: true,
        });
    }
    let modes = [
        (NameMode::Inline, false, false),
        (NameMode::ImplicitNumbers, false, true),
        (NameMode::ExplicitNumbers, true, false),
        (NameMode::ExplicitNumbers, true, true),
    ];
    for case in oasis_cases() {
        for (names, strict, cblocks) in modes {
            let mut bytes = Vec::new();
            if write_oasis(
                &case.library,
                &write_options(names, strict, cblocks),
                &mut bytes,
            )
            .is_err()
            {
                continue;
            }
            let parsed = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
            let lib = to_gds_library(&parsed, &ConvertOptions::default()).unwrap();
            out.push(Fx {
                label: format!("{} {names:?} strict={strict} cblocks={cblocks}", case.name),
                bytes,
                lib,
                top: case.top.clone(),
                exactness: case.exactness,
                plain_names: names == NameMode::Inline && !strict,
            });
        }
    }
    for case in oasis_raw_cases() {
        let parsed = parse_oasis(&case.bytes, &ReadOptions::default()).unwrap();
        let lib = to_gds_library(&parsed, &ConvertOptions::default()).unwrap();
        out.push(Fx {
            label: case.name.to_string(),
            bytes: case.bytes,
            lib,
            top: case.top,
            exactness: case.exactness,
            plain_names: false,
        });
    }
    out
}

/// The flattening of `fx`, or `None` when the flattener refuses it (a ghost child, say).
fn flat_of(fx: &Fx) -> Option<FlatLayout> {
    flatten(&fx.lib, &fx.top, &FlattenOptions::default()).ok()
}

fn top_id(idx: &Index, fx: &Fx) -> CellId {
    idx.cell_by_name(&fx.top)
        .unwrap_or_else(|| panic!("{}: no cell {}", fx.label, fx.top))
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

fn seed_of(label: &str) -> u64 {
    label.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x1000_0000_01B3)
    }) | 1
}

fn flat_bbox(flat: &FlatLayout) -> Rect {
    let points = flat
        .shapes
        .values()
        .flatten()
        .flat_map(|p| p.points.iter().copied())
        .chain(flat.texts.iter().map(|t| t.origin));
    Rect::bounding(points).unwrap_or_else(|| rect(0, 0, 100, 100))
}

fn random_box(rng: &mut Rng, within: &Rect) -> Rect {
    let w = (within.max.x - within.min.x).max(1);
    let h = (within.max.y - within.min.y).max(1);
    let x0 = rng.range(within.min.x - w / 8, within.max.x);
    let y0 = rng.range(within.min.y - h / 8, within.max.y);
    let bw = rng.range(0, w);
    let bh = rng.range(0, h);
    rect(x0, y0, x0 + bw, y0 + bh)
}

fn poly_bbox(p: &Polygon) -> Option<Rect> {
    p.bbox()
}

// ---------------------------------------------------------------------------------------
// Flat results against the flattener.
// ---------------------------------------------------------------------------------------

#[test]
fn flat_everything_equals_flatten() {
    let mut checked = 0;
    for fx in fixtures() {
        let Some(flat) = flat_of(&fx) else { continue };
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            let label = format!("{} tile_all={tile_all}", fx.label);
            let (out, stats) = run_default(&b.idx, &Query::flat(top_id(&b.idx, &fx)));
            compare(&label, &out, &flat, fx.exactness, &|_| true);
            assert!(out.boxes.is_empty() && out.dens.is_empty(), "{label}");
            assert!(!stats.stopped, "{label}");
            assert_eq!(
                stats.shapes,
                flat.shapes.values().map(|v| v.len() as u64).sum::<u64>(),
                "{label}"
            );
            assert_eq!(stats.texts, flat.texts.len() as u64, "{label}");
        }
        checked += 1;
    }
    assert!(checked > 100, "only {checked} fixtures ran");
}

#[test]
fn region_query_equals_filtered_flatten() {
    let mut checked = 0;
    for fx in fixtures() {
        let Some(flat) = flat_of(&fx) else { continue };
        let within = flat_bbox(&flat);
        let mut rng = Rng(seed_of(&fx.label));
        let mut boxes: Vec<Rect> = (0..20).map(|_| random_box(&mut rng, &within)).collect();
        let far = within.max.x.saturating_add(1_000_000);
        for i in 0..5 {
            boxes.push(rect(far + i * 10, far, far + i * 10 + 50, far + 50));
        }
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            let top = top_id(&b.idx, &fx);
            for (n, bx) in boxes.iter().enumerate() {
                let label = format!("{} tile_all={tile_all} box {n} {bx:?}", fx.label);
                let q = Query {
                    region: Some(*bx),
                    ..Query::flat(top)
                };
                let (out, _) = run_default(&b.idx, &q);
                let meets = |p: &Polygon, grow: i64| {
                    poly_bbox(p).is_some_and(|pb| {
                        let g = rect(
                            bx.min.x - grow,
                            bx.min.y - grow,
                            bx.max.x + grow,
                            bx.max.y + grow,
                        );
                        pb.intersects(&g)
                    })
                };
                match fx.exactness {
                    Exactness::Exact => {
                        let want = flat_canon(&flat, &|_, p| meets(p, 0));
                        assert_eq!(out_canon(&out), want, "{label}");
                        assert_eq!(
                            out_texts(&out),
                            flat_texts(&flat, &|_, at| bx.contains(at)),
                            "{label}: texts"
                        );
                    }
                    Exactness::Approx => {
                        // Rounding may move a polygon across the edge by a unit or two.
                        let lo = flat_canon(&flat, &|_, p| meets(p, -2));
                        let hi = flat_canon(&flat, &|_, p| meets(p, 2));
                        let got = out_canon(&out);
                        for (k, g) in &got {
                            let hi_n = hi.get(k).map_or(0, Vec::len);
                            let lo_n = lo.get(k).map_or(0, Vec::len);
                            assert!(
                                lo_n <= g.len() && g.len() <= hi_n,
                                "{label} {k:?}: {} not in {lo_n}..={hi_n}",
                                g.len()
                            );
                        }
                        for (k, l) in &lo {
                            assert!(got.contains_key(k) || l.is_empty(), "{label} {k:?}");
                        }
                    }
                }
            }
        }
        checked += 1;
    }
    assert!(checked > 100, "only {checked} fixtures ran");
}

#[test]
fn layer_filter() {
    let only = LayerKey {
        layer: 1,
        datatype: 0,
    };
    let mut seen_text = false;
    for fx in fixtures() {
        let Some(flat) = flat_of(&fx) else { continue };
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            let q = Query {
                layers: LayerFilter::Only(vec![only]),
                ..Query::flat(top_id(&b.idx, &fx))
            };
            let (out, _) = run_default(&b.idx, &q);
            let label = format!("{} tile_all={tile_all}", fx.label);
            assert!(out.shapes.keys().all(|&k| k == only), "{label}");
            assert!(out.texts.iter().all(|t| t.0 == only), "{label}");
            seen_text |= !out.texts.is_empty();
            compare(&label, &out, &flat, fx.exactness, &|k| k == only);
        }
    }
    assert!(seen_text, "no fixture has a text on (1, 0)");
}

// ---------------------------------------------------------------------------------------
// Depth and level of detail.
// ---------------------------------------------------------------------------------------

#[test]
fn depth_zero_emits_cell_boxes() {
    let mut with_instances = 0;
    for fx in fixtures() {
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            let idx = &b.idx;
            let top = top_id(idx, &fx);
            let q = Query {
                depth: 0,
                ..Query::flat(top)
            };
            let (out, stats) = run_default(idx, &q);
            let label = format!("{} tile_all={tile_all}", fx.label);
            let own: u64 = idx
                .layer_counts(top)
                .unwrap()
                .iter()
                .filter(|l| !l.text)
                .map(|l| l.expanded)
                .sum();
            let shapes: u64 = out.shapes.values().map(|v| v.len() as u64).sum();
            assert_eq!(shapes, own, "{label}: own shapes");
            assert_eq!(stats.shapes, own, "{label}");
            assert!(out.dens.is_empty(), "{label}");
            let mut want = 0u64;
            idx.instances(top, &mut |i| {
                if !idx.cell(i.child).unwrap().ghost {
                    want += i.rep.as_ref().map_or(1, Rep::count);
                }
                Control::Continue
            })
            .unwrap();
            let got: u64 = out.boxes.iter().map(|b| b.count).sum();
            assert_eq!(got, want, "{label}: cell box counts");
            assert_eq!(stats.cell_boxes, out.boxes.len() as u64, "{label}");
            with_instances += usize::from(want > 0);
        }
    }
    assert!(with_instances > 20);
}

/// The polygons the flattener makes from one cell.
fn flat_count(fx: &Fx, cell: &str) -> Option<u64> {
    let flat = flatten(&fx.lib, cell, &FlattenOptions::default()).ok()?;
    Some(flat.shapes.values().map(|v| v.len() as u64).sum())
}

#[test]
fn lod_conserves_shape_count() {
    let mut lossy = 0;
    for fx in fixtures() {
        let Some(top_count) = flat_count(&fx, &fx.top) else {
            continue;
        };
        let mut per_cell: HashMap<String, u64> = HashMap::new();
        for s in &fx.lib.structures {
            if let Some(n) = flat_count(&fx, &s.name) {
                per_cell.insert(s.name.clone(), n);
            }
        }
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            let idx = &b.idx;
            for min_feature in [1u64, 10, 100, 1_000, 10_000] {
                let q = Query {
                    min_feature,
                    ..Query::flat(top_id(idx, &fx))
                };
                let (out, stats) = run_default(idx, &q);
                let label = format!("{} tile_all={tile_all} min_feature={min_feature}", fx.label);
                let shapes: u64 = out.shapes.values().map(|v| v.len() as u64).sum();
                let dens: u64 = out.dens.iter().map(|d| d.count).sum();
                let boxed: u64 = out
                    .boxes
                    .iter()
                    .map(|b| {
                        let name = idx.cell(b.cell).unwrap().name;
                        b.count * per_cell.get(name).copied().unwrap_or(0)
                    })
                    .sum();
                assert_eq!(shapes + dens + boxed, top_count, "{label}");
                assert_eq!(stats.shapes, shapes, "{label}");
                for polys in out.shapes.values() {
                    for p in polys {
                        let bb = Rect::bounding(p.iter().copied()).unwrap();
                        assert!(bb.max_side() >= min_feature, "{label}: {bb:?}");
                    }
                }
                lossy += usize::from(dens + boxed > 0);
            }
        }
    }
    assert!(lossy > 20, "level of detail never summarised anything");
}

// ---------------------------------------------------------------------------------------
// Caravel.
// ---------------------------------------------------------------------------------------

fn caravel() -> Option<PathBuf> {
    let p = rectilis_fixtures::external_dir::external_fixtures_dir()
        .join("caravel_user_project/gds/user_proj_example.gds");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipping: Caravel is not in the external fixtures directory");
        None
    }
}

fn build_external(src: &Path, tile_all: bool) -> (tempfile::TempDir, Index) {
    let dir = scratch();
    let out = dir.path().join("x.rctidx");
    let opts = IndexOptions {
        tile_all,
        ..IndexOptions::default()
    };
    let (idx, _) = open_or_build(src, Some(&out), &opts, &mut |_| {}).unwrap();
    (dir, idx)
}

#[test]
fn tiled_cell_matches_source_decode() {
    let Some(src) = caravel() else { return };
    let (_d1, plain) = build_external(&src, false);
    let (_d2, tiled) = build_external(&src, true);
    let top_p = plain.top_cells()[0];
    let top_t = tiled.top_cells()[0];
    assert_eq!(
        plain.cell(top_p).unwrap().name,
        tiled.cell(top_t).unwrap().name
    );
    let within = plain.cell(top_p).unwrap().bbox.unwrap();
    let mut rng = Rng(0xCAFE_F00D);
    for n in 0..10 {
        let bx = if n == 0 {
            within
        } else {
            // Windows from a few hundred database units up to a good part of the die.
            let w = ((within.max.x - within.min.x) / 4).max(1);
            let h = ((within.max.y - within.min.y) / 4).max(1);
            let x0 = rng.range(within.min.x, within.max.x - w);
            let y0 = rng.range(within.min.y, within.max.y - h);
            rect(x0, y0, x0 + rng.range(w / 50, w), y0 + rng.range(h / 50, h))
        };
        let a = run_default(
            &plain,
            &Query {
                region: Some(bx),
                ..Query::flat(top_p)
            },
        );
        let b = run_default(
            &tiled,
            &Query {
                region: Some(bx),
                ..Query::flat(top_t)
            },
        );
        assert_eq!(out_canon(&a.0), out_canon(&b.0), "box {n} {bx:?}");
        assert_eq!(out_texts(&a.0), out_texts(&b.0), "box {n}: texts");
        assert!(b.1.tiles_read > 0, "box {n}: nothing was read from a tile");
    }
}

#[test]
fn cell_content_stream_holds_one_tile() {
    let Some(src) = caravel() else { return };
    let (_d, idx) = build_external(&src, true);
    let big = idx
        .cells()
        .max_by_key(|&id| idx.cell(id).unwrap().shape_records)
        .unwrap();
    let info = idx.cell(big).unwrap();
    assert!(info.tiled && idx.tiles(big).unwrap().len() > 1);
    tile_peak_reset();
    let (mut shapes, mut texts, mut instances) = (0u64, 0u64, 0u64);
    idx.cell_content_stream(big, &mut |item| {
        match item {
            CellItem::Shape(_) => shapes += 1,
            CellItem::Text(_) => texts += 1,
            CellItem::Instance(_) => instances += 1,
        }
        Control::Continue
    })
    .unwrap();
    assert_eq!(shapes, info.shape_records);
    assert_eq!(texts, info.text_records);
    assert_eq!(instances, info.instance_count);
    assert_eq!(tile_peak(), 1);
}

// ---------------------------------------------------------------------------------------
// Decoding untiled cells once.
// ---------------------------------------------------------------------------------------

#[test]
fn untiled_cells_are_decoded_once_per_query() {
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let b = build_bytes(&library_bytes(&case.library).unwrap(), false);
    let top = b.idx.cell_by_name("TOP").unwrap();
    assert!(!b.idx.cell(top).unwrap().tiled);
    let (out, stats) = run_default(&b.idx, &Query::flat(top));
    // TOP holds no shapes or texts and is not decoded.
    assert_eq!(stats.source_cells_read, 1);
    assert_eq!(stats.cache_hits, 47);
    assert_eq!(stats.instances_visited, 48);
    assert_eq!(stats.tiles_read, 0);
    let unit = b.idx.cell_by_name("UNIT").unwrap();
    let per = b.idx.cell(unit).unwrap().shape_records;
    assert_eq!(
        out.shapes.values().map(|v| v.len() as u64).sum::<u64>(),
        48 * per
    );
    // A second query starts with an empty cache.
    let (_, again) = run_default(&b.idx, &Query::flat(top));
    assert_eq!(again.source_cells_read, 1);
}

#[test]
fn a_tiny_cache_decodes_again_but_still_agrees() {
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let b = build_bytes(&library_bytes(&case.library).unwrap(), false);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let (full, _) = run_default(&b.idx, &Query::flat(top));
    let opts = QueryOptions {
        cell_cache_bytes: 0,
        ..QueryOptions::default()
    };
    let (small, stats) = run(&b.idx, &Query::flat(top), &opts);
    assert_eq!(out_canon(&full), out_canon(&small));
    assert_eq!(stats.cache_hits, 0);
    assert_eq!(stats.source_cells_read, 48);
}

// ---------------------------------------------------------------------------------------
// Huge repetitions.
// ---------------------------------------------------------------------------------------

fn oasis_cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn oasis_library(cells: Vec<Cell>) -> OasisLibrary {
    OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    }
}

fn oasis_rect(x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: pt(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn oasis_place(name: &str, at: Point, repetition: Option<Repetition>) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition,
        properties: vec![],
    })
}

fn oasis_bytes(lib: &OasisLibrary, strict: bool) -> Vec<u8> {
    let names = if strict {
        NameMode::ExplicitNumbers
    } else {
        NameMode::Inline
    };
    let mut bytes = Vec::new();
    write_oasis(lib, &write_options(names, strict, false), &mut bytes).unwrap();
    bytes
}

fn huge_grid_index(col_step: Point, row_step: Point, strict: bool) -> Built {
    let grid = Repetition::Grid {
        cols: 1 << 40,
        rows: 1 << 40,
        col_step,
        row_step,
    };
    let lib = oasis_library(vec![
        oasis_cell("TOP", vec![oasis_place("R", pt(0, 0), Some(grid))]),
        oasis_cell("R", vec![oasis_rect(0, 0, 10, 10)]),
    ]);
    build_bytes(&oasis_bytes(&lib, strict), false)
}

fn corners(x: i64, y: i64, w: i64, h: i64) -> Vec<(i64, i64)> {
    canonical(&[pt(x, y), pt(x + w, y), pt(x + w, y + h), pt(x, y + h)])
}

#[test]
fn huge_grid_in_a_small_window_is_fast() {
    for strict in [false, true] {
        let b = huge_grid_index(pt(1_000, 0), pt(0, 1_000), strict);
        let top = b.idx.cell_by_name("TOP").unwrap();
        let window = rect(0, 0, 5_000, 5_000);
        let q = Query {
            region: Some(window),
            ..Query::flat(top)
        };
        let started = Instant::now();
        let (out, stats) = run_default(&b.idx, &q);
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(100), "{elapsed:?}");
        let polys = out.shapes.values().flatten().count();
        assert_eq!(polys, 36);
        assert_eq!(stats.shapes, 36);
        assert!(stats.instances_visited <= 36, "{}", stats.instances_visited);
        let mut want: Vec<_> = (0..6)
            .flat_map(|i| (0..6).map(move |j| corners(i * 1_000, j * 1_000, 10, 10)))
            .collect();
        want.sort();
        let mut got: Vec<_> = out
            .shapes
            .values()
            .flatten()
            .map(|p| canonical(p))
            .collect();
        got.sort();
        assert_eq!(got, want);

        // Below the level of detail the whole window is one box.
        let q = Query {
            region: Some(window),
            min_feature: 20,
            ..Query::flat(top)
        };
        let (out, stats) = run_default(&b.idx, &q);
        assert!(out.shapes.is_empty());
        assert_eq!(stats.shapes, 0);
        assert_eq!(out.boxes.len(), 1);
        assert_eq!(
            (out.boxes[0].bbox, out.boxes[0].count),
            (window, 36),
            "{:?}",
            out.boxes
        );
        assert_eq!(b.idx.cell(out.boxes[0].cell).unwrap().name, "R");

        // And with no window the count saturates.
        let q = Query {
            min_feature: 20,
            ..Query::flat(top)
        };
        let (out, _) = run_default(&b.idx, &q);
        assert_eq!(out.boxes.len(), 1);
        assert_eq!(out.boxes[0].count, u64::MAX);
    }
}

#[test]
fn skewed_huge_grid_in_a_small_window_is_bounded() {
    let (cs, rs) = (pt(1_000, 300), pt(200, 1_000));
    let b = huge_grid_index(cs, rs, true);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let window = rect(0, 0, 5_000, 5_000);
    let q = Query {
        region: Some(window),
        ..Query::flat(top)
    };
    let started = Instant::now();
    let (out, stats) = run_default(&b.idx, &q);
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(
        stats.instances_visited <= 100,
        "{}",
        stats.instances_visited
    );
    let mut want = Vec::new();
    for i in 0..50i64 {
        for j in 0..50i64 {
            let (x, y) = (i * cs.x + j * rs.x, i * cs.y + j * rs.y);
            if rect(x, y, x + 10, y + 10).intersects(&window) {
                want.push(corners(x, y, 10, 10));
            }
        }
    }
    want.sort();
    assert!(!want.is_empty());
    let mut got: Vec<_> = out
        .shapes
        .values()
        .flatten()
        .map(|p| canonical(p))
        .collect();
    got.sort();
    assert_eq!(got, want);

    // Below the level of detail the count is exact for each window, not the index rectangle.
    let brute = |w: &Rect| -> u64 {
        let mut n = 0;
        for i in 0..400i64 {
            for j in 0..400i64 {
                let (x, y) = (i * cs.x + j * rs.x, i * cs.y + j * rs.y);
                n += u64::from(rect(x, y, x + 10, y + 10).intersects(w));
            }
        }
        n
    };
    for w in [
        window,
        rect(100_000, 100_000, 100_500, 100_500),
        rect(0, 0, 50_000, 2_000),
        rect(1, 1, 4_999, 4_999),
    ] {
        let q = Query {
            region: Some(w),
            min_feature: 20,
            ..Query::flat(top)
        };
        let (out, _) = run_default(&b.idx, &q);
        assert_eq!(out.boxes.len(), 1, "{w:?}");
        assert_eq!(out.boxes[0].count, brute(&w), "{w:?}");
    }
    assert_eq!(brute(&window), want.len() as u64);
}

/// `TOP` holds a label on 9/0 and places `BLOCK` 20 x 20 times; `BLOCK` holds a label on 9/0 and
/// places `LEAF`, a plate on 1/0, 10 x 10 times: 400 blocks and 40,000 leaves.
fn labelled_blocks() -> Built {
    let grid = |n: u32, step: i64| Repetition::Grid {
        cols: u64::from(n),
        rows: u64::from(n),
        col_step: pt(step, 0),
        row_step: pt(0, step),
    };
    let label = |s: &str, at: Point| {
        Element::Text(rectilis_oasis::Text {
            string: NameRef::Name(s.into()),
            layer: 9,
            texttype: 0,
            at,
            repetition: None,
            properties: vec![],
        })
    };
    let lib = oasis_library(vec![
        oasis_cell(
            "TOP",
            vec![
                label("CHIP", pt(-500, -500)),
                oasis_place("BLOCK", pt(0, 0), Some(grid(20, 10_000))),
            ],
        ),
        oasis_cell(
            "BLOCK",
            vec![
                label("BLK", pt(50, 50)),
                oasis_place("LEAF", pt(0, 0), Some(grid(10, 100))),
            ],
        ),
        oasis_cell("LEAF", vec![oasis_rect(0, 0, 50, 50)]),
    ]);
    build_bytes(&oasis_bytes(&lib, true), false)
}

/// A query of a few layers walks only the cells that hold them and their ancestors: the copies
/// of a cell with nothing on those layers anywhere under it are not walked, so asking for the
/// labels a design keeps in its blocks does not visit every leaf (it once visited all 40,000
/// here, and every copy of every standard cell of a large design). The answer is the one a query
/// of every layer gives, and a depth cut below such a cell still boxes it.
#[test]
fn a_layer_query_leaves_out_what_holds_none_of_its_layers() {
    let b = labelled_blocks();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let only = |layer: u64| LayerFilter::Only(vec![LayerKey { layer, datatype: 0 }]);

    let labels = Query {
        layers: only(9),
        ..Query::flat(top)
    };
    let (out, stats) = run_default(&b.idx, &labels);
    assert_eq!(out.texts.len(), 401);
    assert!(out.shapes.is_empty());
    assert_eq!(stats.instances_visited, 400, "only the blocks are walked");
    let (all, all_stats) = run_default(&b.idx, &Query::flat(top));
    assert_eq!(all_stats.instances_visited, 40_400);
    assert_eq!(out.texts, all.texts);

    // Nothing holds 5/0: nothing is walked.
    let none = Query {
        layers: only(5),
        ..Query::flat(top)
    };
    let (out, stats) = run_default(&b.idx, &none);
    assert_eq!(out.events, 0);
    assert_eq!(stats.instances_visited, 0);

    // The leaves hold 1/0: every one is walked, as before.
    let plates = Query {
        layers: only(1),
        ..Query::flat(top)
    };
    let (out, stats) = run_default(&b.idx, &plates);
    assert_eq!(out.shapes.values().flatten().count(), 40_000);
    assert_eq!(stats.instances_visited, 40_400);

    // Cut below the blocks, the leaves are boxed whatever the layers.
    let cut = |layers| Query {
        layers,
        depth: 1,
        ..Query::flat(top)
    };
    let (out, _) = run_default(&b.idx, &cut(only(5)));
    let (want, _) = run_default(&b.idx, &cut(LayerFilter::All));
    assert_eq!(out.boxes.len(), 400);
    assert_eq!(out.boxes, want.boxes);
}

#[test]
fn lod_counts_are_exact_for_an_axis_aligned_window() {
    let b = huge_grid_index(pt(1_000, 0), pt(0, 1_000), true);
    let top = b.idx.cell_by_name("TOP").unwrap();
    // Column and row 5 start at 5,000, past the window: 5 x 5 copies, not the widened 6 x 6.
    let w = rect(0, 0, 4_995, 4_995);
    let q = Query {
        region: Some(w),
        min_feature: 20,
        ..Query::flat(top)
    };
    let (out, _) = run_default(&b.idx, &q);
    assert_eq!(out.boxes.len(), 1);
    assert_eq!((out.boxes[0].count, out.boxes[0].bbox), (25, w));
}

#[test]
fn a_huge_shape_repetition_in_a_small_window_is_cheap() {
    let grid = Repetition::Grid {
        cols: 1 << 40,
        rows: 1 << 40,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    let lib = oasis_library(vec![oasis_cell(
        "TOP",
        vec![Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: pt(0, 0),
            width: 10,
            height: 10,
            repetition: Some(grid),
            properties: vec![],
        })],
    )]);
    let b = build_bytes(&oasis_bytes(&lib, true), true);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let window = rect(0, 0, 5_000, 5_000);
    let started = Instant::now();
    let (out, stats) = run_default(
        &b.idx,
        &Query {
            region: Some(window),
            ..Query::flat(top)
        },
    );
    assert!(started.elapsed() < Duration::from_millis(100));
    assert_eq!(out.shapes.values().flatten().count(), 36);
    assert_eq!(stats.shapes, 36);
    let (out, _) = run_default(
        &b.idx,
        &Query {
            region: Some(window),
            min_feature: 20,
            ..Query::flat(top)
        },
    );
    assert!(out.shapes.is_empty());
    assert_eq!(out.dens.iter().map(|d| d.count).sum::<u64>(), 36);
    assert!(out.dens.iter().all(|d| d.key.layer == 1));
}

#[test]
fn the_instance_budget_stops_a_runaway_query() {
    // A one-dimensional line with a zero second step defeats index inversion; the budget bounds it.
    let line = Repetition::Grid {
        cols: 1 << 20,
        rows: 1 << 20,
        col_step: pt(10, 0),
        row_step: pt(10, 0),
    };
    let lib = oasis_library(vec![
        oasis_cell("TOP", vec![oasis_place("R", pt(0, 0), Some(line))]),
        oasis_cell("R", vec![oasis_rect(0, 0, 1, 1)]),
    ]);
    let b = build_bytes(&oasis_bytes(&lib, true), false);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let opts = QueryOptions {
        max_instances: 10_000,
        ..QueryOptions::default()
    };
    let r = b.idx.query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
        Control::Continue
    });
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
}

// ---------------------------------------------------------------------------------------
// The index arithmetic.
// ---------------------------------------------------------------------------------------

fn brute(base: &Rect, rep: Option<&Rep>, region: Option<&Rect>) -> Vec<Point> {
    let all: Vec<Point> = match rep {
        None => vec![pt(0, 0)],
        Some(Rep::Explicit(v)) => v.clone(),
        Some(Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        }) => {
            let mut v = Vec::new();
            for i in 0..*cols as i64 {
                for j in 0..*rows as i64 {
                    v.push(pt(
                        i * col_step.x + j * row_step.x,
                        i * col_step.y + j * row_step.y,
                    ));
                }
            }
            v
        }
    };
    all.into_iter()
        .filter(|o| match region {
            None => true,
            Some(r) => base.translate(o.x, o.y).is_some_and(|b| b.intersects(r)),
        })
        .collect()
}

#[test]
fn offsets_match_brute_force_enumeration() {
    let mut rng = Rng(0x5EED_1234);
    let steps = |rng: &mut Rng| -> Point {
        match rng.next() % 4 {
            0 => pt(rng.range(-30, 30), 0),
            1 => pt(0, rng.range(-30, 30)),
            _ => pt(rng.range(-30, 30), rng.range(-30, 30)),
        }
    };
    let mut ranged = 0;
    for _ in 0..4_000 {
        let base = rect(rng.range(-10, 10), rng.range(-10, 10), 0, 0);
        let base = rect(
            base.min.x,
            base.min.y,
            base.min.x + rng.range(0, 15),
            base.min.y + rng.range(0, 15),
        );
        let region = {
            let (x, y) = (rng.range(-120, 120), rng.range(-120, 120));
            rect(x, y, x + rng.range(0, 90), y + rng.range(0, 90))
        };
        let rep = match rng.next() % 5 {
            0 => Rep::Explicit(
                (0..rng.range(0, 8))
                    .map(|_| pt(rng.range(-80, 80), rng.range(-80, 80)))
                    .collect(),
            ),
            1 => Rep::Grid {
                cols: rng.range(1, 9) as u64,
                rows: 1,
                col_step: steps(&mut rng),
                row_step: pt(0, 0),
            },
            _ => Rep::Grid {
                cols: rng.range(1, 9) as u64,
                rows: rng.range(1, 9) as u64,
                col_step: steps(&mut rng),
                row_step: steps(&mut rng),
            },
        };
        for region in [Some(&region), None] {
            let mut want = brute(&base, Some(&rep), region);
            let mut got: Vec<Point> = offsets_in(&base, Some(&rep), region).collect();
            want.sort_by_key(|p| (p.x, p.y));
            got.sort_by_key(|p| (p.x, p.y));
            assert_eq!(got, want, "{base:?} {rep:?} {region:?}");
        }
        if let Some(range) = grid_index_range(&base, &rep, &region) {
            ranged += 1;
            // The range holds every index whose box meets the region.
            let Rep::Grid {
                cols,
                rows,
                col_step,
                row_step,
            } = &rep
            else {
                unreachable!()
            };
            assert!(
                range.cols.end <= *cols && range.rows.end <= *rows,
                "{range:?}"
            );
            for i in 0..*cols {
                for j in 0..*rows {
                    let o = pt(
                        i as i64 * col_step.x + j as i64 * row_step.x,
                        i as i64 * col_step.y + j as i64 * row_step.y,
                    );
                    if base.translate(o.x, o.y).unwrap().intersects(&region) {
                        assert!(
                            range.cols.contains(&i) && range.rows.contains(&j),
                            "{base:?} {rep:?} {region:?}: ({i}, {j}) outside {range:?}"
                        );
                    }
                }
            }
        }
    }
    assert!(ranged > 500, "{ranged}");
    // No repetition: the single offset, if its box meets the region.
    let base = rect(0, 0, 10, 10);
    assert_eq!(
        offsets_in(&base, None, Some(&rect(5, 5, 20, 20))).count(),
        1
    );
    assert_eq!(
        offsets_in(&base, None, Some(&rect(11, 0, 20, 20))).count(),
        0
    );
    assert_eq!(
        offsets_in(&base, None, None).collect::<Vec<_>>(),
        [pt(0, 0)]
    );
}

#[test]
fn grid_index_range_edge_cases() {
    let base = rect(0, 0, 10, 10);
    let region = rect(0, 0, 5_000, 5_000);
    assert_eq!(
        grid_index_range(&base, &Rep::Explicit(vec![pt(1, 1)]), &region),
        None
    );
    // Two copies on one line: degenerate.
    let degenerate = Rep::Grid {
        cols: 4,
        rows: 4,
        col_step: pt(10, 10),
        row_step: pt(20, 20),
    };
    assert_eq!(grid_index_range(&base, &degenerate, &region), None);
    let axis = Rep::Grid {
        cols: 1 << 40,
        rows: 1 << 40,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    let r = grid_index_range(&base, &axis, &region).unwrap();
    assert_eq!((r.cols, r.rows), (0..6, 0..6));
    // A negative step runs the other way.
    let down = Rep::Grid {
        cols: 100,
        rows: 100,
        col_step: pt(-1_000, 0),
        row_step: pt(0, -1_000),
    };
    let r = grid_index_range(&base, &down, &rect(-3_000, -2_000, -1, 0)).unwrap();
    assert_eq!((r.cols, r.rows), (1..4, 0..3));
    // A region the grid never reaches is empty.
    let r = grid_index_range(&base, &axis, &rect(-9_000, -9_000, -8_000, -8_000)).unwrap();
    assert!(r.cols.is_empty() || r.rows.is_empty());
    // Extreme coordinates do not overflow.
    let wide = Rep::Grid {
        cols: u64::MAX,
        rows: u64::MAX,
        col_step: pt(i64::MAX, 0),
        row_step: pt(0, i64::MAX),
    };
    let huge = rect(i64::MIN, i64::MIN, i64::MAX, i64::MAX);
    let _ = grid_index_range(&base, &wide, &huge);
    let _ = offsets_in(&base, Some(&wide), Some(&rect(0, 0, 10, 10)))
        .take(10)
        .count();
}

// ---------------------------------------------------------------------------------------
// Streaming and forms.
// ---------------------------------------------------------------------------------------

#[test]
fn stop_ends_early() {
    let fx = fixtures()
        .into_iter()
        .find(|f| f.label == "random_7")
        .unwrap();
    let b = build_bytes(&fx.bytes, false);
    let top = top_id(&b.idx, &fx);
    let (all, _) = run_default(&b.idx, &Query::flat(top));
    assert!(all.events > 1, "the fixture is too small to test stopping");
    let mut events = 0;
    let stats = b
        .idx
        .query(
            &Query::flat(top),
            &QueryOptions::default(),
            &mut |_: QueryEvent| {
                events += 1;
                Control::Stop
            },
        )
        .unwrap();
    assert!(stats.stopped);
    assert_eq!(events, 1);
    // A tiny batch size makes many events and Stop still ends it at once.
    let opts = QueryOptions {
        batch_shapes: 1,
        ..QueryOptions::default()
    };
    let mut events = 0;
    let stats = b
        .idx
        .query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
            events += 1;
            if events == 3 {
                Control::Stop
            } else {
                Control::Continue
            }
        })
        .unwrap();
    assert!(stats.stopped);
    assert_eq!(events, 3);
}

#[test]
fn small_batches_deliver_the_same_shapes() {
    let fx = fixtures()
        .into_iter()
        .find(|f| f.label == "random_3")
        .unwrap();
    let b = build_bytes(&fx.bytes, true);
    let top = top_id(&b.idx, &fx);
    let (a, _) = run_default(&b.idx, &Query::flat(top));
    let opts = QueryOptions {
        batch_shapes: 1,
        ..QueryOptions::default()
    };
    let (c, _) = run(&b.idx, &Query::flat(top), &opts);
    assert_eq!(out_canon(&a), out_canon(&c));
    assert!(c.events >= a.events);
}

fn instance_box(idx: &Index, i: &Instance) -> Option<Rect> {
    let child = idx.cell(i.child).unwrap().bbox;
    let base = match child {
        Some(b) => i.placement.transform(pt(0, 0)).apply_rect(&b)?,
        None => rect(
            i.placement.at.x,
            i.placement.at.y,
            i.placement.at.x,
            i.placement.at.y,
        ),
    };
    rep_bbox(&base, i.rep.as_ref())
}

#[test]
fn hierarchical_form_lists_top_instances() {
    let mut listed = 0;
    for fx in fixtures() {
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            let idx = &b.idx;
            let top = top_id(idx, &fx);
            let within = idx.cell(top).unwrap().bbox.unwrap_or(rect(0, 0, 100, 100));
            let mut rng = Rng(seed_of(&fx.label));
            let mut regions: Vec<Option<Rect>> = vec![None];
            regions.extend((0..5).map(|_| Some(random_box(&mut rng, &within))));
            for region in regions {
                let q = Query {
                    form: ResultForm::Hierarchical,
                    region,
                    ..Query::flat(top)
                };
                let (out, stats) = run_default(idx, &q);
                let label = format!("{} tile_all={tile_all} {region:?}", fx.label);
                let mut want = 0usize;
                idx.instances(top, &mut |i| {
                    if !idx.cell(i.child).unwrap().ghost {
                        let e = instance_box(idx, &i).unwrap();
                        want += usize::from(region.is_none_or(|r| e.intersects(&r)));
                    }
                    Control::Continue
                })
                .unwrap();
                assert_eq!(out.hits.len(), want, "{label}");
                assert!(out.boxes.is_empty() && out.dens.is_empty(), "{label}");
                assert_eq!(stats.instances_visited, 0, "{label}");
                assert!(out.hits.iter().all(|h| h.parent == top), "{label}");
                if let Some(r) = region {
                    assert!(out.hits.iter().all(|h| h.bbox.intersects(&r)), "{label}");
                }
                listed += want;
            }
        }
    }
    assert!(listed > 100);
}

#[test]
fn hierarchical_form_reports_the_top_shapes_and_the_transform() {
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let b = build_bytes(&library_bytes(&case.library).unwrap(), false);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let shifted = rectilis_geom::Transform {
        dx: 100.0,
        dy: -50.0,
        ..rectilis_geom::Transform::IDENTITY
    };
    let q = Query {
        form: ResultForm::Hierarchical,
        transform: shifted,
        ..Query::flat(top)
    };
    let (out, _) = run_default(&b.idx, &q);
    assert_eq!(out.hits.len(), 5);
    for h in &out.hits {
        assert_eq!(h.parent_transform, shifted);
        assert_eq!(h.parent, top);
        assert_eq!(b.idx.cell(h.cell).unwrap().name, "UNIT");
    }
    let plain = run_default(
        &b.idx,
        &Query {
            form: ResultForm::Hierarchical,
            ..Query::flat(top)
        },
    )
    .0;
    for (a, c) in plain.hits.iter().zip(&out.hits) {
        // Every hit moved with the transform.
        let moved = a.bbox.translate(100, -50).unwrap();
        assert!(out.hits.iter().any(|h| h.bbox == moved), "{c:?}");
    }
}

// ---------------------------------------------------------------------------------------
// Ghosts and transforms.
// ---------------------------------------------------------------------------------------

fn gds_rect(layer: u16, x0: i64, y0: i64, x1: i64, y1: i64) -> GdsElement {
    GdsElement::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![pt(x0, y0), pt(x1, y0), pt(x1, y1), pt(x0, y1)],
        properties: vec![],
    })
}

fn gds_sref(name: &str, x: i64, y: i64) -> GdsElement {
    GdsElement::Sref(Sref {
        sname: name.into(),
        origin: pt(x, y),
        strans: Strans::default(),
        properties: vec![],
    })
}

fn gds_lib(structures: Vec<(&str, Vec<GdsElement>)>) -> Library {
    Library {
        name: "T".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: structures
            .into_iter()
            .map(|(name, elements)| Structure {
                name: name.into(),
                elements,
            })
            .collect(),
    }
}

#[test]
fn ghost_instances_are_counted_once_per_cell_visit() {
    let lib = gds_lib(vec![
        (
            "A",
            vec![gds_rect(1, 0, 0, 10, 10), gds_sref("GHOST", 5, 5)],
        ),
        (
            "TOP",
            vec![
                gds_sref("A", 0, 0),
                gds_sref("GHOST", 50, 0),
                gds_sref("A", 100, 0),
                gds_sref("GHOST", 70, 0),
            ],
        ),
    ]);
    let b = build_bytes(&library_bytes(&lib).unwrap(), false);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let (out, stats) = run_default(&b.idx, &Query::flat(top));
    assert_eq!(out.shapes.values().flatten().count(), 2);
    // TOP has two ghost placements; A is visited twice and has one each time.
    assert_eq!(stats.ghost_instances, 4);
    let q = Query {
        depth: 0,
        ..Query::flat(top)
    };
    let (_, stats) = run_default(&b.idx, &q);
    assert_eq!(stats.ghost_instances, 2);
}

#[test]
fn rotated_and_mirrored_transforms_apply_to_the_top() {
    let fx = fixtures()
        .into_iter()
        .find(|f| f.label == "sref_mag_angle")
        .unwrap();
    let flat = flat_of(&fx).unwrap();
    let b = build_bytes(&fx.bytes, false);
    let top = top_id(&b.idx, &fx);
    for t in [
        rectilis_geom::Transform {
            mirror_x: true,
            rotation_deg: 90.0,
            magnification: 1.0,
            dx: 1000.0,
            dy: -40.0,
        },
        rectilis_geom::Transform {
            mirror_x: false,
            rotation_deg: 0.0,
            magnification: 2.0,
            dx: 0.0,
            dy: 0.0,
        },
    ] {
        let q = Query {
            transform: t,
            ..Query::flat(top)
        };
        let (out, _) = run_default(&b.idx, &q);
        // Moving the whole result by the same transform gives the same polygons up to rounding.
        let moved: Canon = flat_canon(&flat, &|_, _| true)
            .into_iter()
            .map(|(k, polys)| {
                let mut v: Vec<_> = polys
                    .into_iter()
                    .map(|p| {
                        let pts: Vec<Point> = p.iter().map(|&(x, y)| t.apply(pt(x, y))).collect();
                        canonical(&pts)
                    })
                    .collect();
                v.sort();
                (k, v)
            })
            .collect();
        same_approx("transformed top", &out_canon(&out), &moved);
        // A region is in output coordinates.
        let window = rect(500, -200, 1100, 100);
        let q = Query {
            transform: t,
            region: Some(window),
            ..Query::flat(top)
        };
        let (out, _) = run_default(&b.idx, &q);
        for polys in out.shapes.values() {
            for p in polys {
                assert!(
                    Rect::bounding(p.iter().copied())
                        .unwrap()
                        .intersects(&window)
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// A corrupt hierarchy.
// ---------------------------------------------------------------------------------------

fn section_ranges(index: &[u8]) -> HashMap<u32, (usize, usize, usize)> {
    let (h, _) = Header::read_from_prefix(index).unwrap();
    let at = h.section_table_offset.get() as usize;
    let n = h.section_count.get() as usize;
    let entries = <[SectionEntry]>::ref_from_bytes(&index[at..at + n * 32]).unwrap();
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            (
                e.kind.get(),
                (e.offset.get() as usize, e.len.get() as usize, at + i * 32),
            )
        })
        .collect()
}

fn recompute_section_crcs(index: &mut [u8]) {
    let secs = section_ranges(index);
    for (offset, len, entry_at) in secs.values().copied() {
        let flags = u32::from_le_bytes(index[entry_at + 4..entry_at + 8].try_into().unwrap());
        if flags & SECTION_CHECK_CRC != 0 {
            let crc = crc32fast::hash(&index[offset..offset + len]);
            index[entry_at + 24..entry_at + 28].copy_from_slice(&crc.to_le_bytes());
        }
    }
}

#[test]
fn cycle_in_a_corrupt_index_is_an_error() {
    let lib = gds_lib(vec![
        ("B", vec![gds_rect(1, 0, 0, 10, 10)]),
        ("A", vec![gds_sref("B", 20, 0)]),
        ("TOP", vec![gds_sref("A", 0, 0)]),
    ]);
    let b = build_bytes(&library_bytes(&lib).unwrap(), false);
    let idx = &b.idx;
    let (a, top, cell_b) = (
        idx.cell_by_name("A").unwrap(),
        idx.cell_by_name("TOP").unwrap(),
        idx.cell_by_name("B").unwrap(),
    );
    let mut bytes = fs::read(idx.path()).unwrap();
    let secs = section_ranges(&bytes);
    let (cells_at, ..) = secs[&section::CELLS];
    let (rec, _) = CellRecord::read_from_prefix(&bytes[cells_at + a.0 as usize * 152..]).unwrap();
    let block = rec.block_first.get() as usize;
    let (dir_at, ..) = secs[&section::INSTANCE_BLOCK_DIR];
    let dir_off = dir_at + block * std::mem::size_of::<InstanceBlockRecord>();
    let (old, _) = InstanceBlockRecord::read_from_prefix(&bytes[dir_off..]).unwrap();
    let mut old_instance = None;
    idx.instance_block(a, 0, &mut |i| {
        old_instance = Some(i);
        Control::Continue
    })
    .unwrap();
    let mut instance = old_instance.unwrap();
    assert_eq!(instance.child, cell_b);
    instance.child = top;
    let mut enc = BlockEncoder::new();
    assert!(enc.push(&instance).unwrap());
    let new = enc.finish();
    assert_eq!(
        new.data.len(),
        old.data_len.get() as usize,
        "re-encoded size differs"
    );
    let (data_at, ..) = secs[&section::INSTANCE_BLOCK_DATA];
    let start = data_at + old.data_offset.get() as usize;
    bytes[start..start + new.data.len()].copy_from_slice(&new.data);
    let mut patched = old;
    patched.raw_len = new.raw_len.into();
    patched.crc32 = new.crc32.into();
    bytes[dir_off..dir_off + std::mem::size_of::<InstanceBlockRecord>()]
        .copy_from_slice(patched.as_bytes());
    recompute_section_crcs(&mut bytes);
    let path = b.dir.path().join("patched.rctidx");
    fs::write(&path, &bytes).unwrap();
    let broken = Index::open(&path, idx.source_path()).unwrap();
    for q in [
        Query::flat(top),
        Query {
            region: Some(rect(-1_000, -1_000, 1_000, 1_000)),
            ..Query::flat(top)
        },
    ] {
        match broken.query(&q, &QueryOptions::default(), &mut |_: QueryEvent| {
            Control::Continue
        }) {
            Err(IndexError::CycleDetected(name)) => assert!(name == "TOP" || name == "A", "{name}"),
            other => panic!("{other:?}"),
        }
    }
    // Stopping the depth short of the loop is fine.
    let q = Query {
        depth: 1,
        ..Query::flat(top)
    };
    broken
        .query(&q, &QueryOptions::default(), &mut |_: QueryEvent| {
            Control::Continue
        })
        .unwrap();
}

#[test]
fn deep_hierarchy_is_depth_exceeded_not_a_stack_overflow() {
    let mut cells = vec![("C0", vec![gds_rect(1, 0, 0, 10, 10)])];
    let names: Vec<String> = (0..40).map(|i| format!("C{i}")).collect();
    for i in 1..40 {
        cells.push((names[i].as_str(), vec![gds_sref(&names[i - 1], 1, 1)]));
    }
    let b = build_bytes(&library_bytes(&gds_lib(cells)).unwrap(), false);
    let top = b.idx.cell_by_name("C39").unwrap();
    let opts = QueryOptions {
        max_depth: 10,
        ..QueryOptions::default()
    };
    let r = b.idx.query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
        Control::Continue
    });
    assert!(
        matches!(r, Err(IndexError::DepthExceeded { limit: 10 })),
        "{r:?}"
    );
    let (out, _) = run_default(&b.idx, &Query::flat(top));
    assert_eq!(out.shapes.values().flatten().count(), 1);
    // Depth that stops short of the limit is not an error.
    let q = Query {
        depth: 5,
        ..Query::flat(top)
    };
    let (out, _) = run(&b.idx, &q, &opts);
    assert_eq!(out.boxes.len(), 1);
}

/// The walk's depth clamp: smaller in a debug build, whose frames are bigger.
const LIMIT: u32 = rectilis_index::query::MAX_WALK_DEPTH;

#[test]
fn a_chain_deeper_than_the_walk_limit_is_an_error_on_a_small_stack() {
    let n = 1_300;
    let names: Vec<String> = (0..n).map(|i| format!("C{i}")).collect();
    let mut cells = vec![(names[0].as_str(), vec![gds_rect(1, 0, 0, 10, 10)])];
    for i in 1..n {
        cells.push((names[i].as_str(), vec![gds_sref(&names[i - 1], 1, 1)]));
    }
    let b = build_bytes(&library_bytes(&gds_lib(cells)).unwrap(), false);
    let top = b.idx.cell_by_name(&names[n - 1]).unwrap();
    let idx = &b.idx;
    let opts = QueryOptions {
        max_depth: u32::MAX,
        ..QueryOptions::default()
    };
    let result = std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn_scoped(s, || {
                idx.query(&Query::flat(top), &opts, &mut |_: QueryEvent| {
                    Control::Continue
                })
            })
            .unwrap()
            .join()
            .expect("the query must not overflow its stack")
    });
    assert!(
        matches!(result, Err(IndexError::DepthExceeded { limit: LIMIT })),
        "{result:?}"
    );
}

// ---------------------------------------------------------------------------------------
// One cell as stored.
// ---------------------------------------------------------------------------------------

fn sorted_debug<T: std::fmt::Debug>(v: &[T]) -> Vec<String> {
    let mut v: Vec<String> = v.iter().map(|x| format!("{x:?}")).collect();
    v.sort();
    v
}

/// What the source scan says each cell holds, by name.
fn scanned_cells(bytes: &[u8]) -> HashMap<String, CellContent> {
    let source = Source::open(bytes, &ReadOptions::default()).unwrap();
    let mut cells: HashMap<String, CellContent> = HashMap::new();
    let mut current: Option<String> = None;
    let name_of = |c: &CellName| match c {
        CellName::Name(s) => s.clone(),
        CellName::Number(n) => panic!("cell number {n}"),
    };
    source
        .scan(&mut |e| {
            match e {
                SourceEvent::CellStart { name, .. } => {
                    let name = name_of(&name);
                    cells.insert(
                        name.clone(),
                        CellContent {
                            name: name.clone(),
                            shapes: vec![],
                            texts: vec![],
                            instances: vec![],
                        },
                    );
                    current = Some(name);
                }
                SourceEvent::Shape(s) => cells
                    .get_mut(current.as_ref().unwrap())
                    .unwrap()
                    .shapes
                    .push(s),
                SourceEvent::Text(t) => {
                    cells
                        .get_mut(current.as_ref().unwrap())
                        .unwrap()
                        .texts
                        .push(rectilis_index::model::TextItem {
                            properties: t.properties,
                            key: t.key,
                            string: name_of(&t.string),
                            at: t.at,
                            rep: t.rep,
                        });
                }
                SourceEvent::Instance(i) => cells
                    .get_mut(current.as_ref().unwrap())
                    .unwrap()
                    .instances
                    .push(InstanceRef {
                        properties: i.properties,
                        child: name_of(&i.child),
                        placement: i.placement,
                        rep: i.rep,
                    }),
                SourceEvent::CellEnd { .. } | SourceEvent::Properties { .. } => {}
            }
            Ok(())
        })
        .unwrap();
    cells
}

#[test]
fn cell_content_round_trips() {
    let mut checked = 0;
    for fx in fixtures() {
        if !fx.plain_names {
            continue;
        }
        let want = scanned_cells(&fx.bytes);
        for tile_all in [false, true] {
            let b = build_bytes(&fx.bytes, tile_all);
            for id in b.idx.cells() {
                let info = b.idx.cell(id).unwrap();
                if info.ghost {
                    continue;
                }
                let got = b.idx.cell_content(id).unwrap();
                let want = &want[info.name];
                let label = format!("{} {} tile_all={tile_all}", fx.label, info.name);
                assert_eq!(got.name, want.name, "{label}");
                assert_eq!(
                    sorted_debug(&got.shapes),
                    sorted_debug(&want.shapes),
                    "{label}"
                );
                assert_eq!(
                    sorted_debug(&got.texts),
                    sorted_debug(&want.texts),
                    "{label}"
                );
                assert_eq!(
                    sorted_debug(&got.instances),
                    sorted_debug(&want.instances),
                    "{label}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 300, "{checked}");
}

#[test]
fn cell_content_stream_can_stop() {
    let fx = fixtures()
        .into_iter()
        .find(|f| f.label == "random_7")
        .unwrap();
    for tile_all in [false, true] {
        let b = build_bytes(&fx.bytes, tile_all);
        let top = top_id(&b.idx, &fx);
        let mut n = 0;
        b.idx
            .cell_content_stream(top, &mut |_| {
                n += 1;
                Control::Stop
            })
            .unwrap();
        assert_eq!(n, 1, "tile_all={tile_all}");
    }
}

#[test]
fn queries_on_unknown_or_ghost_cells() {
    let lib = gds_lib(vec![("TOP", vec![gds_sref("GHOST", 0, 0)])]);
    let b = build_bytes(&library_bytes(&lib).unwrap(), false);
    let ghost = b.idx.cell_by_name("GHOST").unwrap();
    let (out, stats) = run_default(&b.idx, &Query::flat(ghost));
    assert_eq!(out.events, 0);
    assert_eq!(stats.shapes, 0);
    let r = b.idx.query(
        &Query::flat(CellId(99)),
        &QueryOptions::default(),
        &mut |_: QueryEvent| Control::Continue,
    );
    // An id the index does not have is the caller's, not damage to the index.
    assert!(
        matches!(r, Err(IndexError::NoSuchCell { id: 99, count: 2 })),
        "{r:?}"
    );
}

#[test]
fn grid_index_range_solves_lines() {
    let base = rect(0, 0, 10, 10);
    let region = rect(0, 0, 5_000, 5_000);
    let line = Rep::Grid {
        cols: 1 << 40,
        rows: 1,
        col_step: pt(1_000, 0),
        row_step: pt(0, 0),
    };
    let r = grid_index_range(&base, &line, &region).unwrap();
    assert_eq!((r.cols, r.rows), (0..6, 0..1));
    let column = Rep::Grid {
        cols: 1,
        rows: 1 << 40,
        col_step: pt(0, 0),
        row_step: pt(0, -1_000),
    };
    let r = grid_index_range(&base, &column, &rect(0, -3_000, 5, 0)).unwrap();
    assert_eq!((r.cols, r.rows), (0..1, 0..4));
    // A diagonal line.
    let diagonal = Rep::Grid {
        cols: 1 << 40,
        rows: 1,
        col_step: pt(1_000, 500),
        row_step: pt(7, 7),
    };
    let r = grid_index_range(&base, &diagonal, &region).unwrap();
    assert_eq!(r.rows, 0..1);
    assert!(r.cols.end - r.cols.start <= 6, "{r:?}");
    // A line that misses the region altogether.
    let r = grid_index_range(&base, &line, &rect(0, 9_000, 5_000, 9_500)).unwrap();
    assert!(r.cols.is_empty() || r.rows.is_empty());
}

#[test]
fn hierarchical_form_lists_ghost_instances() {
    let lib = gds_lib(vec![(
        "TOP",
        vec![gds_sref("GHOST", 50, 0), gds_rect(1, 0, 0, 10, 10)],
    )]);
    let b = build_bytes(&library_bytes(&lib).unwrap(), false);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let ghost = b.idx.cell_by_name("GHOST").unwrap();
    let q = Query {
        form: ResultForm::Hierarchical,
        ..Query::flat(top)
    };
    let (out, stats) = run_default(&b.idx, &q);
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].cell, ghost);
    assert_eq!(out.hits[0].bbox, rect(50, 0, 50, 0));
    assert_eq!(stats.ghost_instances, 1);
    let q = Query {
        region: Some(rect(0, 0, 10, 10)),
        ..q
    };
    assert_eq!(run_default(&b.idx, &q).0.hits.len(), 0);
}

#[test]
fn a_non_strict_query_scans_nothing() {
    let fx = fixtures()
        .into_iter()
        .find(|f| f.label.contains("Inline strict=false cblocks=false"))
        .unwrap();
    let b = build_bytes(&fx.bytes, false);
    let top = top_id(&b.idx, &fx);
    assert!(b.idx.cells().any(|c| !b.idx.cell(c).unwrap().tiled));
    let before = rectilis_index::source::scan_count();
    let (out, stats) = run_default(&b.idx, &Query::flat(top));
    assert!(stats.source_cells_read > 0);
    assert!(out.events > 0);
    assert_eq!(rectilis_index::source::scan_count(), before);
}

/// A big index is validated on all the cores; with several cells corrupt, the one reported is the
/// first in cell order, whatever the threads did.
#[test]
fn a_big_index_with_several_corrupt_cells_reports_the_first_in_order() {
    const CELLS: usize = 4_200;
    let names: Vec<String> = (0..CELLS).map(|i| format!("C{i:05}")).collect();
    let mut structures = vec![("LEAF", vec![gds_rect(1, 0, 0, 10, 10)])];
    for n in &names {
        structures.push((n.as_str(), vec![gds_sref("LEAF", 5, 5)]));
    }
    let b = build_bytes(&library_bytes(&gds_lib(structures)).unwrap(), false);
    let good = fs::read(b.idx.path()).unwrap();
    let secs = section_ranges(&good);
    let (cells_at, ..) = secs[&section::CELLS];
    let (dir_at, ..) = secs[&section::INSTANCE_BLOCK_DIR];
    let record = std::mem::size_of::<InstanceBlockRecord>();
    // Marks the first block of each cell in `which` as running past its section.
    let corrupt_cells = |which: &[usize]| {
        let mut bytes = good.clone();
        for &i in which {
            let id = b.idx.cell_by_name(&names[i]).unwrap().0 as usize;
            let (rec, _) = CellRecord::read_from_prefix(&bytes[cells_at + id * 152..]).unwrap();
            let at = dir_at + rec.block_first.get() as usize * record;
            let (mut block, _) = InstanceBlockRecord::read_from_prefix(&bytes[at..]).unwrap();
            block.data_len = u32::MAX.into();
            bytes[at..at + record].copy_from_slice(block.as_bytes());
        }
        recompute_section_crcs(&mut bytes);
        let path = b.dir.path().join("several.rctidx");
        fs::write(&path, &bytes).unwrap();
        match Index::open(&path, b.idx.source_path()) {
            Err(IndexError::Corrupt { what, offset }) => (what, offset),
            other => panic!("{:?}", other.map(|_| ())),
        }
    };
    let ids: Vec<usize> = [3_900usize, 1_700, 2_800, 400, 3_100]
        .iter()
        .map(|&i| b.idx.cell_by_name(&names[i]).unwrap().0 as usize)
        .collect();
    let first = [3_900usize, 1_700, 2_800, 400, 3_100]
        .into_iter()
        .min_by_key(|&i| b.idx.cell_by_name(&names[i]).unwrap().0)
        .unwrap();
    let alone = corrupt_cells(&[first]);
    assert_eq!(alone.1 as usize, cells_at + ids.iter().min().unwrap() * 152);
    for _ in 0..8 {
        assert_eq!(
            corrupt_cells(&[3_900, 1_700, 2_800, 400, 3_100]),
            alone,
            "the first corrupt cell in order is the one reported"
        );
    }
}

/// `instance_block_count` says where a cell's blocks end: block by block they hold every
/// instance `instances` streams, in the same order, and the block past the last is refused.
#[test]
fn instance_blocks_can_be_read_one_by_one() {
    let b = build_bytes(
        &rectilis_fixtures::flat_placements_oasis(1_000).unwrap(),
        false,
    );
    let top = b.idx.cell_by_name("TOP").unwrap();
    let blocks = b.idx.instance_block_count(top).unwrap();
    assert!(blocks > 1, "{blocks}");
    let mut streamed = Vec::new();
    b.idx
        .instances(top, &mut |i| {
            streamed.push(i);
            Control::Continue
        })
        .unwrap();
    let mut by_block = Vec::new();
    for k in 0..blocks {
        let before = by_block.len();
        b.idx
            .instance_block(top, k, &mut |i| {
                by_block.push(i);
                Control::Continue
            })
            .unwrap();
        assert_eq!(
            (by_block.len() - before) as u32,
            b.idx.instance_block_len(top, k).unwrap()
        );
    }
    assert_eq!(by_block, streamed);
    assert_eq!(streamed.len(), 1_000);
    assert!(
        b.idx
            .instance_block(top, blocks, &mut |_| Control::Continue)
            .is_err()
    );
    let leaf = b.idx.cell_by_name("LEAF").unwrap();
    assert_eq!(b.idx.instance_block_count(leaf).unwrap(), 0);
}
