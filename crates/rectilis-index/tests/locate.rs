// SPDX-License-Identifier: MIT OR Apache-2.0
//! Go to (`locate`): each form of target on a layout built here, the places it names and the
//! window each is shown in, worked out by hand.
use std::fs;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Aref, Boundary, Element, Library, Sref, Strans, Structure, Text};
use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::locate::{
    Found, LocateLimits, Located, MATCH_LIMIT, Target, framing, go_to, locate, place_window,
    point_span,
};
use rectilis_index::model::{CellId, LayerKey};
use rectilis_index::placements::FindLimits;
use rectilis_index::query::{HiddenCells, QueryContext, QueryOptions};
use rectilis_index::{ErrorCode, Index, open_or_build};

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(pt(x0, y0), pt(x1, y1))
}

fn plate(x0: i64, y0: i64, x1: i64, y1: i64) -> Element {
    Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: vec![pt(x0, y0), pt(x1, y0), pt(x1, y1), pt(x0, y1)],
        properties: vec![],
    })
}

fn text(layer: u16, s: &str, x: i64, y: i64) -> Element {
    Element::Text(Text {
        layer,
        texttype: 0,
        string: s.into(),
        origin: pt(x, y),
        strans: Strans::default(),
        presentation: 0,
        properties: vec![],
    })
}

fn sref(name: &str, x: i64, y: i64) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        origin: pt(x, y),
        strans: Strans::default(),
        properties: vec![],
    })
}

/// `LEAF` is a 100 x 50 plate with a `PIN` label. `TOP`, 10,000 units square, places it at
/// (0, 2000), through `MID` at (1000, 5000), and as a row of three from (5000, 0) 200 apart: five
/// placements. It holds two `VDD` labels, one `VSS`, a label called `LEAF` and 150 labels `N0` to
/// `N149`.
fn design() -> Built {
    let mut top = vec![
        plate(0, 0, 10_000, 10_000),
        sref("LEAF", 0, 2000),
        sref("MID", 0, 5000),
        Element::Aref(Aref {
            sname: "LEAF".into(),
            strans: Strans::default(),
            cols: 3,
            rows: 1,
            origin: pt(5000, 0),
            col_point: pt(5600, 0),
            row_point: pt(5000, 50),
            properties: vec![],
        }),
        text(5, "VDD", 100, 100),
        text(5, "VDD", 9000, 9000),
        text(5, "VSS", 50, 50),
        text(5, "LEAF", 7000, 7000),
    ];
    top.extend((0..150).map(|i| text(6, &format!("N{i}"), i * 10, 9500)));
    let structures = vec![
        ("LEAF", vec![plate(0, 0, 100, 50), text(5, "PIN", 10, 10)]),
        ("MID", vec![sref("LEAF", 1000, 0)]),
        ("TOP", top),
    ];
    let lib = Library {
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
    };
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.gds");
    fs::write(&src, library_bytes(&lib).unwrap()).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

fn top(b: &Built) -> CellId {
    b.idx.cell_by_name("TOP").unwrap()
}

fn go(b: &Built, typed: &str) -> Located {
    let limits = LocateLimits {
        matches: MATCH_LIMIT,
        find: FindLimits::new(64 << 20),
    };
    let opts = QueryOptions::sized(&b.idx, top(b), 1 << 30)
        .unwrap()
        .options;
    locate(
        &b.idx,
        top(b),
        &Target::parse(typed),
        &limits,
        &opts,
        QueryContext::default(),
    )
    .unwrap()
}

fn layout(b: &Built) -> Option<Rect> {
    b.idx.cell(top(b)).unwrap().bbox
}

fn boxes(found: &[Found]) -> Vec<Rect> {
    let mut v: Vec<Rect> = found
        .iter()
        .filter(|f| matches!(f, Found::Placement { .. }))
        .map(Found::bbox)
        .collect();
    v.sort_by_key(|r| (r.min.x, r.min.y));
    v
}

fn labels(found: &[Found]) -> Vec<(String, Point)> {
    let mut v: Vec<(String, Point)> = found
        .iter()
        .filter_map(|f| match f {
            Found::Text { string, at, .. } => Some((string.clone(), *at)),
            _ => None,
        })
        .collect();
    v.sort_by_key(|(s, p)| (s.clone(), p.x, p.y));
    v
}

#[test]
fn a_point_is_shown_ten_micrometres_across_within_the_layout() {
    let b = design();
    let span = point_span(b.idx.header().meters_per_dbu);
    assert_eq!(span, 10_000);
    for typed in ["500,600", "0.5um, 600nm", "500dbu,600"] {
        let got = go(&b, typed);
        assert_eq!(got.found, vec![Found::Point(pt(500, 600))], "{typed}");
        assert!(!got.truncated);
        assert_eq!(
            got.found[0].window(layout(&b), span),
            rect(-4500, -4400, 5500, 5600),
            "{typed}"
        );
    }
    // A finer span is a square of that side.
    assert_eq!(
        Found::Point(pt(500, 600)).window(layout(&b), 1000),
        rect(0, 100, 1000, 1100)
    );
}

#[test]
fn a_box_is_shown_as_it_is() {
    let b = design();
    let got = go(&b, "300,400,100,200");
    assert_eq!(got.found, vec![Found::Box(rect(100, 200, 300, 400))]);
    assert_eq!(
        got.found[0].window(layout(&b), 10_000),
        rect(100, 200, 300, 400)
    );
    let got = go(&b, "-1um,-1um,1um,2um");
    assert_eq!(got.found, vec![Found::Box(rect(-1000, -1000, 1000, 2000))]);
}

#[test]
fn a_cell_is_every_placement_of_it_and_a_label_of_its_name_too() {
    let b = design();
    let got = go(&b, "LEAF");
    assert!(!got.truncated);
    assert_eq!(
        boxes(&got.found),
        vec![
            rect(0, 2000, 100, 2050),
            rect(1000, 5000, 1100, 5050),
            rect(5000, 0, 5100, 50),
            rect(5200, 0, 5300, 50),
            rect(5400, 0, 5500, 50),
        ]
    );
    // The label of the same name is listed, not guessed away; placements come first.
    assert_eq!(
        labels(&got.found),
        vec![("LEAF".to_string(), pt(7000, 7000))]
    );
    assert!(matches!(got.found.last(), Some(Found::Text { .. })));
    // A placement is framed among its neighbours, as a finding is.
    let first = &got.found[0];
    assert_eq!(
        first.window(layout(&b), 10_000),
        framing(first.bbox(), layout(&b), 0)
    );
    let w = first.window(layout(&b), 10_000);
    assert_eq!((w.width(), w.height()), (300, 150));
}

#[test]
fn a_label_found_twice_lists_both_and_a_placed_label_every_copy() {
    let b = design();
    let got = go(&b, "VDD");
    assert_eq!(
        labels(&got.found),
        vec![
            ("VDD".to_string(), pt(100, 100)),
            ("VDD".to_string(), pt(9000, 9000))
        ]
    );
    assert!(got.found.iter().all(|f| matches!(
        f,
        Found::Text {
            key: LayerKey {
                layer: 5,
                datatype: 0
            },
            ..
        }
    )));
    // A label inside a placed cell is found at each placement, in the top's coordinates.
    let got = go(&b, "PIN");
    assert_eq!(
        labels(&got.found)
            .into_iter()
            .map(|l| l.1)
            .collect::<Vec<_>>(),
        vec![
            pt(10, 2010),
            pt(1010, 5010),
            pt(5010, 10),
            pt(5210, 10),
            pt(5410, 10)
        ]
    );
    // A label is shown in a point's square.
    let vss = go(&b, "VSS");
    assert_eq!(
        vss.found[0].window(layout(&b), 1000),
        rect(-450, -450, 550, 550)
    );
}

#[test]
fn a_prefix_over_more_labels_than_the_limit_says_truncated() {
    let b = design();
    let got = go(&b, "N*");
    assert_eq!(got.found.len(), MATCH_LIMIT);
    assert!(got.truncated);
    assert!(
        got.found
            .iter()
            .all(|f| matches!(f, Found::Text { string, .. } if string.starts_with('N')))
    );
    // `N` alone is no label's whole string.
    let got = go(&b, "N");
    assert!(got.found.is_empty() && !got.truncated);
    // A prefix that matches fewer than the limit lists them all.
    let got = go(&b, "N14*");
    assert_eq!(got.found.len(), 11, "N14 and N140 to N149");
    assert!(!got.truncated);
}

#[test]
fn one_place_found_by_a_search_cut_short_is_not_gone_to_unasked() {
    let b = design();
    assert!(
        go(&b, "VSS").only().is_some(),
        "one label, the search complete"
    );
    // Listing one of each kind, of the two VDD labels only the first is found.
    let limits = LocateLimits {
        matches: 1,
        find: FindLimits::new(64 << 20),
    };
    let opts = QueryOptions::sized(&b.idx, top(&b), 1 << 30)
        .unwrap()
        .options;
    let got = locate(
        &b.idx,
        top(&b),
        &Target::parse("VDD"),
        &limits,
        &opts,
        QueryContext::default(),
    )
    .unwrap();
    assert_eq!(got.found.len(), 1);
    assert!(got.truncated);
    assert!(got.only().is_none(), "there may be more than the one found");
}

#[test]
fn a_name_nothing_has_finds_nothing() {
    let b = design();
    for typed in ["NOPE", "", "1.5,2"] {
        let got = go(&b, typed);
        assert!(got.found.is_empty() && !got.truncated, "{typed:?}");
    }
}

#[test]
fn a_length_the_grid_cannot_hold_is_refused_with_its_code() {
    let b = design();
    let limits = LocateLimits {
        matches: MATCH_LIMIT,
        find: FindLimits::new(64 << 20),
    };
    let far = Target::parse("9223372036854775807um,0");
    let e = locate(
        &b.idx,
        top(&b),
        &far,
        &limits,
        &QueryOptions::default(),
        QueryContext::default(),
    )
    .unwrap_err();
    assert_eq!(e.code(), ErrorCode::InvalidArgument);
}

/// The libraries' go-to answers as the one above, sized from a budget alone.
#[test]
fn go_to_answers_from_a_budget_alone() {
    let b = design();
    for typed in ["VDD", "LEAF", "100,100"] {
        assert_eq!(
            go_to(&b.idx, top(&b), typed, 1 << 30).unwrap(),
            go(&b, typed)
        );
    }
}

/// A place found some other way is framed as a placement is when it has area, and a point or a
/// line is shown in the square a label is shown in.
#[test]
fn a_place_with_no_area_is_shown_as_a_point_is() {
    let b = design();
    let span = point_span(b.idx.header().meters_per_dbu);
    let finding = rect(100, 100, 200, 150);
    assert_eq!(
        place_window(finding, layout(&b), span),
        framing(finding, layout(&b), 0)
    );
    let line = rect(100, 100, 400, 100);
    let w = place_window(line, layout(&b), span);
    assert!(
        w.width() >= 900 && w.height() > 0,
        "a line framed has no area: {w:?}"
    );
    assert_eq!(
        place_window(rect(500, 600, 500, 600), layout(&b), span),
        Found::Point(pt(500, 600)).window(layout(&b), span)
    );
}

/// `go` with the cells named hidden, as a view that hides them asks.
fn go_hiding(b: &Built, typed: &str, names: &[&str]) -> Located {
    let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
    let hidden = HiddenCells::of_names(&b.idx, &names).unwrap();
    let limits = LocateLimits {
        matches: MATCH_LIMIT,
        find: FindLimits::new(64 << 20),
    };
    let opts = QueryOptions::sized(&b.idx, top(b), 1 << 30)
        .unwrap()
        .options;
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    locate(&b.idx, top(b), &Target::parse(typed), &limits, &opts, ctx).unwrap()
}

/// A go-to finds nothing a view hides: no placement inside a hidden cell or of one, and no label
/// inside one.
#[test]
fn a_go_to_finds_nothing_in_a_hidden_cell() {
    let b = design();
    let got = go_hiding(&b, "LEAF", &["MID"]);
    assert_eq!(
        boxes(&got.found),
        vec![
            rect(0, 2000, 100, 2050),
            rect(5000, 0, 5100, 50),
            rect(5200, 0, 5300, 50),
            rect(5400, 0, 5500, 50),
        ]
    );
    assert_eq!(labels(&go_hiding(&b, "PIN", &["MID"]).found).len(), 4);
    let got = go_hiding(&b, "LEAF", &["LEAF"]);
    assert!(boxes(&got.found).is_empty(), "{:?}", got.found);
    assert_eq!(
        labels(&got.found),
        vec![("LEAF".to_string(), pt(7000, 7000))]
    );
}
