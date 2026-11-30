// SPDX-License-Identifier: MIT OR Apache-2.0
//! Cell fingerprints: one number per cell standing for its whole subtree, so two files can be
//! told where they agree without their geometry being compared. Equal fingerprints mean the same
//! content; different ones mean nothing more than "not shown to be the same", which is what makes
//! the number safe to skip work on.
use std::fs;

use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::fingerprint::fingerprints;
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

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn built(cells: Vec<Cell>) -> Built {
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
    let dir = scratch();
    let src = dir.path().join("layout.oas");
    fs::write(&src, &bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
}

/// The fingerprint of the cell called `name`.
fn of(b: &Built, name: &str) -> u128 {
    let prints = fingerprints(&b.idx).unwrap();
    let id = b.idx.cell_by_name(name).unwrap();
    *prints.get(&id).expect("every cell is fingerprinted")
}

/// A hierarchy: TOP places MID twice, MID places LEAF twice and has a shape of its own.
fn hierarchy(leaf: Vec<Element>) -> Vec<Cell> {
    vec![
        cell(
            "TOP",
            vec![
                place("MID", pt(0, 0), None),
                place("MID", pt(5_000, 0), None),
            ],
        ),
        cell(
            "MID",
            vec![
                place("LEAF", pt(0, 0), None),
                place("LEAF", pt(500, 0), None),
                rectangle(2, 0, 900, 50, 50),
            ],
        ),
        cell("LEAF", leaf),
    ]
}

#[test]
fn the_same_content_written_twice_fingerprints_the_same() {
    let leaf = vec![rectangle(1, 0, 0, 100, 60)];
    let a = built(hierarchy(leaf.clone()));
    let b = built(hierarchy(leaf));
    for name in ["TOP", "MID", "LEAF"] {
        assert_eq!(of(&a, name), of(&b, name), "{name} differs between copies");
    }
}

/// A fingerprint stands for the whole subtree, so a change in a leaf reaches every cell above it
/// and nothing beside it.
#[test]
fn a_change_in_a_leaf_reaches_every_cell_above_it() {
    let a = built(hierarchy(vec![rectangle(1, 0, 0, 100, 60)]));
    let b = built(hierarchy(vec![rectangle(1, 0, 0, 100, 61)]));
    for name in ["TOP", "MID", "LEAF"] {
        assert_ne!(of(&a, name), of(&b, name), "{name} did not notice");
    }
}

/// A placement moved changes the cell that places it and not the cell placed.
#[test]
fn a_placement_moved_changes_the_parent_and_not_the_child() {
    let leaf = vec![rectangle(1, 0, 0, 100, 60)];
    let a = built(hierarchy(leaf.clone()));
    let mut cells = hierarchy(leaf);
    cells[1] = cell(
        "MID",
        vec![
            place("LEAF", pt(0, 0), None),
            place("LEAF", pt(600, 0), None),
            rectangle(2, 0, 900, 50, 50),
        ],
    );
    let b = built(cells);
    assert_eq!(of(&a, "LEAF"), of(&b, "LEAF"), "the leaf did not change");
    assert_ne!(of(&a, "MID"), of(&b, "MID"));
    assert_ne!(of(&a, "TOP"), of(&b, "TOP"));
}

/// A fingerprint is of content, not of names: the same geometry under another name matches, which
/// is what lets two files be lined up by name and then compared by fingerprint.
#[test]
fn a_fingerprint_is_of_content_and_not_of_the_name() {
    let shapes = vec![rectangle(1, 0, 0, 100, 60)];
    let a = built(vec![cell("ONE", shapes.clone())]);
    let b = built(vec![cell("ANOTHER", shapes)]);
    assert_eq!(of(&a, "ONE"), of(&b, "ANOTHER"));
}

/// The order shapes are stored in is not content. Two files that hold the same shapes in a
/// different order are the same layout, and a fingerprint that said otherwise would make the
/// hierarchy skip useless on anything written by a different tool.
#[test]
fn the_order_shapes_are_stored_in_does_not_matter() {
    let one = vec![
        rectangle(1, 0, 0, 100, 60),
        rectangle(1, 500, 0, 30, 30),
        rectangle(2, 0, 300, 10, 10),
    ];
    let other = vec![
        rectangle(2, 0, 300, 10, 10),
        rectangle(1, 500, 0, 30, 30),
        rectangle(1, 0, 0, 100, 60),
    ];
    assert_eq!(
        of(&built(vec![cell("C", one)]), "C"),
        of(&built(vec![cell("C", other)]), "C")
    );
}

/// Two shapes that differ only in count must not cancel out. A fingerprint folded with xor would
/// give a cell holding a shape twice the same number as a cell holding it not at all.
#[test]
fn a_shape_held_twice_is_not_the_same_as_a_shape_held_never() {
    let twice = built(vec![cell(
        "C",
        vec![rectangle(1, 0, 0, 100, 60), rectangle(1, 0, 0, 100, 60)],
    )]);
    let once = built(vec![cell("C", vec![rectangle(1, 0, 0, 100, 60)])]);
    let never = built(vec![cell("C", vec![])]);
    assert_ne!(of(&twice, "C"), of(&never, "C"));
    assert_ne!(of(&twice, "C"), of(&once, "C"));
}

/// A repetition is content. Two cells each holding one placement, differing only in the grid on
/// it, must not fingerprint alike - and the test has to hold the number of placements equal, or
/// it passes on the count and says nothing about the repetition at all.
#[test]
fn two_repetitions_of_different_size_are_different_content() {
    let grid = |cols| {
        Some(Repetition::Grid {
            cols,
            rows: 1,
            col_step: pt(500, 0),
            row_step: pt(0, 500),
        })
    };
    let two = built(vec![
        cell("TOP", vec![place("LEAF", pt(0, 0), grid(2))]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]);
    let three = built(vec![
        cell("TOP", vec![place("LEAF", pt(0, 0), grid(3))]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]);
    assert_eq!(of(&two, "LEAF"), of(&three, "LEAF"), "the leaf is the same");
    assert_ne!(of(&two, "TOP"), of(&three, "TOP"), "the grids are not");
}

/// The same copies reached a different way are not shown to be the same, which is a fingerprint
/// saying "I cannot tell" and is safe. This one passes on the number of placements rather than on
/// the repetition; the test above is the one that holds the repetition itself.
#[test]
fn a_repetition_is_part_of_the_content() {
    let grid = Repetition::Grid {
        cols: 2,
        rows: 1,
        col_step: pt(500, 0),
        row_step: pt(0, 500),
    };
    let repeated = built(vec![
        cell("TOP", vec![place("LEAF", pt(0, 0), Some(grid))]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]);
    let spelled_out = built(vec![
        cell(
            "TOP",
            vec![
                place("LEAF", pt(0, 0), None),
                place("LEAF", pt(500, 0), None),
            ],
        ),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]);
    assert_eq!(of(&repeated, "LEAF"), of(&spelled_out, "LEAF"));
    assert_ne!(of(&repeated, "TOP"), of(&spelled_out, "TOP"));
}

#[test]
fn every_cell_of_the_index_is_fingerprinted() {
    let b = built(hierarchy(vec![rectangle(1, 0, 0, 100, 60)]));
    let prints = fingerprints(&b.idx).unwrap();
    assert_eq!(prints.len() as u32, b.idx.cell_count());
    for id in b.idx.cells() {
        assert!(prints.contains_key(&id), "{id:?} is missing");
    }
}

/// Whether `fingerprints` can ever meet a hierarchy that reaches itself. It guards against one,
/// since a cell whose content includes itself has no well-founded fingerprint; this says whether
/// that guard is a live path or belt and braces, so the comment on it can be true.
#[test]
fn a_cell_that_places_itself_never_reaches_a_fingerprint() {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![cell(
            "TOP",
            vec![rectangle(1, 0, 0, 100, 60), place("TOP", pt(500, 0), None)],
        )],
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
    let dir = scratch();
    let src = dir.path().join("recursive.oas");
    fs::write(&src, &bytes).unwrap();
    let built = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {});
    match built {
        // The index refuses it, so `fingerprints` cannot be handed one: the guard is belt and
        // braces, which is what its comment must say.
        Err(e) => {
            assert!(
                matches!(e, rectilis_index::IndexError::CycleDetected(_)),
                "refused, but not as a cycle: {e}"
            );
            println!("the index refuses a cycle, so the guard is belt and braces");
        }
        // If an index can hold one, the guard is a live path and must say so instead.
        Ok((idx, _)) => {
            let e = fingerprints(&idx).expect_err("a cycle has no fingerprint");
            assert!(
                matches!(e, rectilis_index::IndexError::CycleDetected(_)),
                "{e}"
            );
        }
    }
}
