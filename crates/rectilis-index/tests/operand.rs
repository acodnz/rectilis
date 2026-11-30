// SPDX-License-Identifier: MIT OR Apache-2.0
//! Derived layers as rule operands, held to a raster oracle.
//!
//! The oracle shares nothing with the engine: it holds a layer as one flag per unit cell, works
//! out each operand cell by cell with sizing done by a box sweep, applies the rule cell by cell,
//! and reads each finding's rings by parity. The walk at every region side must give what it
//! gives.

use std::collections::BTreeSet;

use rectilis_geom::{Point, Rect};
use rectilis_index::findings::{Finding, Operand, Rule, Walk};
use rectilis_index::model::LayerKey;

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

fn layer(n: u64) -> LayerKey {
    LayerKey {
        layer: n,
        datatype: 0,
    }
}

fn drawn(n: u64) -> Operand {
    Operand::Drawn(layer(n))
}

fn boxed(op: Operand) -> Box<Operand> {
    Box::new(op)
}

/// One cell named TOP holding `elements`, written as OASIS and indexed.
fn built(elements: Vec<rectilis_oasis::Element>) -> (tempfile::TempDir, rectilis_index::Index) {
    let lib = rectilis_oasis::OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![rectilis_oasis::Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = rectilis_oasis::WriteOptions {
        names: rectilis_oasis::NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: rectilis_oasis::Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    rectilis_oasis::write_oasis(&lib, &options, &mut bytes).unwrap();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.oas");
    std::fs::write(&src, &bytes).unwrap();
    let (index, _) = rectilis_index::open_or_build(
        &src,
        None,
        &rectilis_index::build::IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    (dir, index)
}

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> rectilis_oasis::Element {
    rectilis_oasis::Element::Rectangle(rectilis_oasis::Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn walked(index: &rectilis_index::Index, measure: &Rule, side: u64, over: Rect) -> Vec<Finding> {
    let top = index.cell_by_name("TOP").unwrap();
    let walk = Walk {
        rule: "R.1".into(),
        measure: measure.clone(),
        region_side: side,
    };
    let mut found = Vec::new();
    rectilis_index::findings::walk(index, top, &walk, over, &mut |f| {
        found.push(f.clone());
        rectilis_index::model::Control::Continue
    })
    .expect("the walk");
    found
}

/// Every finding of `measure` in a check with no area given, so over the area the check chooses.
fn checked(index: &rectilis_index::Index, measure: &Rule, side: u64) -> Vec<Finding> {
    let top = index.cell_by_name("TOP").unwrap();
    let walk = Walk {
        rule: "R.1".into(),
        measure: measure.clone(),
        region_side: side,
    };
    let mut found = Vec::new();
    rectilis_index::findings::check(index, top, &[walk], None, &mut |_, f| {
        found.push(f.clone());
        rectilis_index::model::Control::Continue
    })
    .expect("the check");
    found
}

// ---------------------------------------------------------------------------------------
// What an operand is and how far it reaches.
// ---------------------------------------------------------------------------------------

/// A boolean adds nothing, a sizing by `d` adds `d` and an opening by `b` adds `2b`; along a path
/// the reaches add, and over the branches the largest counts.
#[test]
fn an_operands_reach_adds_along_a_path_and_the_largest_branch_counts() {
    assert_eq!(drawn(1).reach(), 0);
    assert_eq!(Operand::And(boxed(drawn(1)), boxed(drawn(2))).reach(), 0);
    assert_eq!(Operand::Grown(boxed(drawn(1)), 7).reach(), 7);
    assert_eq!(Operand::Shrunk(boxed(drawn(1)), 4).reach(), 4);
    assert_eq!(Operand::Opened(boxed(drawn(1)), 3).reach(), 6);
    let deep = Operand::Xor(
        boxed(Operand::Grown(
            boxed(Operand::Shrunk(boxed(drawn(1)), 2)),
            3,
        )),
        boxed(Operand::Not(
            boxed(Operand::Opened(boxed(drawn(2)), 1)),
            boxed(drawn(3)),
        )),
    );
    assert_eq!(
        deep.reach(),
        5,
        "2 + 3 on one branch against 2 on the other"
    );
    assert_eq!(deep.layers(), vec![layer(1), layer(2), layer(3)]);
}

/// The rule's reach is the measure's and the operand's added, and over two operands the larger;
/// its layers are the drawn leaves, each once, in the order they are first met.
#[test]
fn a_rules_reach_is_its_measures_plus_its_operands() {
    let grown = Operand::Grown(boxed(drawn(1)), 5);
    assert_eq!(
        Rule::Width {
            key: grown.clone(),
            width: 10
        }
        .reach(),
        15
    );
    assert_eq!(
        Rule::Perimeter {
            key: grown.clone(),
            perimeter: 21
        }
        .reach(),
        16
    );
    let enclosure = Rule::Enclosure {
        key: Operand::And(boxed(drawn(1)), boxed(drawn(2))),
        by: Operand::Opened(boxed(Operand::Or(boxed(drawn(2)), boxed(drawn(3)))), 4),
        enclosure: 3,
    };
    assert_eq!(enclosure.reach(), 11);
    assert_eq!(enclosure.layers(), vec![layer(1), layer(2), layer(3)]);
}

/// A drawn operand names the rule the way a layer always did, and a derived one says what it is
/// made of, so two rules on different derived layers never share a name.
#[test]
fn a_rule_on_a_derived_layer_names_what_it_is_made_of() {
    assert_eq!(
        Rule::Space {
            key: drawn(1),
            space: 50
        }
        .name(),
        "space 1/0:50"
    );
    let gate = Operand::And(boxed(drawn(5)), boxed(Operand::Grown(boxed(drawn(2)), 3)));
    assert_eq!(
        Rule::Width {
            key: gate,
            width: 60
        }
        .name(),
        "width (5/0 and (2/0 grown 3)):60"
    );
    assert_eq!(
        Rule::Enclosure {
            key: Operand::Opened(boxed(drawn(1)), 2),
            by: Operand::Not(boxed(drawn(3)), boxed(Operand::Shrunk(boxed(drawn(4)), 1))),
            enclosure: 30
        }
        .name(),
        "enclosure (1/0 opened 2) in (3/0 not (4/0 shrunk 1)):30"
    );
}

/// The measure's own distance, and not the reach the operand adds to it, is what a rule too small
/// to report anything is refused by.
#[test]
fn a_rule_too_small_is_refused_by_its_own_distance_whatever_its_operand() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 10, 10)]);
    let top = index.cell_by_name("TOP").unwrap();
    let walk = Walk {
        rule: "R.1".into(),
        measure: Rule::Space {
            key: Operand::Grown(boxed(drawn(1)), 10),
            space: 1,
        },
        region_side: 0,
    };
    let refused =
        rectilis_index::findings::walk(&index, top, &walk, rect(0, 0, 10, 10), &mut |_| {
            rectilis_index::model::Control::Continue
        });
    assert!(
        matches!(
            refused,
            Err(rectilis_index::findings::WalkError::RuleTooSmall(1))
        ),
        "{refused:?}"
    );
}

/// A grown operand is read with its own reach added to the measure's.
///
/// Two bars 4 wide with 17 between them, grown by 6, leave a gap of 5: under a spacing of 6. A
/// region beside the gap whose halo is only the measure's reach misses one bar, and the gap it
/// sees against the edge of its world is wide enough, so the walk reported nothing there.
#[test]
fn a_grown_operand_is_read_with_its_own_reach() {
    let (_dir, index) = built(vec![
        rectangle(1, 0, 0, 4, 200),
        rectangle(1, 21, 0, 4, 200),
    ]);
    let measure = Rule::Space {
        key: Operand::Grown(boxed(drawn(1)), 6),
        space: 6,
    };
    let over = rect(0, 0, 40, 200);
    for side in [7, 13, 1 << 40] {
        let found = walked(&index, &measure, side, over);
        let boxes: Vec<Option<Rect>> = found.iter().map(Finding::bbox).collect();
        assert_eq!(
            boxes,
            vec![Some(rect(10, 0, 15, 200))],
            "the gap between the grown bars, at a side of {side}"
        );
    }
}

/// A check given no area reads past the cell's box by what the operands add, since a grown layer
/// is wider than the drawn one it is grown from.
///
/// A bar 1 wide and 30 long, grown by 5, is 11 wide: under a width of 20 everywhere, so the whole
/// grown bar is the finding. Checked over the cell's box alone, the finding was cut to the drawn
/// bar.
#[test]
fn a_check_with_no_area_reports_a_grown_operand_past_the_cells_box() {
    let (_dir, index) = built(vec![rectangle(1, 0, 0, 1, 30)]);
    let measure = Rule::Width {
        key: Operand::Grown(boxed(drawn(1)), 5),
        width: 20,
    };
    let top = index.cell_by_name("TOP").unwrap();
    let walk = Walk {
        rule: "R.1".into(),
        measure: measure.clone(),
        region_side: 0,
    };
    assert_eq!(
        rectilis_index::findings::area(&index, top, &[walk], None).unwrap(),
        rect(-5, -5, 6, 35),
        "the cell's box grown by the operand's reach"
    );
    for side in [7, 13, 1 << 40] {
        let boxes: Vec<Option<Rect>> = checked(&index, &measure, side)
            .iter()
            .map(Finding::bbox)
            .collect();
        assert_eq!(
            boxes,
            vec![Some(rect(-5, -5, 6, 35))],
            "the whole grown bar, at a side of {side}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// The raster oracle.
// ---------------------------------------------------------------------------------------

/// The oracle's grid: cells `LO..LO + N` in both axes, wide enough round the layout that nothing
/// a rule here can reach is near its border.
const LO: i64 = -40;
const N: i64 = 144;

/// A layer as one flag per unit cell, the cell at `(x, y)` covering `x..x + 1` by `y..y + 1`.
#[derive(Clone, PartialEq, Eq)]
struct Raster(Vec<bool>);

impl Raster {
    fn empty() -> Raster {
        Raster(vec![false; (N * N) as usize])
    }

    fn at(&self, x: i64, y: i64) -> bool {
        let (i, j) = (x - LO, y - LO);
        (0..N).contains(&i) && (0..N).contains(&j) && self.0[(j * N + i) as usize]
    }

    fn set(&mut self, x: i64, y: i64) {
        self.0[((y - LO) * N + (x - LO)) as usize] = true;
    }

    fn cells(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        (LO..LO + N)
            .flat_map(|y| (LO..LO + N).map(move |x| (x, y)))
            .filter(|&(x, y)| self.at(x, y))
    }

    fn map(&self, f: impl Fn(i64, i64) -> bool) -> Raster {
        let mut out = Raster::empty();
        for y in LO..LO + N {
            for x in LO..LO + N {
                if f(x, y) {
                    out.set(x, y);
                }
            }
        }
        out
    }

    fn pointwise(&self, other: &Raster, f: impl Fn(bool, bool) -> bool) -> Raster {
        self.map(|x, y| f(self.at(x, y), other.at(x, y)))
    }

    /// Every cell with a covered cell within `d` in both axes: the box sweep for growing.
    fn grown(&self, d: i64) -> Raster {
        self.map(|x, y| (-d..=d).any(|dy| (-d..=d).any(|dx| self.at(x + dx, y + dy))))
    }

    /// Every cell whose cells within `d` in both axes are all covered: the box sweep for shrinking.
    fn shrunk(&self, d: i64) -> Raster {
        self.map(|x, y| (-d..=d).all(|dy| (-d..=d).all(|dx| self.at(x + dx, y + dy))))
    }

    /// The covered cells no `w` by `w` box of covered cells holds.
    fn narrower_than(&self, w: i64) -> Raster {
        let mut held = Raster::empty();
        for y in LO..LO + N - w + 1 {
            for x in LO..LO + N - w + 1 {
                if (0..w).all(|dy| (0..w).all(|dx| self.at(x + dx, y + dy))) {
                    for dy in 0..w {
                        for dx in 0..w {
                            held.set(x + dx, y + dy);
                        }
                    }
                }
            }
        }
        self.pointwise(&held, |a, b| a && !b)
    }

    /// The pieces, cells joined along an edge or at a corner, as a region's pieces are.
    fn pieces(&self) -> Vec<Vec<(i64, i64)>> {
        let mut seen = Raster::empty();
        let mut out = Vec::new();
        for (x0, y0) in self.cells() {
            if seen.at(x0, y0) {
                continue;
            }
            seen.set(x0, y0);
            let mut piece = vec![(x0, y0)];
            let mut next = 0;
            while next < piece.len() {
                let (x, y) = piece[next];
                next += 1;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let (u, v) = (x + dx, y + dy);
                        if self.at(u, v) && !seen.at(u, v) {
                            seen.set(u, v);
                            piece.push((u, v));
                        }
                    }
                }
            }
            piece.sort_unstable();
            out.push(piece);
        }
        out
    }

    /// The pieces `keep` says yes to, each whole.
    fn pieces_where(&self, keep: impl Fn(&[(i64, i64)]) -> bool) -> Raster {
        Raster::of(self.pieces().into_iter().filter(|p| keep(p)).flatten())
    }

    fn of(cells: impl IntoIterator<Item = (i64, i64)>) -> Raster {
        let mut out = Raster::empty();
        for (x, y) in cells {
            out.set(x, y);
        }
        out
    }
}

/// The drawn layers, one raster each.
fn drawn_rasters(rects: &[(u64, i64, i64, u64, u64)]) -> impl Fn(LayerKey) -> Raster + '_ {
    move |key| {
        let mut out = Raster::empty();
        for &(l, x, y, w, h) in rects {
            if l == key.layer {
                for v in y..y + h as i64 {
                    for u in x..x + w as i64 {
                        out.set(u, v);
                    }
                }
            }
        }
        out
    }
}

fn evaluated(op: &Operand, layer: &dyn Fn(LayerKey) -> Raster) -> Raster {
    let pair = |a: &Operand, b: &Operand, f: fn(bool, bool) -> bool| {
        evaluated(a, layer).pointwise(&evaluated(b, layer), f)
    };
    match op {
        Operand::Drawn(key) => layer(*key),
        Operand::And(a, b) => pair(a, b, |p, q| p && q),
        Operand::Or(a, b) => pair(a, b, |p, q| p || q),
        Operand::Not(a, b) => pair(a, b, |p, q| p && !q),
        Operand::Xor(a, b) => pair(a, b, |p, q| p != q),
        Operand::Grown(a, d) => evaluated(a, layer).grown(*d as i64),
        Operand::Shrunk(a, d) => evaluated(a, layer).shrunk(*d as i64),
        Operand::Opened(a, d) => evaluated(a, layer).shrunk(*d as i64).grown(*d as i64),
    }
}

/// Where the rule is broken, cell by cell, over the whole plane.
fn broken(rule: &Rule, layer: &dyn Fn(LayerKey) -> Raster) -> Raster {
    match rule {
        Rule::Width { key, width } => evaluated(key, layer).narrower_than(*width as i64),
        Rule::Space { key, space } => {
            let l = evaluated(key, layer);
            let cells: Vec<(i64, i64)> = l.cells().collect();
            if cells.is_empty() {
                return Raster::empty();
            }
            let s = *space as i64;
            let x0 = cells.iter().map(|c| c.0).min().unwrap() - s;
            let x1 = cells.iter().map(|c| c.0).max().unwrap() + 1 + s;
            let y0 = cells.iter().map(|c| c.1).min().unwrap() - s;
            let y1 = cells.iter().map(|c| c.1).max().unwrap() + 1 + s;
            l.map(|x, y| (x0..x1).contains(&x) && (y0..y1).contains(&y) && !l.at(x, y))
                .narrower_than(s)
        }
        Rule::Enclosure { key, by, enclosure } => evaluated(key, layer)
            .pointwise(&evaluated(by, layer).shrunk(*enclosure as i64), |a, b| {
                a && !b
            }),
        Rule::Area { key, area } => {
            evaluated(key, layer).pieces_where(|p| (p.len() as u64) < *area)
        }
        Rule::Perimeter { key, perimeter } => {
            let l = evaluated(key, layer);
            l.pieces_where(|p| {
                let edges = p
                    .iter()
                    .map(|&(x, y)| {
                        [(1, 0), (-1, 0), (0, 1), (0, -1)]
                            .iter()
                            .filter(|(dx, dy)| !l.at(x + dx, y + dy))
                            .count() as u64
                    })
                    .sum::<u64>();
                edges < *perimeter
            })
        }
        Rule::EnclosedArea { key, area } => {
            let l = evaluated(key, layer);
            let void = l.map(|x, y| !l.at(x, y));
            let border =
                |&(x, y): &(i64, i64)| x == LO || y == LO || x == LO + N - 1 || y == LO + N - 1;
            void.pieces_where(|p| !p.iter().any(border) && (p.len() as u64) < *area)
        }
    }
}

/// The cells a finding's rings go round an odd number of times, by counting the vertical edges to
/// the right of each cell's middle.
fn cells_of(finding: &Finding) -> Vec<(i64, i64)> {
    let b = finding.bbox().expect("a finding has a box");
    let uprights: Vec<(i64, i64, i64)> = finding
        .piece
        .iter()
        .flat_map(|ring| {
            let n = ring.points.len();
            (0..n).map(move |i| (ring.points[i], ring.points[(i + 1) % n]))
        })
        .filter(|(a, c)| a.x == c.x)
        .map(|(a, c)| (a.x, a.y.min(c.y), a.y.max(c.y)))
        .collect();
    let mut out = Vec::new();
    for x in b.min.x..b.max.x {
        for y in b.min.y..b.max.y {
            let (mx, my) = (2 * x + 1, 2 * y + 1);
            let crossed = uprights
                .iter()
                .filter(|&&(at, low, high)| 2 * at > mx && 2 * low < my && my < 2 * high)
                .count();
            if crossed % 2 == 1 {
                out.push((x, y));
            }
        }
    }
    out
}

/// A small generator, so the layouts are the same on every run and on every machine.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }
}

/// Rectangles on three layers in a 64 by 64 square: long thin ones that run across a region's
/// halo, and small ones that leave narrow gaps and small shapes and holes.
fn layout(rng: &mut Lcg) -> Vec<(u64, i64, i64, u64, u64)> {
    let mut out = Vec::new();
    for l in 1..=3 {
        for _ in 0..3 {
            let long = 20 + rng.below(40);
            let thin = 1 + rng.below(4);
            let (x, y) = (rng.below(64 - long) as i64, rng.below(60) as i64);
            if rng.below(2) == 0 {
                out.push((l, x, y, long, thin));
            } else {
                out.push((l, y, x, thin, long));
            }
        }
        for _ in 0..7 {
            let (w, h) = (1 + rng.below(9), 1 + rng.below(9));
            let (x, y) = (rng.below(64 - w) as i64, rng.below(64 - h) as i64);
            out.push((l, x, y, w, h));
        }
        for _ in 0..6 {
            let (w, h) = (1 + rng.below(3), 1 + rng.below(3));
            let (x, y) = (rng.below(64 - w) as i64, rng.below(64 - h) as i64);
            out.push((l, x, y, w, h));
        }
        // Frames round a small void, for the enclosed-area rule and for findings with a hole.
        for _ in 0..5 {
            let (wall, void) = (1 + rng.below(3), 1 + rng.below(6));
            let side = void + 2 * wall;
            let (x, y) = (rng.below(64 - side) as i64, rng.below(64 - side) as i64);
            let (far, inner) = ((side - wall) as i64, wall as i64);
            out.push((l, x, y, side, wall));
            out.push((l, x, y + far, side, wall));
            out.push((l, x, y + inner, wall, void));
            out.push((l, x + far, y + inner, wall, void));
        }
    }
    out
}

/// An operand of at most `depth` operations over the three layers, each sizing by 1 to 3.
fn operand(rng: &mut Lcg, depth: u32) -> Operand {
    if depth == 0 || rng.below(4) == 0 {
        return drawn(1 + rng.below(3));
    }
    let kind = rng.below(7);
    let a = boxed(operand(rng, depth - 1));
    if kind < 4 {
        let b = boxed(operand(rng, depth - 1));
        return match kind {
            0 => Operand::And(a, b),
            1 => Operand::Or(a, b),
            2 => Operand::Not(a, b),
            _ => Operand::Xor(a, b),
        };
    }
    match kind {
        4 => Operand::Grown(a, 1 + rng.below(3)),
        5 => Operand::Shrunk(a, 1 + rng.below(2)),
        _ => Operand::Opened(a, 1 + rng.below(2)),
    }
}

/// The reach of an operand, worked out here rather than asked of the engine, so a wrong reach
/// there cannot move the sides it is tested at.
fn reach_of(op: &Operand) -> u64 {
    match op {
        Operand::Drawn(_) => 0,
        Operand::And(a, b) | Operand::Or(a, b) | Operand::Not(a, b) | Operand::Xor(a, b) => {
            reach_of(a).max(reach_of(b))
        }
        Operand::Grown(a, d) | Operand::Shrunk(a, d) => reach_of(a) + d,
        Operand::Opened(a, d) => reach_of(a) + 2 * d,
    }
}

/// The six measures over random operands, the measure's own reach beside each; every operand
/// `grown` last when asked, since growing is what reads furthest.
fn rules(rng: &mut Lcg, grown: bool) -> Vec<(Rule, u64)> {
    let mut op = || {
        let inner = operand(rng, 2);
        if grown {
            let by = 1 + rng.below(3);
            Operand::Grown(boxed(inner), by)
        } else {
            inner
        }
    };
    vec![
        (
            Rule::Space {
                key: op(),
                space: 5,
            },
            5,
        ),
        (
            Rule::Width {
                key: op(),
                width: 4,
            },
            4,
        ),
        (
            Rule::Enclosure {
                key: op(),
                by: op(),
                enclosure: 2,
            },
            2,
        ),
        (
            Rule::Area {
                key: op(),
                area: 24,
            },
            24,
        ),
        (
            Rule::EnclosedArea {
                key: op(),
                area: 30,
            },
            30,
        ),
        (
            Rule::Perimeter {
                key: op(),
                perimeter: 24,
            },
            12,
        ),
    ]
}

fn operands(rule: &Rule) -> Vec<&Operand> {
    match rule {
        Rule::Enclosure { key, by, .. } => vec![key, by],
        Rule::Space { key, .. }
        | Rule::Width { key, .. }
        | Rule::Area { key, .. }
        | Rule::EnclosedArea { key, .. }
        | Rule::Perimeter { key, .. } => vec![key],
    }
}

/// Every rule on a derived layer finds what the raster oracle finds, at five region sides from
/// just over the measure's own reach to the whole box, over the whole layout, over a box that
/// cuts through it, and over the area a check chooses when it is given none.
#[test]
fn a_rule_on_a_derived_layer_finds_what_the_raster_oracle_finds_at_every_region_side() {
    // Per rule, in the order `rules` gives them, about half of what the layouts give: findings in
    // all, and findings that reach the edge of the box that cuts through the layout.
    const FOUND: [usize; 6] = [40, 20, 40, 20, 10, 7];
    const CROSSING: [usize; 6] = [12, 4, 14, 1, 2, 1];
    let whole = rect(-12, -12, 76, 76);
    let part = rect(9, 13, 51, 47);
    let mut found = [0usize; 6];
    let mut crossing = [0usize; 6];
    let mut derived = 0usize;
    for seed in 1..=6 {
        let mut rng = Lcg(seed);
        let rects = layout(&mut rng);
        let (_dir, index) = built(
            rects
                .iter()
                .map(|&(l, x, y, w, h)| rectangle(l, x, y, w, h))
                .collect(),
        );
        let layer = drawn_rasters(&rects);
        let mut both = rules(&mut rng, true);
        both.extend(rules(&mut rng, false));
        for (m, (measure, own)) in both.into_iter().enumerate() {
            let m = m % 6;
            let reach = own + operands(&measure).into_iter().map(reach_of).max().unwrap();
            if reach > own {
                derived += 1;
            }
            let truth = broken(&measure, &layer);
            // With no area given the check chooses one, and it must hold every finding.
            let expected = {
                let mut p = truth.pieces();
                p.sort();
                p
            };
            let mut sides: BTreeSet<u64> = BTreeSet::new();
            sides.extend([own + 1, reach + 1, 2 * reach + 3, 3 * reach + 7, 1 << 40]);
            for &side in &sides {
                let mut got: Vec<Vec<(i64, i64)>> = checked(&index, &measure, side)
                    .iter()
                    .map(|f| {
                        let mut c = cells_of(f);
                        c.sort_unstable();
                        c
                    })
                    .collect();
                got.sort();
                assert_eq!(
                    got,
                    expected,
                    "{} on seed {seed} with no area given at a side of {side}",
                    measure.name()
                );
            }
            for over in [whole, part] {
                let inside = truth.map(|x, y| {
                    truth.at(x, y)
                        && (over.min.x..over.max.x).contains(&x)
                        && (over.min.y..over.max.y).contains(&y)
                });
                let expected = {
                    let mut p = inside.pieces();
                    p.sort();
                    p
                };
                if over == part {
                    crossing[m] += expected
                        .iter()
                        .filter(|p| {
                            p.iter().any(|&(x, y)| {
                                x == part.min.x
                                    || y == part.min.y
                                    || x == part.max.x - 1
                                    || y == part.max.y - 1
                            })
                        })
                        .count();
                } else {
                    found[m] += expected.len();
                }
                for &side in &sides {
                    let mut got: Vec<Vec<(i64, i64)>> = walked(&index, &measure, side, over)
                        .iter()
                        .map(|f| {
                            let mut c = cells_of(f);
                            c.sort_unstable();
                            c
                        })
                        .collect();
                    got.sort();
                    assert_eq!(
                        got,
                        expected,
                        "{} on seed {seed} over {over:?} at a side of {side}",
                        measure.name()
                    );
                }
            }
        }
    }
    // The layouts are only worth anything if each rule finds something, some of it across the
    // edge of the box, and if most operands read further than their measure.
    assert!(
        (0..6).all(|m| found[m] >= FOUND[m] && crossing[m] >= CROSSING[m]),
        "findings per rule {found:?}, reaching the edge of the box {crossing:?}"
    );
    assert!(
        derived >= 30,
        "{derived} rules have an operand with a reach"
    );
}

/// The three measures whose own reach is large still need the operand's reach on top of it.
///
/// Each layer is a long shape drawn as two abutting rectangles, the second starting past the
/// measure's own reach from the first region but inside that reach and the operand's. Region
/// side 20 puts the first cut at x = 20. A walk that left out the operand's reach would not read
/// the second rectangle from the first region, and would judge:
///
/// - on layer 1, shrunk by 4, a bar 22 long instead of 57, under an area of 24;
/// - on layer 2, shrunk by 4, a bar 10 long instead of 57, its boundary 22 under 24;
/// - on layer 3, grown by 4, a channel 1 wide that runs out to the halo's edge instead of a hole
///   of 23, closed by the far cap, under an enclosed area of 24.
#[test]
fn a_large_measure_still_reads_its_operands_reach() {
    let rects = [
        (1, 15, 10, 30, 9),
        (1, 45, 10, 35, 9),
        (2, 15, 50, 18, 9),
        (2, 33, 50, 47, 9),
        (3, 0, 20, 56, 6),
        (3, 0, 35, 56, 6),
        (3, 5, 26, 10, 9),
        (3, 46, 26, 10, 9),
    ];
    let (_dir, index) = built(
        rects
            .iter()
            .map(|&(l, x, y, w, h)| rectangle(l, x, y, w, h))
            .collect(),
    );
    let layer = drawn_rasters(&rects);
    let over = rect(0, 0, 100, 100);
    let measures = [
        Rule::Area {
            key: Operand::Shrunk(boxed(drawn(1)), 4),
            area: 24,
        },
        Rule::Perimeter {
            key: Operand::Shrunk(boxed(drawn(2)), 4),
            perimeter: 24,
        },
        Rule::EnclosedArea {
            key: Operand::Grown(boxed(drawn(3)), 4),
            area: 24,
        },
    ];
    let wanted = [0, 0, 1];
    // Every measure is tried before any is failed, so one run says which of the three are wrong.
    let mut wrong = Vec::new();
    for (measure, wanted) in measures.iter().zip(wanted) {
        let expected = {
            let mut p = broken(measure, &layer).pieces();
            p.sort();
            p
        };
        assert_eq!(expected.len(), wanted, "{} by the oracle", measure.name());
        for side in [20, 1 << 40] {
            let mut got: Vec<Vec<(i64, i64)>> = walked(&index, measure, side, over)
                .iter()
                .map(|f| {
                    let mut c = cells_of(f);
                    c.sort_unstable();
                    c
                })
                .collect();
            got.sort();
            if got != expected {
                wrong.push(format!(
                    "{} at a side of {side}: {got:?} against {expected:?}",
                    measure.name()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
