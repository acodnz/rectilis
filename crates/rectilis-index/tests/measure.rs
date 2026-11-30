// SPDX-License-Identifier: MIT OR Apache-2.0
//! `Index::measure_at`: the width or the gap at a point and the edges facing across it, on
//! layouts built here whose answers are worked out by hand, and on Caravel against the width and
//! spacing rules themselves.
use std::fs;
use std::num::NonZeroU64;
use std::path::PathBuf;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Boundary, Element, Library, Sref, Strans, Structure};
use rectilis_geom::{Point, Polygon, Rect, Region, merge};
use rectilis_index::IndexError;
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey};
use rectilis_index::pick::{EdgePair, MeasureAt, Measured, PairKind, Unmeasured, measure_with};
use rectilis_index::query::{
    LayerFilter, Query, QueryContext, QueryEvent, QueryOptions, ResultForm,
};
use rectilis_index::{Index, open_or_build};

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

fn build_file(src: &std::path::Path) -> Built {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let out = dir.path().join("x.rctidx");
    let (idx, _) = open_or_build(src, Some(&out), &IndexOptions::default(), &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

fn build(lib: &Library) -> Built {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.gds");
    fs::write(&src, library_bytes(lib).unwrap()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn boundary(layer: u16, points: &[(i64, i64)]) -> Element {
    Element::Boundary(Boundary {
        layer,
        datatype: 0,
        points: points.iter().map(|&(x, y)| pt(x, y)).collect(),
        properties: vec![],
    })
}

fn rect(layer: u16, x0: i64, y0: i64, x1: i64, y1: i64) -> Element {
    boundary(layer, &[(x0, y0), (x1, y0), (x1, y1), (x0, y1)])
}

fn sref(name: &str, x: i64, y: i64) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        origin: pt(x, y),
        strans: Strans::default(),
        properties: vec![],
    })
}

fn library(structures: Vec<(&str, Vec<Element>)>) -> Library {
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

fn key(layer: u64) -> LayerKey {
    LayerKey { layer, datatype: 0 }
}

/// `TOP` holds: on layer 1, a 10-wide wire from x 0 to 400 whose right half is `HALF` placed at
/// (200, 0), and a second wire 30 above it; on layer 2, a 5,000 x 5,000 plate far off; on layer
/// 3, a triangle; on layer 4, a 10-wide strip in the middle of the gap between the wires.
fn design() -> Built {
    build(&library(vec![
        ("HALF", vec![rect(1, 0, 0, 200, 10)]),
        (
            "TOP",
            vec![
                rect(1, 0, 0, 200, 10),
                sref("HALF", 200, 0),
                rect(1, 0, 40, 400, 50),
                rect(2, 10_000, 0, 15_000, 5_000),
                boundary(3, &[(20_000, 0), (20_100, 0), (20_000, 100)]),
                rect(4, 0, 20, 400, 30),
            ],
        ),
    ]))
}

fn at(top: CellId, x: i64, y: i64, layers: &[u64]) -> MeasureAt {
    MeasureAt {
        top,
        at: pt(x, y),
        layers: LayerFilter::Only(layers.iter().map(|&l| key(l)).collect()),
        depth: u32::MAX,
        reach: NonZeroU64::new(1 << 20).unwrap(),
        max_bytes: 1 << 30,
    }
}

fn run(idx: &Index, m: &MeasureAt) -> Measured {
    idx.measure_at(m, &QueryOptions::default(), QueryContext::default())
        .unwrap()
}

fn only(m: &Measured) -> EdgePair {
    assert_eq!(m.pairs.len(), 1, "{m:?}");
    m.pairs[0]
}

#[test]
fn a_wire_split_across_a_placement_is_measured_whole() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    // On the seam between the top's half and the placed half.
    let p = only(&run(&b.idx, &at(top, 200, 4, &[1])));
    assert_eq!((p.kind, p.distance, p.layer), (PairKind::Width, 10, key(1)));
    assert_eq!(p.first, [pt(0, 0), pt(400, 0)]);
    assert_eq!(p.second, [pt(0, 10), pt(400, 10)]);
}

#[test]
fn a_point_between_two_wires_measures_the_gap() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let p = only(&run(&b.idx, &at(top, 100, 25, &[1])));
    assert_eq!((p.kind, p.distance), (PairKind::Gap, 30));
    assert_eq!(p.first, [pt(0, 10), pt(400, 10)]);
    assert_eq!(p.second, [pt(0, 40), pt(400, 40)]);
}

#[test]
fn a_plate_wider_than_the_first_look_is_still_measured() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let p = only(&run(&b.idx, &at(top, 12_000, 1_000, &[2])));
    assert_eq!((p.kind, p.distance), (PairKind::Width, 5_000));
}

#[test]
fn past_the_reach_nothing_is_measured_and_that_is_said() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let m = MeasureAt {
        reach: NonZeroU64::new(1_000).unwrap(),
        ..at(top, 12_000, 1_000, &[2])
    };
    let got = run(&b.idx, &m);
    assert!(got.pairs.is_empty(), "{got:?}");
    assert_eq!(got.unmeasured, vec![(key(2), Unmeasured::BeyondReach)]);
}

#[test]
fn a_layer_with_a_slanted_edge_near_the_point_is_said_to_be() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let got = run(&b.idx, &at(top, 20_010, 10, &[3]));
    assert!(got.pairs.is_empty(), "{got:?}");
    assert_eq!(got.unmeasured, vec![(key(3), Unmeasured::OffAxis)]);
}

/// One polygon on layer 5, a ring 10 wide round a 3,000 square with its right side open in the
/// middle, and a 45-degree chamfer at its top right corner.
fn chamfered_ring() -> Built {
    build(&library(vec![(
        "TOP",
        vec![boundary(
            5,
            &[
                (0, 0),
                (3_000, 0),
                (3_000, 1_000),
                (2_990, 1_000),
                (2_990, 10),
                (10, 10),
                (10, 2_990),
                (2_990, 2_990),
                (2_990, 2_000),
                (3_000, 2_000),
                (3_000, 2_900),
                (2_900, 3_000),
                (0, 3_000),
            ],
        )],
    )]))
}

#[test]
fn a_chamfer_far_off_in_the_same_polygon_leaves_a_straight_side_measured() {
    let b = chamfered_ring();
    let top = b.idx.cell_by_name("TOP").unwrap();
    // On the left side, some 2,000 from the chamfer: past the first look.
    let p = only(&run(&b.idx, &at(top, 5, 1_500, &[5])));
    assert_eq!((p.kind, p.distance), (PairKind::Width, 10));
    assert_eq!((p.first[0].x, p.first[1].x), (0, 0));
    assert_eq!((p.second[0].x, p.second[1].x), (10, 10));
}

#[test]
fn a_chamfer_inside_the_look_still_leaves_the_layer_unmeasured() {
    let b = chamfered_ring();
    let top = b.idx.cell_by_name("TOP").unwrap();
    // On the right side, below the chamfer.
    let got = run(&b.idx, &at(top, 2_995, 2_500, &[5]));
    assert!(got.pairs.is_empty(), "{got:?}");
    assert_eq!(got.unmeasured, vec![(key(5), Unmeasured::OffAxis)]);
}

#[test]
fn depth_zero_leaves_the_placed_half_out() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let m = MeasureAt {
        depth: 0,
        ..at(top, 100, 4, &[1])
    };
    let p = only(&run(&b.idx, &m));
    assert_eq!((p.kind, p.distance), (PairKind::Width, 10));
    assert_eq!(p.first, [pt(0, 0), pt(200, 0)]);
    let m = MeasureAt {
        depth: 0,
        ..at(top, 300, 4, &[1])
    };
    // Without the placed half the point is in open space below the second wire.
    let got = run(&b.idx, &m);
    assert!(got.pairs.is_empty(), "{got:?}");
    assert_eq!(got.unmeasured, vec![(key(1), Unmeasured::BeyondReach)]);
}

#[test]
fn every_layer_near_the_point_is_measured_widths_first() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let m = MeasureAt {
        layers: LayerFilter::All,
        ..at(top, 100, 25, &[])
    };
    let got = run(&b.idx, &m);
    // Layer 4's strip holds the point and layer 1's wires face across it; layers 2 and 3 are
    // far off and are not in the first look, so they are not measured.
    let kinds: Vec<(LayerKey, PairKind, u64)> = got
        .pairs
        .iter()
        .map(|p| (p.layer, p.kind, p.distance))
        .collect();
    assert_eq!(
        kinds,
        vec![(key(4), PairKind::Width, 10), (key(1), PairKind::Gap, 30)],
        "{got:?}"
    );
    assert!(got.unmeasured.is_empty(), "{got:?}");
}

fn placed(name: &str, x: i64, y: i64, angle_deg: f64, reflect_x: bool) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        origin: pt(x, y),
        strans: Strans {
            reflect_x,
            angle_deg,
            ..Strans::default()
        },
        properties: vec![],
    })
}

/// An L on layer 6 (a bar 100 by 10 and an arm 10 by 60 up its left end), placed in `TOP` turned
/// a quarter round at (1,000, 0) and mirrored about x at (0, 2,000): the widths and the edges are
/// those of the shapes where they land, worked out by hand.
#[test]
fn a_turned_and_a_mirrored_placement_are_measured_where_they_land() {
    let b = build(&library(vec![
        ("ARM", vec![rect(6, 0, 0, 100, 10), rect(6, 0, 0, 10, 60)]),
        (
            "TOP",
            vec![
                placed("ARM", 1_000, 0, 90.0, false),
                placed("ARM", 0, 2_000, 0.0, true),
            ],
        ),
    ]));
    let top = b.idx.cell_by_name("TOP").unwrap();
    // Turned: (x, y) goes to (1,000 - y, x), so the bar runs up x 990 to 1,000 and the arm left
    // along y 0 to 10.
    let p = only(&run(&b.idx, &at(top, 995, 50, &[6])));
    assert_eq!((p.kind, p.distance), (PairKind::Width, 10));
    assert_eq!(p.first, [pt(990, 10), pt(990, 100)]);
    assert_eq!(p.second, [pt(1_000, 0), pt(1_000, 100)]);
    // Mirrored: (x, y) goes to (x, 2,000 - y), so the bar lies along y 1,990 to 2,000 and the
    // arm hangs down x 0 to 10.
    let p = only(&run(&b.idx, &at(top, 50, 1_995, &[6])));
    assert_eq!((p.kind, p.distance), (PairKind::Width, 10));
    assert_eq!(p.first, [pt(10, 1_990), pt(100, 1_990)]);
    assert_eq!(p.second, [pt(0, 2_000), pt(100, 2_000)]);
    let p = only(&run(&b.idx, &at(top, 5, 1_950, &[6])));
    assert_eq!((p.kind, p.distance), (PairKind::Width, 10));
    assert_eq!(p.first, [pt(0, 1_940), pt(0, 2_000)]);
    assert_eq!(p.second, [pt(10, 1_940), pt(10, 1_990)]);
}

/// A cancel that comes after every read is heard between the steps of the search: the measure
/// ends cancelled, with nothing found, rather than running its geometry to the end.
#[test]
fn a_cancel_is_heard_between_the_steps_of_the_search() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let m = at(top, 12_000, 1_000, &[2]);
    let flag = CancelFlag::new();
    let opts = QueryOptions {
        keep_repetitions: 0,
        ..QueryOptions::default()
    };
    // The queries answer in full and say nothing was cancelled; the flag goes up once each has.
    let got = measure_with(&m, Some(&flag), &mut |q, sink| {
        let stats = b.idx.query_with(q, &opts, QueryContext::default(), sink)?;
        flag.cancel();
        Ok(stats)
    })
    .unwrap();
    assert!(got.cancelled, "{got:?}");
    assert!(got.pairs.is_empty() && got.unmeasured.is_empty(), "{got:?}");
    // Without the cancel the same reads give the plate's width.
    let got = measure_with(&m, None, &mut |q, sink| {
        b.idx.query_with(q, &opts, QueryContext::default(), sink)
    })
    .unwrap();
    assert_eq!(only(&got).distance, 5_000);
}

/// The polygons a look reads are charged to the measure's memory as they come: past it the
/// measure fails, naming the budget, rather than holding them.
#[test]
fn the_polygons_read_are_held_to_the_budget() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let m = MeasureAt {
        max_bytes: 40,
        ..at(top, 100, 25, &[1])
    };
    let err = b
        .idx
        .measure_at(&m, &QueryOptions::default(), QueryContext::default())
        .unwrap_err();
    assert!(matches!(err, IndexError::BudgetExceeded { .. }), "{err:?}");
    // Room for the wires measures them.
    let m = MeasureAt {
        max_bytes: 4_096,
        ..m
    };
    assert_eq!(only(&run(&b.idx, &m)).distance, 30);
}

// ---------------------------------------------------------------------------------------
// Caravel, against the rules.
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

/// The shapes of `key` that meet `window`, whole, read with a query of their own.
fn layer(idx: &Index, top: CellId, key: LayerKey, window: Rect) -> Region {
    let q = Query {
        region: Some(window),
        layers: LayerFilter::Only(vec![key]),
        form: ResultForm::Flat,
        texts: false,
        ..Query::flat(top)
    };
    let opts = QueryOptions {
        keep_repetitions: 0,
        ..QueryOptions::default()
    };
    let mut polys = Vec::new();
    idx.query(&q, &opts, &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            for w in b.starts.windows(2) {
                polys.push(Polygon {
                    points: b.points[w[0] as usize..w[1] as usize].to_vec(),
                });
            }
        }
        Control::Continue
    })
    .unwrap();
    merge(&polys).unwrap()
}

fn holds(r: &Region, at: Point) -> bool {
    r.rects()
        .iter()
        .any(|q| q.min.x <= at.x && at.x < q.max.x && q.min.y <= at.y && at.y < q.max.y)
}

/// Each of a pair's edges is the layer's own along its whole length, where the test's window
/// reads it: of the unit cells either side of each unit of it, the one on the square's side is
/// in the layer for a width (out of it for a gap) and the other is not.
fn edges_are_real(shapes: &Region, window: &Rect, pair: &EdgePair, width: bool) {
    let inside = |c: Point| {
        window.min.x <= c.x && c.x < window.max.x && window.min.y <= c.y && c.y < window.max.y
    };
    // `first` has the square above or right of it, `second` below or left.
    for (edge, square_side) in [(pair.first, 0), (pair.second, -1)] {
        let [e0, e1] = edge;
        let vertical = e0.x == e1.x;
        let (from, to) = if vertical { (e0.y, e1.y) } else { (e0.x, e1.x) };
        for t in from..to {
            let (on, off) = if vertical {
                (pt(e0.x + square_side, t), pt(e0.x - 1 - square_side, t))
            } else {
                (pt(t, e0.y + square_side), pt(t, e0.y - 1 - square_side))
            };
            if !(inside(on) && inside(off)) {
                continue;
            }
            assert!(
                holds(shapes, on) == width && holds(shapes, off) != width,
                "{pair:?}: {on:?} and {off:?} are not either side of an edge of the layer"
            );
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo) as u64) as i64
    }
}

/// F4's acceptance: at 1,000 points inside shapes of 68/20 and 1,000 in its gaps, `measure_at`
/// gives `d` such that the point is in `narrower_than(d + 1)` and not in `narrower_than(d)`, and
/// the same with `gaps_narrower_than`. The rules are taken on the layer as a query of its own
/// reads it, in a box round each point wide enough that every square up to `d + 1` covering the
/// point lies inside it, so the box's own edges cannot change their answer there.
///
/// The points are spread over windows round shapes drawn from the whole die, not one patch, and
/// every other window is round a shape that runs along `y`. 68/20 here is 984,786 shapes of which
/// 233 run along `y`, so windows drawn from all of them measured every one of 2,000 points across
/// `y`, and a search wrong across `x` passed. 69/20, routed along `y`, adds 200 points inside and
/// 200 in gaps, and the test holds itself to at least 40 measured each way. A point past the
/// test's reach is held to the rules as well, since a search that loses its edges says so.
#[test]
fn caravel_widths_and_gaps_are_where_the_rules_put_them() {
    let Some(src) = caravel() else { return };
    let b = build_file(&src);
    let idx = &b.idx;
    let top = idx.top_cells()[0];
    let mut rng = Rng(0xF4CA_2AE1);
    let (mut across_x, mut across_y) = (0, 0);
    for (layer, want) in [(68, 1_000), (69, 200)] {
        let key = LayerKey {
            layer,
            datatype: 20,
        };
        let (x, y) = sample(idx, top, key, want, &mut rng);
        across_x += x;
        across_y += y;
    }
    assert!(
        across_x >= 40 && across_y >= 40,
        "{across_x} measured across x and {across_y} across y"
    );
}

/// `want` points inside shapes of `met` and `want` in its gaps, each held to the rules; how many
/// were measured across `x` and across `y`.
fn sample(idx: &Index, top: CellId, met: LayerKey, want: usize, rng: &mut Rng) -> (usize, usize) {
    let die = idx.cell(top).unwrap().bbox.unwrap();
    // A corner of every shape on the layer, to draw windows round.
    let mut corners = Vec::new();
    let q = Query {
        region: Some(die),
        layers: LayerFilter::Only(vec![met]),
        texts: false,
        ..Query::flat(top)
    };
    let opts = QueryOptions {
        keep_repetitions: 0,
        ..QueryOptions::default()
    };
    // And of the shapes that run along `y`, which on a layer routed along `x` are a few hundred
    // in a million: every other window is drawn round one of them.
    let mut tall = Vec::new();
    idx.query(&q, &opts, &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            for w in b.starts.windows(2) {
                let pts = &b.points[w[0] as usize..w[1] as usize];
                corners.push(pts[0]);
                if let Some(r) = Rect::bounding(pts.iter().copied())
                    && r.height() > 2 * r.width()
                {
                    tall.push(pts[0]);
                }
            }
        }
        Control::Continue
    })
    .unwrap();
    assert!(corners.len() > 1_000, "{} shapes on {met:?}", corners.len());
    let (mut inside, mut gaps, mut across_x, mut across_y) = (0, 0, 0, 0);
    let mut beyond = 0;
    let mut windows = 0;
    let mut edges_checked = 0;
    while inside < want || gaps < want {
        windows += 1;
        assert!(windows < 2_000, "{inside} inside and {gaps} in gaps");
        let from = if windows % 2 == 0 && !tall.is_empty() {
            &tall
        } else {
            &corners
        };
        let c = from[rng.range(0, from.len() as i64) as usize];
        let window = Rect {
            min: pt(c.x - 4_000, c.y - 4_000),
            max: pt(c.x + 4_000, c.y + 4_000),
        };
        let shapes = layer(idx, top, met, window);
        let (mut here_in, mut here_gap) = (0, 0);
        for _ in 0..200 {
            if here_in >= 20 && here_gap >= 20 {
                break;
            }
            let p = pt(
                rng.range(window.min.x, window.max.x),
                rng.range(window.min.y, window.max.y),
            );
            let is_inside = holds(&shapes, p);
            let full = if is_inside {
                here_in >= 20 || inside >= want
            } else {
                here_gap >= 20 || gaps >= want
            };
            if full {
                continue;
            }
            let m = MeasureAt {
                top,
                at: p,
                layers: LayerFilter::Only(vec![met]),
                depth: u32::MAX,
                // A width or gap past this cannot be held to the rules in a window this size,
                // and an open gap read out to a millimetre costs minutes in a debug build.
                reach: NonZeroU64::new(4_096).unwrap(),
                max_bytes: 1 << 30,
            };
            let got = run(idx, &m);
            let Some(pair) = got.pairs.first().copied() else {
                // Past the reach: a plate, or a gap open to the edge of the layout. The reach is
                // this test's own, so that is not wrong in itself, but it is held to the rules
                // too: wider than the reach is at least not narrower than half of it. A search
                // that loses its edges says "beyond reach" for a 140-wide wire, and this is what
                // catches it.
                assert_eq!(
                    got.unmeasured,
                    vec![(met, Unmeasured::BeyondReach)],
                    "{p:?}"
                );
                let half: i64 = 2_048;
                let local = Rect {
                    min: pt(p.x - half - 2, p.y - half - 2),
                    max: pt(p.x + half + 3, p.y + half + 3),
                };
                if window.contains(local.min) && window.contains(local.max) {
                    let near = shapes.clipped(&local);
                    let narrow = if is_inside {
                        near.narrower_than(half as u64 + 1)
                    } else {
                        near.gaps_narrower_than(half as u64 + 1, local)
                    };
                    assert!(
                        !holds(&narrow, p),
                        "{p:?} is beyond reach and narrower than {half}"
                    );
                    beyond += 1;
                }
                continue;
            };
            assert_eq!(pair.layer, met);
            let d = pair.distance;
            let margin = i64::try_from(d).unwrap() + 2;
            let local = Rect {
                min: pt(p.x - margin, p.y - margin),
                max: pt(p.x + 1 + margin, p.y + 1 + margin),
            };
            if local.min.x < window.min.x
                || local.min.y < window.min.y
                || local.max.x > window.max.x
                || local.max.y > window.max.y
            {
                // Too near the edge of what was read for the rules to be exact here.
                continue;
            }
            let near = shapes.clipped(&local);
            if is_inside {
                assert_eq!(pair.kind, PairKind::Width, "at {p:?}");
                assert!(
                    holds(&near.narrower_than(d + 1), p),
                    "{p:?} is wider than {d}"
                );
                assert!(
                    !holds(&near.narrower_than(d), p),
                    "{p:?} is narrower than {d}"
                );
                (inside, here_in) = (inside + 1, here_in + 1);
            } else {
                assert_eq!(pair.kind, PairKind::Gap, "at {p:?}");
                assert!(
                    holds(&near.gaps_narrower_than(d + 1, local), p),
                    "the gap at {p:?} is wider than {d}"
                );
                assert!(
                    !holds(&near.gaps_narrower_than(d, local), p),
                    "the gap at {p:?} is narrower than {d}"
                );
                (gaps, here_gap) = (gaps + 1, here_gap + 1);
            }
            if (inside + gaps) % 10 == 0 {
                edges_are_real(&shapes, &window, &pair, is_inside);
                edges_checked += 1;
            }
            if pair.first[0].x == pair.first[1].x {
                across_x += 1;
            } else {
                across_y += 1;
            }
        }
    }
    eprintln!(
        "{met:?}: {beyond} points beyond reach, held to the rules; edges of {edges_checked} \
         pairs held to the layer"
    );
    assert!(
        edges_checked >= want / 10,
        "{edges_checked} pairs' edges checked"
    );
    (across_x, across_y)
}
