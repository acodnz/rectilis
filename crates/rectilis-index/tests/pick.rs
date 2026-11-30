// SPDX-License-Identifier: MIT OR Apache-2.0
//! `Index::pick`: what is under a point, with its layer, area and the placements down to it, on
//! layouts built here whose answers are worked out by hand; and that a pick's cost is set by its
//! budget and not by how many placements lie under the point.
use std::fs;
use std::time::{Duration, Instant};

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Aref, Boundary, Element, Library, Sref, Strans, Structure};
use rectilis_geom::{Point, Polygon, Rect, Transform};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CellId, Control, LayerKey};
use rectilis_index::pick::{Pick, PickHit, Picked, RepCopy, Target};
use rectilis_index::query::{LayerFilter, Query, QueryContext, QueryEvent, QueryOptions};
use rectilis_index::{Index, open_or_build};

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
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

fn sref(name: &str, x: i64, y: i64, strans: Strans) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        origin: pt(x, y),
        strans,
        properties: vec![],
    })
}

fn aref(name: &str, at: Point, cols: u16, rows: u16, step: (i64, i64)) -> Element {
    Element::Aref(Aref {
        sname: name.into(),
        strans: Strans::default(),
        cols,
        rows,
        origin: at,
        col_point: pt(at.x + i64::from(cols) * step.0, at.y),
        row_point: pt(at.x, at.y + i64::from(rows) * step.1),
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

/// `LEAF` is a 20 x 10 rectangle on layer 2. `TOP` holds a 100 x 50 plate on layer 1 with a
/// 10 x 10 via on layer 4 inside it, an L on layer 3, `LEAF` turned a right angle and mirrored,
/// `LEAF` as a 4 x 3 array, `MID` (which places `LEAF` at (100, 100)) and `HOLLOW` (two small
/// squares in the corners of a 100 x 100 box).
fn design() -> Built {
    let turned = Strans {
        reflect_x: true,
        angle_deg: 90.0,
        ..Strans::default()
    };
    build(&library(vec![
        ("LEAF", vec![rect(2, 0, 0, 20, 10)]),
        ("MID", vec![sref("LEAF", 100, 100, Strans::default())]),
        (
            "HOLLOW",
            vec![rect(5, 0, 0, 10, 10), rect(5, 90, 90, 100, 100)],
        ),
        (
            "TOP",
            vec![
                rect(1, 0, 0, 100, 50),
                rect(4, 40, 20, 50, 30),
                boundary(
                    3,
                    &[
                        (3000, 0),
                        (3030, 0),
                        (3030, 10),
                        (3010, 10),
                        (3010, 30),
                        (3000, 30),
                    ],
                ),
                sref("LEAF", 1000, 0, turned),
                aref("LEAF", pt(2000, 0), 4, 3, (30, 20)),
                sref("MID", 5000, 0, Strans::default()),
                sref("HOLLOW", 6000, 0, Strans::default()),
            ],
        ),
    ]))
}

fn at(top: CellId, x: i64, y: i64) -> Pick {
    Pick {
        top,
        at: pt(x, y),
        tolerance: 0,
        depth: u32::MAX,
        layers: LayerFilter::All,
    }
}

fn run(idx: &Index, pick: &Pick) -> Picked {
    run_with(idx, pick, &QueryOptions::default())
}

fn run_with(idx: &Index, pick: &Pick, opts: &QueryOptions) -> Picked {
    idx.pick(pick, opts, QueryContext::default()).unwrap()
}

fn key(layer: u64) -> LayerKey {
    LayerKey { layer, datatype: 0 }
}

fn layer_of(hit: &PickHit) -> Option<LayerKey> {
    match &hit.target {
        Target::Shape { key, .. } => Some(*key),
        Target::Placement => None,
    }
}

fn names(idx: &Index, hit: &PickHit) -> Vec<String> {
    hit.path
        .iter()
        .map(|s| idx.cell(s.cell).unwrap().name.to_string())
        .collect()
}

fn r(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: pt(x0, y0),
        max: pt(x1, y1),
    }
}

#[test]
fn a_shape_of_the_top_is_picked_with_its_layer_and_area() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let got = run(&b.idx, &at(top, 10, 10));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    let hit = &got.hits[0];
    assert_eq!(layer_of(hit), Some(key(1)));
    assert!(
        hit.path.is_empty(),
        "the top's own shape has no placements above it"
    );
    assert_eq!(hit.cell(top), top);
    assert_eq!(hit.bbox, r(0, 0, 100, 50));
    assert_eq!(hit.area(), 5000.0);
    assert_eq!(hit.distance, 0);
    assert!(!got.truncated);
}

#[test]
fn empty_space_picks_nothing() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    for (x, y) in [(500, 500), (200, 25), (-10, -10)] {
        let got = run(&b.idx, &at(top, x, y));
        assert!(got.hits.is_empty(), "at ({x}, {y}): {got:?}");
    }
}

#[test]
fn the_smaller_shape_comes_first_where_two_overlap() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let got = run(&b.idx, &at(top, 45, 25));
    let layers: Vec<_> = got.hits.iter().map(layer_of).collect();
    assert_eq!(layers, [Some(key(4)), Some(key(1))]);
}

#[test]
fn a_polygon_is_hit_inside_its_outline_and_not_inside_its_box() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let got = run(&b.idx, &at(top, 3020, 20));
    assert!(got.hits.is_empty(), "the notch of the L: {got:?}");
    let got = run(&b.idx, &at(top, 3005, 25));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    assert_eq!(layer_of(&got.hits[0]), Some(key(3)));
    // 30 x 10 plus 10 x 20.
    assert_eq!(got.hits[0].area(), 500.0);
    // On the outline counts as inside.
    let got = run(&b.idx, &at(top, 3010, 20));
    assert_eq!(got.hits.len(), 1, "{got:?}");
}

#[test]
fn a_ring_wound_twice_round_a_square_is_empty_inside_as_it_is_drawn() {
    // Drawing and booleans read a polygon's inside by the even-odd rule: a ring that goes twice
    // round a square encloses nothing, and the middle of a five-pointed star is a hole.
    let twice = [(0, 0), (10, 0), (10, 10), (0, 10)].repeat(2);
    let star = [(50, 0), (80, 90), (0, 35), (100, 35), (20, 90)];
    let b = build(&library(vec![(
        "TOP",
        vec![boundary(1, &twice), boundary(2, &star)],
    )]));
    let top = b.idx.cell_by_name("TOP").unwrap();
    let got = run(&b.idx, &at(top, 5, 5));
    assert!(got.hits.is_empty(), "inside the doubled square: {got:?}");
    let got = run(&b.idx, &at(top, 50, 50));
    assert!(got.hits.is_empty(), "the star's middle: {got:?}");
    let got = run(&b.idx, &at(top, 50, 10));
    assert_eq!(got.hits.len(), 1, "a point of the star: {got:?}");
    let got = run(&b.idx, &at(top, 10, 0));
    assert_eq!(
        got.hits.len(),
        1,
        "on the doubled square's outline: {got:?}"
    );
}

#[test]
fn the_tolerance_reaches_past_the_outline() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let near = Pick {
        tolerance: 10,
        ..at(top, 105, 25)
    };
    let got = run(&b.idx, &near);
    assert_eq!(got.hits.len(), 1, "{got:?}");
    assert_eq!(got.hits[0].distance, 5);
    let short = Pick {
        tolerance: 4,
        ..near
    };
    assert!(run(&b.idx, &short).hits.is_empty());
}

#[test]
fn a_shape_in_a_placed_cell_has_the_placement_and_its_transform() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let leaf = b.idx.cell_by_name("LEAF").unwrap();
    // Mirrored and turned, LEAF's 20 x 10 stands up: (1000, 0) to (1010, 20). Unturned it would
    // not reach (1005, 15).
    let got = run(&b.idx, &at(top, 1005, 15));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    let hit = &got.hits[0];
    assert_eq!(layer_of(hit), Some(key(2)));
    assert_eq!(names(&b.idx, hit), ["LEAF"]);
    assert_eq!(hit.cell(top), leaf);
    let step = &hit.path[0];
    assert_eq!((step.parent, step.copy), (top, RepCopy::Single));
    assert!(step.transform.mirror_x);
    assert_eq!(step.transform.rotation_deg, 90.0);
    assert_eq!((step.transform.dx, step.transform.dy), (1000.0, 0.0));
    assert_eq!(hit.bbox, r(1000, 0, 1010, 20));
    assert_eq!(hit.area(), 200.0);
}

#[test]
fn a_copy_of_an_array_is_named_by_its_column_and_row() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    // Copy (2, 1) sits at (2060, 20).
    let got = run(&b.idx, &at(top, 2070, 25));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    let step = &got.hits[0].path[0];
    assert_eq!(step.copy, RepCopy::Grid { col: 2, row: 1 });
    assert_eq!((step.transform.dx, step.transform.dy), (2060.0, 20.0));
    assert_eq!(got.hits[0].bbox, r(2060, 20, 2080, 30));
}

#[test]
fn a_shape_two_levels_down_has_both_placements() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let mid = b.idx.cell_by_name("MID").unwrap();
    let got = run(&b.idx, &at(top, 5105, 105));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    let hit = &got.hits[0];
    assert_eq!(names(&b.idx, hit), ["MID", "LEAF"]);
    assert_eq!(hit.path[1].parent, mid);
    assert_eq!(
        (hit.path[1].transform.dx, hit.path[1].transform.dy),
        (5100.0, 100.0)
    );
}

#[test]
fn at_the_depth_limit_a_placement_is_picked_as_its_box() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let mid = b.idx.cell_by_name("MID").unwrap();
    let shallow = Pick {
        depth: 0,
        ..at(top, 5105, 105)
    };
    let got = run(&b.idx, &shallow);
    assert_eq!(got.hits.len(), 1, "{got:?}");
    let hit = &got.hits[0];
    assert_eq!(hit.target, Target::Placement);
    assert_eq!(hit.cell(top), mid);
    assert_eq!(hit.bbox, r(5100, 100, 5120, 110));
}

#[test]
fn a_placement_with_nothing_under_the_point_is_picked_as_its_box() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let hollow = b.idx.cell_by_name("HOLLOW").unwrap();
    let got = run(&b.idx, &at(top, 6050, 50));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    assert_eq!(got.hits[0].target, Target::Placement);
    assert_eq!(got.hits[0].cell(top), hollow);
    assert_eq!(got.hits[0].bbox, r(6000, 0, 6100, 100));
}

#[test]
fn only_the_layers_asked_for_are_picked() {
    let b = design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let other = Pick {
        layers: LayerFilter::Only(vec![key(2)]),
        ..at(top, 10, 10)
    };
    assert!(run(&b.idx, &other).hits.is_empty());
}

#[test]
fn a_huge_array_is_not_walked() {
    let b = build(&library(vec![
        ("LEAF", vec![rect(2, 0, 0, 20, 10)]),
        (
            "TOP",
            vec![aref("LEAF", pt(0, 0), 30_000, 30_000, (30, 20))],
        ),
    ]));
    let top = b.idx.cell_by_name("TOP").unwrap();
    let (col, row) = (12_345, 23_456);
    let got = run(&b.idx, &at(top, col * 30 + 5, row * 20 + 5));
    assert_eq!(got.hits.len(), 1, "{got:?}");
    assert_eq!(
        got.hits[0].path[0].copy,
        RepCopy::Grid {
            col: col as u64,
            row: row as u64
        }
    );
    // The placement and the one copy its index range holds, of 900 million.
    assert!(got.tested <= 4, "{} tested", got.tested);
}

#[test]
fn placements_past_the_budget_stop_the_pick() {
    let n = 5_000;
    let stacked: Vec<Element> = (0..n)
        .map(|_| sref("LEAF", 0, 0, Strans::default()))
        .collect();
    let b = build(&library(vec![
        ("LEAF", vec![rect(2, 0, 0, 20, 10)]),
        ("TOP", stacked),
    ]));
    let top = b.idx.cell_by_name("TOP").unwrap();
    let pick = at(top, 5, 5);
    let all = run(&b.idx, &pick);
    assert_eq!(all.hits.len(), n);
    assert!(!all.truncated);
    let budget = 100;
    let opts = QueryOptions {
        max_instances: budget,
        ..QueryOptions::default()
    };
    let started = Instant::now();
    let some = run_with(&b.idx, &pick, &opts);
    assert!(some.truncated);
    assert!(some.tested <= budget, "{} tested", some.tested);
    assert!(
        !some.hits.is_empty() && some.hits.len() as u64 <= budget,
        "{}",
        some.hits.len()
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

// ---------------------------------------------------------------------------------------
// Against a flat query.
// ---------------------------------------------------------------------------------------

type Found = Vec<(LayerKey, Vec<Point>)>;

/// Whether `p` is inside `pts` or on its outline, by counting the edges a ray to the right
/// crosses (even-odd), in integers.
fn crossed(pts: &[Point], p: Point) -> bool {
    let n = pts.len();
    let mut inside = false;
    for i in 0..n {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let (ax, ay, bx, by) = (
            i128::from(a.x),
            i128::from(a.y),
            i128::from(b.x),
            i128::from(b.y),
        );
        let (px, py) = (i128::from(p.x), i128::from(p.y));
        let cross = (bx - ax) * (py - ay) - (by - ay) * (px - ax);
        if cross == 0
            && ax.min(bx) <= px
            && px <= ax.max(bx)
            && ay.min(by) <= py
            && py <= ay.max(by)
        {
            return true;
        }
        if (ay > py) != (by > py) {
            // The crossing's x is ax + (py - ay) (bx - ax) / (by - ay); it is right of p when
            // that passes px.
            let lhs = (px - ax) * (by - ay);
            let rhs = (py - ay) * (bx - ax);
            if (by > ay && lhs < rhs) || (by < ay && lhs > rhs) {
                inside = !inside;
            }
        }
    }
    inside
}

/// Whether the polygon `pts` comes within `k` of `p`: `p` is in it, or the square of its
/// distance to an edge is at most `k` squared, worked out exactly.
fn within(pts: &[Point], p: Point, k: u64) -> bool {
    if crossed(pts, p) {
        return true;
    }
    let k2 = i128::from(k) * i128::from(k);
    let (px, py) = (i128::from(p.x), i128::from(p.y));
    (0..pts.len()).any(|i| {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        let (ax, ay) = (i128::from(a.x), i128::from(a.y));
        let (dx, dy) = (i128::from(b.x) - ax, i128::from(b.y) - ay);
        let (wx, wy) = (px - ax, py - ay);
        let dot = wx * dx + wy * dy;
        let len2 = dx * dx + dy * dy;
        if dot <= 0 || len2 == 0 {
            wx * wx + wy * wy <= k2
        } else if dot >= len2 {
            let (vx, vy) = (wx - dx, wy - dy);
            vx * vx + vy * vy <= k2
        } else {
            let cross = dx * wy - dy * wx;
            cross * cross <= k2 * len2
        }
    })
}

/// The polygons of `q`'s answer that come within `k` of `p`, sorted.
fn near(idx: &Index, q: &Query, p: Point, k: u64) -> Found {
    let mut out = Vec::new();
    idx.query(q, &QueryOptions::default(), &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            for i in 0..b.starts.len().saturating_sub(1) {
                let pts = &b.points[b.starts[i] as usize..b.starts[i + 1] as usize];
                if within(pts, p, k) {
                    out.push((b.key, pts.to_vec()));
                }
            }
        }
        Control::Continue
    })
    .unwrap();
    out.sort();
    out
}

/// What a flat query of a box about `p` puts within `k` of it.
fn flat_near(idx: &Index, top: CellId, p: Point, k: u64) -> Found {
    let k1 = k as i64 + 1;
    let q = Query {
        region: Some(r(p.x - k1, p.y - k1, p.x + k1, p.y + k1)),
        texts: false,
        ..Query::flat(top)
    };
    near(idx, &q, p, k)
}

/// The shapes the pick found, sorted as [`flat_near`] is.
fn shapes_of(got: &Picked) -> Found {
    let mut out: Found = got
        .hits
        .iter()
        .filter_map(|h| match &h.target {
            Target::Shape { key, polygon } => Some((*key, polygon.points.clone())),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// Holds a pick at `p` with tolerance `k` to a flat query, and each hit's path to the geometry:
/// a shape is one of its cell's own polygons moved by the last step's transform, a placement's
/// box comes within `k` and its cell holds nothing that does, and every step's parent is the
/// cell of the step before. How many hits of each kind, and the longest path.
fn check_against_flat(
    idx: &Index,
    top: CellId,
    p: Point,
    k: u64,
    ctx: QueryContext<'_>,
) -> (usize, usize, usize) {
    let pick = Pick {
        tolerance: k,
        ..at(top, p.x, p.y)
    };
    let got = idx.pick(&pick, &QueryOptions::default(), ctx).unwrap();
    assert!(!got.truncated && !got.cancelled, "at {p:?}");
    assert_eq!(
        shapes_of(&got),
        flat_near(idx, top, p, k),
        "at {p:?} within {k}"
    );
    let k1 = k as i64 + 1;
    let region = Some(r(p.x - k1, p.y - k1, p.x + k1, p.y + k1));
    let (mut shapes, mut placements, mut longest) = (0, 0, 0);
    for h in &got.hits {
        longest = longest.max(h.path.len());
        let mut parent = top;
        for s in &h.path {
            assert_eq!(s.parent, parent, "at {p:?}: {h:?}");
            parent = s.cell;
        }
        let t = h.path.last().map_or(Transform::IDENTITY, |s| s.transform);
        match &h.target {
            Target::Shape { key, polygon } => {
                shapes += 1;
                let own = Query {
                    transform: t,
                    region,
                    depth: 0,
                    texts: false,
                    ..Query::flat(h.cell(top))
                };
                assert!(
                    near(idx, &own, p, k).contains(&(*key, polygon.points.clone())),
                    "at {p:?}: {h:?} is not its cell's own, moved by {t:?}"
                );
                let bbox = Rect::bounding(polygon.points.iter().copied()).unwrap();
                assert_eq!(h.bbox, bbox);
                let area2 = Polygon {
                    points: polygon.points.clone(),
                }
                .area2()
                .unsigned_abs();
                assert_eq!(h.area2, area2);
            }
            Target::Placement => {
                placements += 1;
                let b = h.bbox;
                let corners = [b.min, pt(b.max.x, b.min.y), b.max, pt(b.min.x, b.max.y)];
                assert!(within(&corners, p, k), "at {p:?}: {h:?}");
                let inside = Query {
                    transform: t,
                    region,
                    texts: false,
                    ..Query::flat(h.cell(top))
                };
                assert!(near(idx, &inside, p, k).is_empty(), "at {p:?}: {h:?}");
            }
        }
    }
    (shapes, placements, longest)
}

/// An array of `name` under `strans`, `cols` by `rows` at the steps given, in the parent's
/// coordinates.
fn aref_turned(
    name: &str,
    at: Point,
    strans: Strans,
    (cols, rows): (u16, u16),
    col_step: (i64, i64),
    row_step: (i64, i64),
) -> Element {
    let (c, rw) = (i64::from(cols), i64::from(rows));
    Element::Aref(Aref {
        sname: name.into(),
        strans,
        cols,
        rows,
        origin: at,
        col_point: pt(at.x + c * col_step.0, at.y + c * col_step.1),
        row_point: pt(at.x + rw * row_step.0, at.y + rw * row_step.1),
        properties: vec![],
    })
}

fn strans(reflect_x: bool, angle_deg: f64, mag: f64) -> Strans {
    Strans {
        reflect_x,
        angle_deg,
        mag,
        ..Strans::default()
    }
}

/// Mirrored, turned and magnified placements and arrays three deep, some off the right angles
/// and by a magnification that is not whole, over polygons that are not rectangles.
fn turned_design() -> Built {
    build(&library(vec![
        (
            "LEAF",
            vec![
                rect(2, 0, 0, 20, 10),
                boundary(
                    3,
                    &[(0, 20), (30, 20), (30, 30), (10, 30), (10, 50), (0, 50)],
                ),
                boundary(4, &[(40, 0), (70, 0), (40, 25)]),
            ],
        ),
        (
            "ARR",
            vec![
                aref_turned(
                    "LEAF",
                    pt(0, 0),
                    strans(true, 90.0, 1.0),
                    (3, 2),
                    (80, 0),
                    (0, 90),
                ),
                rect(5, -10, -10, 300, 200),
            ],
        ),
        (
            "MID",
            vec![
                sref("ARR", 500, 300, strans(false, 270.0, 2.0)),
                sref("LEAF", 0, 0, strans(true, 180.0, 3.0)),
            ],
        ),
        (
            "TOP",
            vec![
                sref("MID", 10_000, 0, strans(true, 90.0, 1.0)),
                aref_turned(
                    "MID",
                    pt(-5_000, -5_000),
                    strans(false, 180.0, 1.0),
                    (2, 2),
                    (3_000, 500),
                    (-400, 3_000),
                ),
                sref("LEAF", -20_000, 0, strans(false, 0.0, 1.0)),
                sref("LEAF", 30_000, 0, strans(false, 45.0, 1.0)),
                sref("MID", 50_000, 7, strans(true, 30.0, 1.5)),
            ],
        ),
    ]))
}

/// Points on, beside and inside every polygon of `top`'s flat answer.
fn probes(idx: &Index, top: CellId) -> Vec<Point> {
    let mut out = Vec::new();
    idx.query(
        &Query::flat(top),
        &QueryOptions::default(),
        &mut |e: QueryEvent| {
            if let QueryEvent::Shapes(b) = e {
                for k in 0..b.starts.len().saturating_sub(1) {
                    let pts = &b.points[b.starts[k] as usize..b.starts[k + 1] as usize];
                    let bb = Rect::bounding(pts.iter().copied()).unwrap();
                    out.push(pt((bb.min.x + bb.max.x) / 2, (bb.min.y + bb.max.y) / 2));
                    for (i, &a) in pts.iter().enumerate() {
                        let b = pts[(i + 1) % pts.len()];
                        out.push(a);
                        out.push(pt((a.x + b.x) / 2, (a.y + b.y) / 2));
                        for (dx, dy) in [
                            (1, 1),
                            (-1, -1),
                            (1, -1),
                            (-1, 1),
                            (-1, 0),
                            (1, 0),
                            (-7, 0),
                            (9, 0),
                        ] {
                            out.push(pt(a.x + dx, a.y + dy));
                        }
                    }
                }
            }
            Control::Continue
        },
    )
    .unwrap();
    out
}

#[test]
fn every_pick_agrees_with_a_flat_query_through_turned_and_magnified_arrays() {
    let b = turned_design();
    let top = b.idx.cell_by_name("TOP").unwrap();
    let points = probes(&b.idx, top);
    let (mut shapes, mut placements, mut longest) = (0, 0, 0);
    for k in [0, 3, 25] {
        for p in &points {
            let (s, pl, l) = check_against_flat(&b.idx, top, *p, k, QueryContext::default());
            shapes += s;
            placements += pl;
            longest = longest.max(l);
        }
    }
    assert!(
        shapes > points.len(),
        "{shapes} shapes over {} points",
        points.len()
    );
    assert!(placements > 0);
    assert_eq!(longest, 3);
}

/// Picks over a real layout named by `RECTILIS_PICK_FILE` held to a flat query, with how long
/// they took: a check to run by hand, not a gate.
#[test]
#[ignore = "needs RECTILIS_PICK_FILE"]
fn picks_agree_with_a_flat_query_on_a_real_layout() {
    let file = std::path::PathBuf::from(std::env::var("RECTILIS_PICK_FILE").unwrap());
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let started = Instant::now();
    let (idx, _) = open_or_build(
        &file,
        Some(&dir.path().join("real.rctidx")),
        &IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    eprintln!("index built in {:?}", started.elapsed());
    let tops = idx.top_cells();
    let top = *tops
        .iter()
        .max_by_key(|&&t| idx.cell(t).unwrap().bbox.map_or(0, |b| b.area()))
        .unwrap();
    let info = idx.cell(top).unwrap();
    let bbox = info.bbox.unwrap();
    eprintln!("top {} {:?}, {} cells", info.name, bbox, idx.cell_count());

    // Arrays anywhere in the layout.
    let mut arrays = Vec::new();
    for c in 0..idx.cell_count() {
        let id = CellId(c);
        let q = Query {
            form: rectilis_index::query::ResultForm::Hierarchical,
            depth: 0,
            texts: false,
            ..Query::flat(id)
        };
        idx.query(&q, &QueryOptions::default(), &mut |e: QueryEvent| {
            if let QueryEvent::Instances(v) = e {
                for h in v {
                    if let Some(rep) = h.rep {
                        arrays.push((id, h.cell, h.placement, rep));
                    }
                }
            }
            Control::Continue
        })
        .unwrap();
    }
    eprintln!("{} placements with a repetition", arrays.len());

    // Random points over the top's box, then the middles of polygons near its centre.
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n.max(1)
    };
    let (w, h) = (bbox.width(), bbox.height());
    let mut points: Vec<Point> = (0..300)
        .map(|_| pt(bbox.min.x + next(w) as i64, bbox.min.y + next(h) as i64))
        .collect();
    let c = pt((bbox.min.x + bbox.max.x) / 2, (bbox.min.y + bbox.max.y) / 2);
    let window = Query {
        region: Some(r(c.x - 2_000, c.y - 2_000, c.x + 2_000, c.y + 2_000)),
        texts: false,
        ..Query::flat(top)
    };
    let mut middles = Vec::new();
    idx.query(&window, &QueryOptions::default(), &mut |e: QueryEvent| {
        if let QueryEvent::Shapes(b) = e {
            for k in 0..b.starts.len().saturating_sub(1) {
                let pts = &b.points[b.starts[k] as usize..b.starts[k + 1] as usize];
                let bb = Rect::bounding(pts.iter().copied()).unwrap();
                let m = pt((bb.min.x + bb.max.x) / 2, (bb.min.y + bb.max.y) / 2);
                if crossed(pts, m) {
                    middles.push(m);
                }
            }
        }
        Control::Continue
    })
    .unwrap();
    middles.truncate(200);
    points.extend(&middles);
    // Outside the top's box, where nothing is.
    let outside = [
        pt(bbox.min.x - 1_000, bbox.min.y - 1_000),
        pt(bbox.max.x + 1_000, c.y),
        pt(c.x, bbox.max.y + 50),
    ];
    points.extend(outside);

    let cache = rectilis_index::qcache::QueryCache::new(256 << 20);
    // Hits by the length of their path, shapes then placements.
    let mut by_depth = std::collections::BTreeMap::<usize, (usize, usize)>::new();
    let (mut empty, mut copies) = (0, 0);
    let mut cold = Vec::new();
    let mut warm = Vec::new();
    for p in &points {
        for k in [5, 150] {
            check_against_flat(&idx, top, *p, k, QueryContext::default());
        }
        check_against_flat(&idx, top, *p, 0, QueryContext::default());
        let pick = at(top, p.x, p.y);
        let t = Instant::now();
        let got = idx
            .pick(&pick, &QueryOptions::default(), QueryContext::default())
            .unwrap();
        cold.push(t.elapsed());
        let ctx = QueryContext {
            cache: Some(&cache),
            cancel: None,
            hidden: None,
            context: None,
        };
        let t = Instant::now();
        let again = idx.pick(&pick, &QueryOptions::default(), ctx).unwrap();
        warm.push(t.elapsed());
        assert_eq!(got, again);
        if got.hits.is_empty() {
            empty += 1;
        }
        for h in &got.hits {
            let e = by_depth.entry(h.path.len()).or_default();
            match h.target {
                Target::Shape { .. } => e.0 += 1,
                Target::Placement => e.1 += 1,
            }
            if e.0 + e.1 == 1 {
                eprintln!(
                    "first hit {} deep, at {p:?}: {:?} in {:?}, box {:?}, area {}",
                    h.path.len(),
                    layer_of(h),
                    names(&idx, h),
                    h.bbox,
                    h.area()
                );
            }
            if h.path
                .iter()
                .any(|s| !matches!(s.copy, RepCopy::Single | RepCopy::Grid { col: 0, row: 0 }))
            {
                copies += 1;
            }
        }
    }
    for p in outside {
        assert!(
            idx.pick(
                &at(top, p.x, p.y),
                &QueryOptions::default(),
                QueryContext::default()
            )
            .unwrap()
            .hits
            .is_empty()
        );
    }
    let stats = |v: &mut Vec<Duration>| {
        v.sort();
        (v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1])
    };
    eprintln!(
        "{} points ({} middles of polygons, {} outside): {empty} with nothing; hits by path \
         length (shapes, placements) {by_depth:?}; {copies} through a copy past the first",
        points.len(),
        middles.len(),
        outside.len()
    );
    // The tolerance of three pixels of a 640-pixel window fitted to the top, where a click on a
    // layout shown whole lands.
    let fitted = 3 * w.max(h) / 640;
    let mut wide = Vec::new();
    let mut most = 0;
    let mut truncated = 0;
    for p in points.iter().take(40) {
        let pick = Pick {
            tolerance: fitted,
            ..at(top, p.x, p.y)
        };
        let t = Instant::now();
        let got = idx
            .pick(&pick, &QueryOptions::default(), QueryContext::default())
            .unwrap();
        wide.push(t.elapsed());
        most = most.max(got.hits.len());
        truncated += usize::from(got.truncated);
    }
    eprintln!(
        "pick within {fitted} (the whole top in 640 pixels), median/p95/max: {:?}, at most {most} \
         hits, {truncated} of 40 truncated",
        stats(&mut wide)
    );
    eprintln!(
        "pick without a cache, median/p95/max: {:?}",
        stats(&mut cold)
    );
    eprintln!(
        "pick with a shared cache, median/p95/max: {:?}",
        stats(&mut warm)
    );
}
