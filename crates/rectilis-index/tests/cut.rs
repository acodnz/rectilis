// SPDX-License-Identifier: MIT OR Apache-2.0
//! Why a placement came back as a box. A query stops descending for more than one reason, and
//! the box has to say which: the user's depth opens on a key press, the level of detail opens on
//! a zoom, and the two look the same on screen unless the box carries the reason. See
//! `docs/adr/0003-depth-and-zoom-are-separate-axes.md`.
use std::fs;

use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CellId, Control};
use rectilis_index::query::{CellBox, Cut, Query, QueryEvent, QueryOptions};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Repetition, Validation,
    WriteOptions, write_oasis,
};

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

struct Built {
    _dir: tempfile::TempDir,
    idx: Index,
}

fn build(bytes: &[u8]) -> Built {
    let dir = scratch();
    let src = dir.path().join("layout.oas");
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: pt(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn place(name: &str, at: Point, repetition: Option<Repetition>) -> Element {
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

fn bytes_of(cells: Vec<Cell>) -> Vec<u8> {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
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

/// TOP places one MID, which holds a 100 x 60 rectangle. Two levels is all the reasons need.
fn two_levels() -> Vec<u8> {
    bytes_of(vec![
        cell("TOP", vec![place("MID", pt(0, 0), None)]),
        cell("MID", vec![rectangle(1, 0, 0, 100, 60)]),
    ])
}

/// A lattice of MIDs under TOP, each holding a rectangle: enough placements for the R-tree to
/// have a node to summarise.
fn lattice(per_side: i64) -> Vec<u8> {
    let top: Vec<Element> = (0..per_side * per_side)
        .map(|m| place("MID", pt((m % per_side) * 300, (m / per_side) * 300), None))
        .collect();
    bytes_of(vec![
        cell("TOP", top),
        cell("MID", vec![rectangle(1, 0, 0, 100, 60)]),
    ])
}

fn boxes(idx: &Index, q: &Query, opts: &QueryOptions) -> Vec<CellBox> {
    let mut out = Vec::new();
    idx.query(q, opts, &mut |e: QueryEvent| {
        if let QueryEvent::CellBoxes(v) = e {
            out.extend(v);
        }
        Control::Continue
    })
    .unwrap();
    out
}

fn top_of(idx: &Index) -> CellId {
    idx.cell_by_name("TOP").unwrap()
}

/// The MID box of a query that reports exactly one.
fn only(got: &[CellBox]) -> &CellBox {
    assert_eq!(got.len(), 1, "{got:?}");
    &got[0]
}

#[test]
fn a_placement_held_back_by_the_depth_says_the_depth_cut_it() {
    let b = build(&two_levels());
    let q = Query {
        depth: 0,
        ..Query::flat(top_of(&b.idx))
    };
    let got = boxes(&b.idx, &q, &QueryOptions::default());
    assert_eq!(only(&got).cut, Cut::Depth);
}

#[test]
fn a_placement_too_small_to_draw_says_the_detail_cut_it() {
    let b = build(&two_levels());
    // The MID box is 100 across, so a feature size of 200 puts it below one pixel.
    let q = Query {
        min_feature: 200,
        ..Query::flat(top_of(&b.idx))
    };
    let got = boxes(&b.idx, &q, &QueryOptions::default());
    assert_eq!(only(&got).cut, Cut::Detail);
}

#[test]
fn where_the_depth_and_the_detail_both_apply_the_depth_wins() {
    let b = build(&two_levels());
    let q = Query {
        depth: 0,
        min_feature: 200,
        ..Query::flat(top_of(&b.idx))
    };
    let got = boxes(&b.idx, &q, &QueryOptions::default());
    // Both are true of this placement. The depth is the user's own choice, so it is the one
    // worth telling them: a zoom will not open this box, a key press will.
    assert_eq!(only(&got).cut, Cut::Depth);
}

#[test]
fn a_summarised_r_tree_node_says_the_detail_cut_it() {
    let b = build(&lattice(16));
    let q = Query {
        min_feature: 4_000,
        ..Query::flat(top_of(&b.idx))
    };
    let got = boxes(&b.idx, &q, &QueryOptions::with_lod());
    let nodes: Vec<&CellBox> = got.iter().filter(|b| b.area.is_some()).collect();
    assert!(!nodes.is_empty(), "no node summary in {got:?}");
    for n in &nodes {
        assert_eq!(n.cut, Cut::Detail, "{n:?}");
    }
}
