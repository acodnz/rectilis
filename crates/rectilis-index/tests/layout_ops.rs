// SPDX-License-Identifier: MIT OR Apache-2.0
//! File-to-file operations run as recipes, each held to what it promises by comparing what it
//! wrote with its input through `diff`, which reads both flat and so does not care how the
//! hierarchy was written.
#![cfg(feature = "json")]
use std::fs;
use std::path::{Path, PathBuf};

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::diff::{DiffOptions, Side, walk_all};
use rectilis_index::layer_map::LayerRules;
use rectilis_index::layout_ops::apply::{ApplyReport, apply, open_inputs};
use rectilis_index::layout_ops::clip::clip_into;
use rectilis_index::layout_ops::recipe::Recipe;
use rectilis_index::layout_ops::writer::write_output;
use rectilis_index::model::{Control, LayerKey};
use rectilis_index::query::LayerFilter;
use rectilis_index::{ErrorCode, Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, Rectangle, Repetition, Text,
    Validation, WriteOptions, write_oasis,
};

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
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

fn polygon(layer: u64, points: Vec<Point>) -> Element {
    Element::Polygon(rectilis_oasis::Polygon {
        layer,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    })
}

fn text(layer: u64, s: &str, at: Point) -> Element {
    Element::Text(Text {
        string: NameRef::Name(s.into()),
        layer,
        texttype: 0,
        at,
        repetition: None,
        properties: vec![],
    })
}

fn place(name: &str, at: Point, angle: f64, flip: bool, rep: Option<Repetition>) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip,
        magnification: 1.0,
        angle_deg: angle,
        repetition: rep,
        properties: vec![],
    })
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn write(dir: &Path, name: &str, unit: f64, cells: Vec<Cell>) -> PathBuf {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit,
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
    let path = dir.join(name);
    fs::write(&path, &bytes).unwrap();
    path
}

fn open(path: &Path) -> Index {
    open_or_build(path, None, &IndexOptions::default(), &mut |_| {})
        .unwrap()
        .0
}

/// A three-level layout with placements turned, mirrored and repeated, polygons that are not
/// rectangles and texts, on layers 1, 2 and 3.
fn hierarchy(dir: &Path) -> PathBuf {
    let leaf = cell(
        "LEAF",
        vec![
            rectangle(1, 0, 0, 10, 4),
            polygon(
                2,
                vec![pt(0, 0), pt(6, 0), pt(6, 2), pt(2, 2), pt(2, 6), pt(0, 6)],
            ),
            text(3, "pin", pt(1, 1)),
        ],
    );
    let mid = cell(
        "MID",
        vec![
            rectangle(1, -5, -5, 3, 3),
            place("LEAF", pt(20, 0), 90.0, false, None),
            place("LEAF", pt(0, 30), 180.0, true, None),
            place(
                "LEAF",
                pt(50, 50),
                0.0,
                false,
                Some(Repetition::Grid {
                    cols: 3,
                    rows: 2,
                    col_step: pt(15, 0),
                    row_step: pt(0, 12),
                }),
            ),
        ],
    );
    let top = cell(
        "TOP",
        vec![
            rectangle(2, 100, 100, 40, 8),
            place("MID", pt(0, 0), 0.0, false, None),
            place("MID", pt(300, 10), 270.0, true, None),
            place("LEAF", pt(-40, -40), 90.0, true, None),
        ],
    );
    write(dir, "in.oas", 1000.0, vec![top, mid, leaf])
}

fn recipe(text: &str) -> Recipe {
    Recipe::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn run(text: &str, inputs: &[&Index]) -> ApplyReport {
    apply(&recipe(text), inputs).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn top(index: &Index) -> Side<'_> {
    let tops = index.top_cells();
    assert_eq!(tops.len(), 1, "one top cell");
    Side {
        index,
        top: tops[0],
    }
}

/// The area two layouts do not share, over the whole of both, read through `first_layers` on the
/// first; with both skips off, so the comparison is of geometry and nothing else.
fn difference(a: &Index, b: &Index, first_layers: LayerRules) -> u128 {
    let options = DiffOptions {
        skip_identical: false,
        skip_shared_hierarchy: false,
        first_layers,
        ..DiffOptions::default()
    };
    let summary = walk_all(&top(a), &top(b), &options, &mut |_| Control::Continue).unwrap();
    assert!(summary.is_complete(), "a comparison that refused something");
    summary.area().units().unwrap()
}

fn names(index: &Index) -> Vec<String> {
    let mut out: Vec<String> = index
        .cells()
        .map(|c| index.cell(c).unwrap().name.to_string())
        .collect();
    out.sort();
    out
}

fn s(p: &Path) -> String {
    p.display().to_string().replace('\\', "\\\\")
}

#[test]
fn a_prefix_renames_every_cell_and_changes_no_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let out = dir.path().join("prefixed.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"rename_cells","prefix":"P_"}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        ),
        &[&index],
    );
    assert_eq!(r.cells, 3);
    let written = open(&out);
    assert_eq!(names(&written), ["P_LEAF", "P_MID", "P_TOP"]);
    assert_eq!(difference(&index, &written, LayerRules::default()), 0);
}

#[test]
fn flattening_keeps_the_geometry_in_one_cell() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    for (depth, cells) in [("", 1), (r#","depth":1"#, 2), (r#","depth":0"#, 3)] {
        let out = dir.path().join(format!("flat{}.oas", cells));
        let r = run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"flatten"{depth}}}],
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&out)
            ),
            &[&index],
        );
        assert_eq!(r.cells, cells, "depth {depth:?}");
        let written = open(&out);
        assert_eq!(written.cell_count() as u64, cells);
        assert_eq!(
            difference(&index, &written, LayerRules::default()),
            0,
            "depth {depth:?}"
        );
    }
}

#[test]
fn a_layer_map_compares_empty_through_the_same_map() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let map = r#"{"map":{"1/0":"101/0","2/0":["2/0","202/0"],"3/0":[]}}"#;
    let out = dir.path().join("mapped.oas");
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"map_layers",{}}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            &map[1..map.len() - 1],
            s(&out)
        ),
        &[&index],
    );
    let written = open(&out);
    let layers: Vec<LayerKey> = written.layers().unwrap();
    let key = |layer| LayerKey { layer, datatype: 0 };
    assert!(layers.contains(&key(101)) && layers.contains(&key(202)));
    assert!(!layers.contains(&key(1)) && !layers.contains(&key(3)));
    assert!(difference(&index, &written, LayerRules::default()) > 0);
    let rules = serde_json::from_str::<rectilis_index::layout_ops::recipe::LayerMap>(map)
        .unwrap()
        .rules()
        .unwrap();
    assert_eq!(difference(&index, &written, rules), 0);
    // The same map on the input gives the same layout.
    let read_through = dir.path().join("read-through.oas");
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}","layers":{map}}}],"output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&read_through)
        ),
        &[&index],
    );
    assert_eq!(
        difference(&written, &open(&read_through), LayerRules::default()),
        0
    );
}

#[test]
fn oasis_to_gdsii_and_back_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let gds = dir.path().join("round.gds");
    let back = dir.path().join("round.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&gds)
        ),
        &[&index],
    );
    assert_eq!(r.format.name(), "gds");
    let g = open(&gds);
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
            s(&gds),
            s(&back)
        ),
        &[&g],
    );
    let b = open(&back);
    assert_eq!(names(&b), names(&index));
    assert_eq!(difference(&index, &g, LayerRules::default()), 0);
    assert_eq!(difference(&index, &b, LayerRules::default()), 0);
}

/// Turning a layout and then flattening it is flattening it and then turning it: the placements
/// were turned so that every cell still lands where it did relative to the rest.
#[test]
fn a_transform_moves_the_hierarchy_as_one_piece() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    for t in [
        r#"{"op":"transform","rotate":90}"#,
        r#"{"op":"transform","mirror_x":true}"#,
        r#"{"op":"transform","rotate":270,"mirror_x":true,"scale":3,"offset":[7,-11]}"#,
        r#"{"op":"transform","rotate":180,"scale":2}"#,
    ] {
        let a = dir.path().join("turn-then-flat.oas");
        let b = dir.path().join("flat-then-turn.oas");
        let _ = fs::remove_file(&a);
        let _ = fs::remove_file(&b);
        let r = run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{t},{{"op":"flatten"}}],
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&a)
            ),
            &[&index],
        );
        assert_eq!(r.cells, 1);
        run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"flatten"}},{t}],
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&b)
            ),
            &[&index],
        );
        let (ia, ib) = (open(&a), open(&b));
        assert_eq!(difference(&ia, &ib, LayerRules::default()), 0, "{t}");
        // And the hierarchy is kept: three cells, turned.
        let kept = dir.path().join("turned.oas");
        let _ = fs::remove_file(&kept);
        let r = run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{t}],"output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&kept)
            ),
            &[&index],
        );
        assert_eq!(r.cells, 3);
        assert_eq!(
            difference(&open(&kept), &ib, LayerRules::default()),
            0,
            "{t}"
        );
    }
    // One shape, turned by hand: (100,100)-(140,108) on layer 2, turned 90 and scaled 2, is
    // (-216,200)-(-200,280).
    let out = dir.path().join("one.oas");
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"prune","cells":["MID","LEAF"]}},
               {{"op":"transform","rotate":90,"scale":2}}],"output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        ),
        &[&index],
    );
    let written = open(&out);
    assert_eq!(written.cell_count(), 1);
    let b = written.cell(written.top_cells()[0]).unwrap().bbox.unwrap();
    assert_eq!(
        b,
        Rect {
            min: pt(-216, 200),
            max: pt(-200, 280)
        }
    );
}

#[test]
fn pruning_drops_a_cell_and_what_only_it_placed() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let out = dir.path().join("pruned.oas");
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"prune","cells":["MID"]}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        ),
        &[&index],
    );
    // LEAF stays: TOP places it itself.
    assert_eq!(names(&open(&out)), ["LEAF", "TOP"]);
    let out2 = dir.path().join("pruned2.oas");
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"prune","cells":["LEAF"]}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out2)
        ),
        &[&index],
    );
    assert_eq!(names(&open(&out2)), ["MID", "TOP"]);
    let e = apply(
        &recipe(&format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"prune","cells":["NOPE"]}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&dir.path().join("never.oas"))
        )),
        &[&index],
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownCell, "{e}");
}

/// The recipe's clip and `rectilis clip` are two walks of the same promise, so each is the
/// other's oracle: the same geometry inside the box.
#[test]
fn a_recipe_clip_keeps_what_the_clip_command_keeps() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    for bx in [
        [0, 0, 60, 60],
        [-50, -50, 400, 400],
        [10, 25, 90, 95],
        [-45, -41, 0, 0],
    ] {
        let ours = dir.path().join("ours.oas");
        let theirs = dir.path().join("theirs.oas");
        let _ = fs::remove_file(&ours);
        let _ = fs::remove_file(&theirs);
        run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"clip","boxes":[{bx:?}]}}],
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&ours)
            ),
            &[&index],
        );
        let rect = Rect {
            min: pt(bx[0], bx[1]),
            max: pt(bx[2], bx[3]),
        };
        let h = index.header();
        write_output(
            &theirs,
            false,
            h.meters_per_dbu,
            h.user_units_per_dbu,
            |w| {
                clip_into(
                    &index,
                    w,
                    index.top_cells()[0],
                    rect,
                    &LayerFilter::All,
                    1 << 30,
                )
            },
        )
        .unwrap();
        assert_eq!(
            difference(&open(&ours), &open(&theirs), LayerRules::default()),
            0,
            "{bx:?}"
        );
    }
    // Two boxes side by side are one box.
    let two = dir.path().join("two.oas");
    let one = dir.path().join("one.oas");
    for (path, boxes) in [
        (&two, "[[0,0,60,60],[60,0,120,60]]"),
        (&one, "[[0,0,120,60]]"),
    ] {
        run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"clip","boxes":{boxes}}}],
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(path)
            ),
            &[&index],
        );
    }
    assert_eq!(
        difference(&open(&two), &open(&one), LayerRules::default()),
        0
    );
}

#[test]
fn two_inputs_settle_a_shared_name_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let leaf = || cell("LEAF", vec![rectangle(1, 0, 0, 10, 4)]);
    let other_leaf = cell("LEAF", vec![rectangle(1, 0, 0, 10, 5)]);
    let a = write(
        dir.path(),
        "a.oas",
        1000.0,
        vec![
            cell("A", vec![place("LEAF", pt(0, 0), 0.0, false, None)]),
            leaf(),
        ],
    );
    // B defines a LEAF of its own, with other content, and a SAME that C below has too.
    let b = write(
        dir.path(),
        "b.oas",
        1000.0,
        vec![
            cell(
                "B",
                vec![
                    place("LEAF", pt(100, 0), 0.0, false, None),
                    place("C", pt(0, 0), 0.0, false, None),
                ],
            ),
            cell("C", vec![place("SAME", pt(0, 0), 0.0, false, None)]),
            cell("SAME", vec![rectangle(2, 0, 0, 1, 1)]),
            other_leaf,
        ],
    );
    let c = write(
        dir.path(),
        "c.oas",
        1000.0,
        vec![leaf(), cell("SAME", vec![rectangle(2, 0, 0, 1, 1)])],
    );
    // D places LEAF without defining it, and takes the first input's.
    let d = write(
        dir.path(),
        "d.oas",
        1000.0,
        vec![cell("D", vec![place("LEAF", pt(0, 0), 0.0, false, None)])],
    );
    let (ia, ib, ic, id) = (open(&a), open(&b), open(&c), open(&d));
    let out = dir.path().join("merged.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}"}},{{"path":"{}"}},{{"path":"{}"}}],
               "output":{{"path":"{}"}}}}"#,
            s(&a),
            s(&b),
            s(&c),
            s(&d),
            s(&out)
        ),
        &[&ia, &ib, &ic, &id],
    );
    let renamed: Vec<(usize, &str, &str)> = r
        .renamed
        .iter()
        .map(|x| (x.input, x.name.as_str(), x.to.as_str()))
        .collect();
    assert_eq!(renamed, [(2, "LEAF", "LEAF_2")]);
    let merged: Vec<(usize, &str)> = r
        .merged
        .iter()
        .map(|x| (x.input, x.name.as_str()))
        .collect();
    assert_eq!(merged, [(3, "LEAF"), (3, "SAME")]);
    let written = open(&out);
    assert_eq!(
        names(&written),
        ["A", "B", "C", "D", "LEAF", "LEAF_2", "SAME"]
    );
    // Nothing of input 3 is a top: each of its cells is one placed by another input.
    assert_eq!(written.top_cells().len(), 3);
    let leaf = written.cell_by_name("LEAF").unwrap();
    assert!(!written.cell(leaf).unwrap().ghost);
    // D's LEAF is the first input's cell and not a name: flattening D draws it into D.
    let flat = dir.path().join("merged-flat.oas");
    run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}"}},{{"path":"{}"}},{{"path":"{}"}}],
               "ops":[{{"op":"flatten","cells":["D"]}}],"output":{{"path":"{}"}}}}"#,
            s(&a),
            s(&b),
            s(&c),
            s(&d),
            s(&flat)
        ),
        &[&ia, &ib, &ic, &id],
    );
    let flat = open(&flat);
    let d = flat.cell(flat.cell_by_name("D").unwrap()).unwrap();
    assert_eq!((d.instance_count, d.shape_records), (0, 1));
}

#[test]
fn a_cell_prefix_keeps_two_inputs_apart() {
    let dir = tempfile::tempdir().unwrap();
    let a = write(
        dir.path(),
        "a.oas",
        1000.0,
        vec![cell("T", vec![rectangle(1, 0, 0, 2, 2)])],
    );
    let b = write(
        dir.path(),
        "b.oas",
        1000.0,
        vec![cell("T", vec![rectangle(1, 0, 0, 3, 3)])],
    );
    let (ia, ib) = (open(&a), open(&b));
    let out = dir.path().join("both.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}","cell_prefix":"a_"}},{{"path":"{}","cell_prefix":"b_"}}],
               "output":{{"path":"{}"}}}}"#,
            s(&a),
            s(&b),
            s(&out)
        ),
        &[&ia, &ib],
    );
    assert!(r.renamed.is_empty() && r.merged.is_empty());
    assert_eq!(names(&open(&out)), ["a_T", "b_T"]);
}

#[test]
fn inputs_of_two_units_meet_at_the_finer() {
    let dir = tempfile::tempdir().unwrap();
    // 1000 steps a micron, and 2000: a unit of 1 nm and one of 0.5 nm.
    let coarse = write(
        dir.path(),
        "c.oas",
        1000.0,
        vec![cell("C", vec![rectangle(1, 0, 0, 10, 10)])],
    );
    let fine = write(
        dir.path(),
        "f.oas",
        2000.0,
        vec![cell("F", vec![rectangle(1, 0, 0, 10, 10)])],
    );
    let (ic, if_) = (open(&coarse), open(&fine));
    let out = dir.path().join("both.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
            s(&coarse),
            s(&fine),
            s(&out)
        ),
        &[&ic, &if_],
    );
    assert_eq!(r.inputs[0].scale, 2);
    assert_eq!(r.inputs[1].scale, 1);
    assert!((r.dbu - 0.0005).abs() < 1e-12, "{}", r.dbu);
    let written = open(&out);
    let c = written.cell_by_name("C").unwrap();
    assert_eq!(
        written.cell(c).unwrap().bbox.unwrap(),
        Rect {
            min: pt(0, 0),
            max: pt(20, 20)
        }
    );
    // A unit the inputs are not whole numbers of is refused.
    let e = apply(
        &recipe(&format!(
            r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}","dbu":0.0007}}}}"#,
            s(&coarse),
            s(&dir.path().join("never.oas"))
        )),
        &[&ic],
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument, "{e}");
}

#[test]
fn an_output_never_replaces_its_input() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let before = fs::read(&input).unwrap();
    let e = apply(
        &recipe(&format!(
            r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}","overwrite":true}}}}"#,
            s(&input),
            s(&input)
        )),
        &[&index],
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument, "{e}");
    assert_eq!(fs::read(&input).unwrap(), before);
    // And a layout that is no input is replaced only when the recipe says so.
    let other = dir.path().join("other.oas");
    let text = |overwrite: bool| {
        format!(
            r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}","overwrite":{overwrite}}}}}"#,
            s(&input),
            s(&other)
        )
    };
    run(&text(false), &[&index]);
    assert!(apply(&recipe(&text(false)), &[&index]).is_err());
    run(&text(true), &[&index]);
}

#[test]
fn element_properties_ride_through_every_operation() {
    let dir = tempfile::tempdir().unwrap();
    let prop = rectilis_oasis::Property {
        name: NameRef::Name("NOTE".into()),
        values: vec![rectilis_oasis::PropValue::UInt(7)],
        standard: false,
    };
    let leaf = cell(
        "LEAF",
        vec![Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: pt(0, 0),
            width: 4,
            height: 4,
            repetition: None,
            properties: vec![prop],
        })],
    );
    let input = write(
        dir.path(),
        "p.oas",
        1000.0,
        vec![
            cell("TOP", vec![place("LEAF", pt(10, 10), 90.0, false, None)]),
            leaf,
        ],
    );
    let index = open(&input);
    let out = dir.path().join("p-out.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"flatten"}},{{"op":"transform","rotate":90}},
               {{"op":"map_layers","map":{{"1/0":"5/0"}}}},{{"op":"rename_cells","suffix":"_x"}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        ),
        &[&index],
    );
    assert_eq!(r.dropped_properties, 0);
    let written = open(&out);
    let top = written.cell_by_name("TOP_x").unwrap();
    let props = written.properties(top).unwrap();
    let all: Vec<_> = props.elements.iter().flat_map(|(_, l)| l.iter()).collect();
    assert_eq!(all.len(), 1, "{props:?}");
    assert_eq!(all[0].name, "NOTE");
}

fn note(value: &str) -> rectilis_oasis::Property {
    rectilis_oasis::Property {
        name: NameRef::Name("NET".into()),
        values: vec![rectilis_oasis::PropValue::AString(value.into())],
        standard: false,
    }
}

fn noted_rectangle(value: &str) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: pt(0, 0),
        width: 4,
        height: 4,
        repetition: None,
        properties: vec![note(value)],
    })
}

/// The values of the property `NET` on every element of the cell named `name`.
fn nets(index: &Index, name: &str) -> Vec<String> {
    let id = index.cell_by_name(name).unwrap();
    let props = index.properties(id).unwrap();
    let mut out: Vec<String> = props
        .elements
        .iter()
        .flat_map(|(_, l)| l.iter())
        .filter(|p| p.name == "NET")
        .map(|p| format!("{:?}", p.values))
        .collect();
    out.sort();
    out
}

/// The cells the cell named `name` places, by name.
fn placed(index: &Index, name: &str) -> Vec<String> {
    let id = index.cell_by_name(name).unwrap();
    let mut out = Vec::new();
    index
        .cell_content_stream(id, &mut |item| {
            if let rectilis_index::query::CellItem::Instance(i) = item {
                out.push(i.child.clone());
            }
            Control::Continue
        })
        .unwrap();
    out.sort();
    out
}

/// Two inputs, `a` and `b`, each a top `TA` or `TB` over the cells given; merged into `out`.
fn merge_two(dir: &Path, a: Vec<Cell>, b: Vec<Cell>) -> (ApplyReport, Index) {
    let (pa, pb) = (
        write(dir, "ma.oas", 1000.0, a),
        write(dir, "mb.oas", 1000.0, b),
    );
    let (ia, ib) = (open(&pa), open(&pb));
    let out = dir.join("merged.oas");
    let _ = fs::remove_file(&out);
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
            s(&pa),
            s(&pb),
            s(&out)
        ),
        &[&ia, &ib],
    );
    let written = open(&out);
    (r, written)
}

fn settled(list: &[rectilis_index::layout_ops::apply::Settled]) -> Vec<(usize, &str, &str)> {
    list.iter()
        .map(|x| (x.input, x.name.as_str(), x.to.as_str()))
        .collect()
}

/// A cell is one with another of its name only when everything it holds is the same, its
/// properties and the names of the cells it places among it: a fingerprint of geometry alone
/// would have merged each pair below, and lost one side.
#[test]
fn a_shared_name_is_one_cell_only_when_properties_and_placed_names_agree() {
    let dir = tempfile::tempdir().unwrap();
    let top = |name: &str| cell(name, vec![place("C", pt(0, 0), 0.0, false, None)]);
    // The same rectangle, with another value of an element property.
    let (r, written) = merge_two(
        dir.path(),
        vec![top("TA"), cell("C", vec![noted_rectangle("netA")])],
        vec![top("TB"), cell("C", vec![noted_rectangle("netB")])],
    );
    assert_eq!(settled(&r.renamed), [(2, "C", "C_2")]);
    assert!(r.merged.is_empty());
    assert_eq!(r.dropped_properties, 0);
    assert_eq!(nets(&written, "C"), [r#"[String("netA")]"#]);
    assert_eq!(nets(&written, "C_2"), [r#"[String("netB")]"#]);
    assert_eq!(placed(&written, "TB"), ["C_2"]);

    // The same content, with another cell property.
    let with_note = |value: &str| Cell {
        properties: vec![note(value)],
        ..cell("C", vec![rectangle(1, 0, 0, 4, 4)])
    };
    let (r, _) = merge_two(
        dir.path(),
        vec![top("TA"), with_note("netA")],
        vec![top("TB"), with_note("netB")],
    );
    assert_eq!(settled(&r.renamed), [(2, "C", "C_2")]);

    // The same placement, of two cells neither input defines.
    let x = |ghost: &str| cell("X", vec![place(ghost, pt(0, 0), 0.0, false, None)]);
    let (r, written) = merge_two(
        dir.path(),
        vec![
            cell("TA", vec![place("X", pt(0, 0), 0.0, false, None)]),
            x("GHOST1"),
        ],
        vec![
            cell("TB", vec![place("X", pt(0, 0), 0.0, false, None)]),
            x("GHOST2"),
        ],
    );
    assert_eq!(settled(&r.renamed), [(2, "X", "X_2")]);
    assert_eq!(placed(&written, "X"), ["GHOST1"]);
    assert_eq!(placed(&written, "X_2"), ["GHOST2"]);

    // And the same everything is one cell.
    let (r, written) = merge_two(
        dir.path(),
        vec![top("TA"), cell("C", vec![noted_rectangle("netA")])],
        vec![top("TB"), cell("C", vec![noted_rectangle("netA")])],
    );
    assert_eq!(settled(&r.merged), [(2, "C", "C")]);
    assert!(r.renamed.is_empty());
    assert_eq!(placed(&written, "TB"), ["C"]);
    assert_eq!(nets(&written, "C"), [r#"[String("netA")]"#]);
}

/// A top placing a 1000 by 1000 array of a 10 by 10 square, 20 apart, and a square of its own.
fn big_array(dir: &Path) -> PathBuf {
    let grid = Repetition::Grid {
        cols: 1000,
        rows: 1000,
        col_step: pt(20, 0),
        row_step: pt(0, 20),
    };
    write(
        dir,
        "array.oas",
        1000.0,
        vec![
            cell(
                "TOP",
                vec![
                    rectangle(2, -30, -30, 10, 10),
                    place("SQ", pt(0, 0), 0.0, false, Some(grid)),
                ],
            ),
            cell("SQ", vec![rectangle(1, 0, 0, 10, 10)]),
        ],
    )
}

/// `rectilis clip`'s walk, written to `out`.
fn clip_command(index: &Index, bx: [i64; 4], out: &Path) {
    let h = index.header();
    let rect = Rect {
        min: pt(bx[0], bx[1]),
        max: pt(bx[2], bx[3]),
    };
    write_output(out, false, h.meters_per_dbu, h.user_units_per_dbu, |w| {
        clip_into(
            index,
            w,
            index.top_cells()[0],
            rect,
            &LayerFilter::All,
            1 << 30,
        )
    })
    .unwrap();
}

/// A clip in a recipe keeps an array's copies inside the box as one array, as `rectilis clip`
/// does, and visits only the copies that meet the box: the file it writes is the one `rectilis
/// clip` writes, byte for byte, and a box over one corner writes one square.
#[test]
fn a_recipe_clip_of_an_array_is_the_clip_command_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let input = big_array(dir.path());
    let index = open(&input);
    for (bx, most) in [
        // Every copy inside: the array is kept whole.
        ([-100, -100, 30_000, 30_000], 1_000),
        // The bottom left copy alone, cut.
        ([0, 0, 5, 5], 1_000),
        // The left column crosses the edge; the other 999 columns are inside.
        ([5, -5, 30_000, 30_000], 40_000),
        // A ring of crossing copies round an inside block.
        ([5, 5, 10_005, 10_005], 80_000),
    ] {
        let ours = dir.path().join("ours.oas");
        let theirs = dir.path().join("theirs.oas");
        let _ = fs::remove_file(&ours);
        let _ = fs::remove_file(&theirs);
        let r = run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"clip","boxes":[{bx:?}]}}],
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&ours)
            ),
            &[&index],
        );
        clip_command(&index, bx, &theirs);
        let (a, b) = (fs::read(&ours).unwrap(), fs::read(&theirs).unwrap());
        assert!(a == b, "{bx:?}: {} bytes against {}", a.len(), b.len());
        assert!(r.bytes_out <= most, "{bx:?}: {} bytes", r.bytes_out);
    }
}

/// The texts of every cell of `index`, as written: string and point.
fn texts(index: &Index) -> Vec<(String, Point)> {
    let mut out = Vec::new();
    for id in index.cells() {
        index
            .cell_content_stream(id, &mut |item| {
                if let rectilis_index::query::CellItem::Text(t) = item {
                    out.push((t.string.clone(), t.at));
                }
                Control::Continue
            })
            .unwrap();
    }
    out.sort_by_key(|(s, p)| (s.clone(), p.x, p.y));
    out
}

/// Two boxes that touch share an edge, and a text on it is in both: it is written once, from the
/// top cell's own texts and from a placement flattened across the edge alike.
#[test]
fn a_text_on_the_edge_two_boxes_share_is_written_once() {
    let dir = tempfile::tempdir().unwrap();
    let input = write(
        dir.path(),
        "edge.oas",
        1000.0,
        vec![
            cell(
                "TOP",
                vec![
                    text(1, "own", pt(60, 10)),
                    place("PIN", pt(50, 20), 0.0, false, None),
                ],
            ),
            // Placed at (50, 20), its text lands on the edge x = 60 and its square crosses it.
            cell(
                "PIN",
                vec![rectangle(1, 0, 0, 20, 4), text(1, "placed", pt(10, 2))],
            ),
        ],
    );
    let index = open(&input);
    let out = dir.path().join("edge-out.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"clip","boxes":[[0,0,60,60],[60,0,120,60]]}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        ),
        &[&index],
    );
    assert_eq!(r.texts, 2, "{r:?}");
    assert_eq!(
        texts(&open(&out)),
        [
            ("own".to_string(), pt(60, 10)),
            ("placed".to_string(), pt(60, 22))
        ]
    );
}

/// A rename map that names a cell the layout does not have is a mistake in the recipe, refused
/// as one, not a rename that did nothing.
#[test]
fn a_rename_map_naming_no_cell_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let out = dir.path().join("renamed.oas");
    let e = apply(
        &recipe(&format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"rename_cells","map":{{"MID":"M2","NOPE":"N"}}}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        )),
        &[&index],
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownCell, "{e}");
    assert!(e.message.contains("NOPE"), "{e}");
    assert!(!out.exists());
}

/// Two cells of one name are compared as the run reads them: through each input's layer map and
/// at its scale. The same file content read through two maps, or in two units, is two cells; and
/// content that the scale makes equal is one.
#[test]
fn a_shared_name_read_through_another_map_or_unit_is_another_cell() {
    let dir = tempfile::tempdir().unwrap();
    let cells = |name: &str, w: u64| {
        vec![
            cell(name, vec![place("C", pt(0, 0), 0.0, false, None)]),
            cell("C", vec![rectangle(1, 0, 0, w, w)]),
        ]
    };
    let a = write(dir.path(), "ga.oas", 1000.0, cells("TA", 10));
    let b = write(dir.path(), "gb.oas", 1000.0, cells("TB", 10));
    let (ia, ib) = (open(&a), open(&b));
    let out = dir.path().join("g.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}","layers":{{"map":{{"1/0":"2/0"}}}}}}],
               "output":{{"path":"{}"}}}}"#,
            s(&a),
            s(&b),
            s(&out)
        ),
        &[&ia, &ib],
    );
    assert_eq!(settled(&r.renamed), [(2, "C", "C_2")], "{r:?}");
    let written = open(&out);
    let layers = |name: &str| {
        let id = written.cell_by_name(name).unwrap();
        let mut keys = Vec::new();
        written
            .cell_content_stream(id, &mut |item| {
                if let rectilis_index::query::CellItem::Shape(s) = item {
                    keys.push((s.key.layer, s.key.datatype));
                }
                Control::Continue
            })
            .unwrap();
        keys
    };
    assert_eq!(layers("C"), [(1, 0)]);
    assert_eq!(layers("C_2"), [(2, 0)]);

    // A unit of 0.5 nm puts the first input's C at twice the size of the second's.
    let fine = write(dir.path(), "gf.oas", 2000.0, cells("TF", 10));
    let ifine = open(&fine);
    let out = dir.path().join("g2.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
            s(&a),
            s(&fine),
            s(&out)
        ),
        &[&ia, &ifine],
    );
    assert_eq!(settled(&r.renamed), [(2, "C", "C_2")], "{r:?}");
    // And one twice as wide in the finer unit is the same cell.
    let twice = write(dir.path(), "gt.oas", 2000.0, cells("TT", 20));
    let itwice = open(&twice);
    let out = dir.path().join("g3.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}},{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
            s(&a),
            s(&twice),
            s(&out)
        ),
        &[&ia, &itwice],
    );
    assert_eq!(settled(&r.merged), [(2, "C", "C")], "{r:?}");
    assert!(r.renamed.is_empty());
}

/// A clip's report counts the cuts that met a box and left nothing inside it, as `rectilis clip`
/// does.
#[test]
fn a_recipe_clip_reports_its_degenerate_cuts() {
    let dir = tempfile::tempdir().unwrap();
    let input = write(
        dir.path(),
        "touch.oas",
        1000.0,
        vec![cell(
            "TOP",
            vec![rectangle(1, 0, 0, 10, 10), rectangle(1, 10, 0, 10, 10)],
        )],
    );
    let index = open(&input);
    let out = dir.path().join("touch-out.oas");
    let r = run(
        &format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"clip","boxes":[[0,0,10,10]]}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        ),
        &[&index],
    );
    assert_eq!((r.shapes, r.degenerate_cuts), (1, 1), "{r:?}");
    assert_eq!(r.to_json()["dropped"]["degenerate_cuts"], 1);
}

/// A cell an input places without defining it is a reference to a cell outside the layout: a
/// prefix, the input's or a rename's, leaves its name alone, and only a rename map that names it
/// changes it.
#[test]
fn a_prefix_leaves_a_reference_to_an_undefined_cell_alone() {
    let dir = tempfile::tempdir().unwrap();
    let input = write(
        dir.path(),
        "ext.oas",
        1000.0,
        vec![cell(
            "TOP",
            vec![
                rectangle(1, 0, 0, 4, 4),
                place("EXTERNAL", pt(10, 0), 0.0, false, None),
            ],
        )],
    );
    let index = open(&input);
    for (input_prefix, ops, top, child) in [
        ("p_", "[]", "p_TOP", "EXTERNAL"),
        (
            "",
            r#"[{"op":"rename_cells","prefix":"r_"}]"#,
            "r_TOP",
            "EXTERNAL",
        ),
        (
            "",
            r#"[{"op":"rename_cells","suffix":"_s"}]"#,
            "TOP_s",
            "EXTERNAL",
        ),
        (
            "",
            r#"[{"op":"rename_cells","map":{"EXTERNAL":"OUTSIDE"}}]"#,
            "TOP",
            "OUTSIDE",
        ),
    ] {
        let out = dir.path().join("ext-out.oas");
        let _ = fs::remove_file(&out);
        run(
            &format!(
                r#"{{"inputs":[{{"path":"{}","cell_prefix":"{input_prefix}"}}],"ops":{ops},
                   "output":{{"path":"{}"}}}}"#,
                s(&input),
                s(&out)
            ),
            &[&index],
        );
        let written = open(&out);
        assert_eq!(placed(&written, top), [child], "{ops}");
    }
}

/// A prune that leaves out every top cell would write a layout of nothing, which no recipe means.
#[test]
fn pruning_every_top_cell_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    let out = dir.path().join("nothing.oas");
    let e = apply(
        &recipe(&format!(
            r#"{{"inputs":[{{"path":"{}"}}],"ops":[{{"op":"prune","cells":["TOP"]}}],
               "output":{{"path":"{}"}}}}"#,
            s(&input),
            s(&out)
        )),
        &[&index],
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidArgument, "{e}");
    assert!(!out.exists());
}

/// The unit is reported as the decimal it is: 1 nm is 0.001 micrometres, not the nearest double
/// to a product.
#[test]
fn the_report_gives_the_unit_as_its_decimal() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let index = open(&input);
    for (dbu, want) in [("", "0.001"), (r#","dbu":0.0005"#, "0.0005")] {
        let out = dir.path().join("unit.oas");
        let _ = fs::remove_file(&out);
        let r = run(
            &format!(
                r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}"{dbu}}}}}"#,
                s(&input),
                s(&out)
            ),
            &[&index],
        );
        assert_eq!(r.to_json()["dbu"].to_string(), want);
    }
}

/// A run whose output may not be written is refused before any index is built: the library has
/// no file check of its own to lean on, as the command line has.
#[test]
fn an_output_that_may_not_be_written_is_refused_before_any_index_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let input = hierarchy(dir.path());
    let out = dir.path().join("there.oas");
    fs::copy(&input, &out).unwrap();
    let before = fs::read(&out).unwrap();
    let text = format!(
        r#"{{"inputs":[{{"path":"{}"}}],"output":{{"path":"{}"}}}}"#,
        s(&input),
        s(&out)
    );
    let indexes = dir.path().join("indexes");
    fs::create_dir(&indexes).unwrap();
    let Err(e) = open_inputs(
        &recipe(&text),
        &IndexOptions::default(),
        &|path| {
            Ok(Some(indexes.join(format!(
                "{}.rctidx",
                path.file_name().unwrap().display()
            ))))
        },
        &mut |_| {},
    ) else {
        panic!("a run whose output is there was not refused");
    };
    assert_eq!(e.code, ErrorCode::InvalidArgument, "{e}");
    assert_eq!(
        fs::read_dir(&indexes).unwrap().count(),
        0,
        "an index was built for a refused run"
    );
    assert_eq!(fs::read(&out).unwrap(), before);
}
