// SPDX-License-Identifier: MIT OR Apache-2.0
//! Where two files might differ, worked out without comparing their geometry.
//!
//! The comparison in `diff` is exact but flat: it asks both files for every polygon over a region
//! and takes an XOR. Two revisions of a die share almost all of their hierarchy, so almost all of
//! that work is a comparison of identical geometry with itself. This module's job is to say, from
//! fingerprints and placements alone, which boxes are the only places the answer can be anything
//! but empty - and the property every test here turns on is that the flat difference lies inside
//! those boxes.
use std::fs;

use rectilis_geom::{Point, Polygon, Rect, merge};
use rectilis_index::build::IndexOptions;
use rectilis_index::diff::{Side, compare};
use rectilis_index::prune::{Budget, Suspects, suspects};
use rectilis_index::query::{LayerFilter, MAX_WALK_DEPTH};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Validation, WriteOptions,
    write_oasis,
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

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: pt(x0, y0),
        max: pt(x1, y1),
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

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn place(name: &str, at: Point) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    })
}

fn built_cells(cells: Vec<Cell>) -> Built {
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

fn side(b: &Built) -> Side<'_> {
    Side {
        index: &b.idx,
        top: b.idx.cell_by_name("TOP").unwrap(),
    }
}

fn everywhere() -> Rect {
    rect(-1_000_000, -1_000_000, 1_000_000, 1_000_000)
}

/// The case the whole thing is for: two files that hold the same layout have nowhere that needs
/// comparing, and that is known without a polygon being read.
#[test]
fn a_pair_that_agrees_has_nothing_suspect() {
    let cells = vec![
        cell(
            "TOP",
            vec![place("LEAF", pt(0, 0)), place("LEAF", pt(500, 0))],
        ),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ];
    let a = built_cells(cells.clone());
    let b = built_cells(cells);
    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert_eq!(found, Suspects::Boxes(vec![]));
    assert!(found.is_nothing());
    assert!(!found.meets(&everywhere()), "nowhere is worth comparing");
}

/// The property the module stands on, and the oracle every test below uses: whatever the exact
/// flat comparison reports lies inside the suspect boxes. A prune that drops a box where the two
/// files really do differ would make the comparison built on it report a clean pass for layouts
/// that differ, so this is the assertion that matters and `is_nothing` is only its easy case.
fn the_difference_lies_inside(a: &Built, b: &Built, over: Rect, found: &Suspects) {
    let boxes = found.boxes().expect("everywhere prunes nothing");
    let difference = compare(&side(a), &side(b), over, &LayerFilter::All).unwrap();
    // A refused layer is absent from `layers()`, so without this the loop below would pass by
    // checking nothing - and it would do so on exactly the geometry the boolean engine finds
    // hardest. An oracle that can go vacuous is not an oracle.
    assert!(
        difference.refused().is_empty(),
        "the comparison refused {:?}, so it is no oracle here",
        difference.refused()
    );
    let mask = merge(
        &boxes
            .iter()
            .map(|r| Polygon {
                points: vec![r.min, pt(r.max.x, r.min.y), r.max, pt(r.min.x, r.max.y)],
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for layer in difference.layers() {
        let outside = layer.region.without(&mask);
        assert!(
            outside.is_empty(),
            "{} units squared of layer {}/{} differ outside every suspect box, at {:?}",
            outside.area(),
            layer.key.layer,
            layer.key.datatype,
            outside.bbox(),
        );
    }
}

/// What hierarchy skipping is for. The edit is inside a cell placed twice; the third placement
/// holds a cell that did not change, and the box it sits in is not suspect at all.
#[test]
fn an_edit_inside_a_placed_cell_is_narrowed_to_where_it_is_placed() {
    let top = vec![
        place("LEAF", pt(0, 0)),
        place("LEAF", pt(500, 0)),
        place("KEEP", pt(0, 500)),
    ];
    let leaf = |x: i64| cell("LEAF", vec![rectangle(1, x, 0, 100, 100)]);
    let keep = cell("KEEP", vec![rectangle(1, 0, 0, 100, 100)]);
    let a = built_cells(vec![cell("TOP", top.clone()), leaf(0), keep.clone()]);
    let b = built_cells(vec![cell("TOP", top), leaf(50), keep]);

    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(!found.is_nothing(), "the two files do differ");
    the_difference_lies_inside(&a, &b, everywhere(), &found);
    assert!(
        !found.meets(&rect(0, 500, 100, 600)),
        "KEEP did not change, so where it is placed needs no comparison"
    );
    assert!(found.meets(&rect(0, 0, 200, 100)), "the first placement");
    assert!(found.meets(&rect(500, 0, 700, 100)), "the second placement");
}

/// A shape in the top cell itself, with no hierarchy in the way.
#[test]
fn a_shape_only_one_file_holds_is_suspect_where_it_sits() {
    let a = built_cells(vec![cell(
        "TOP",
        vec![rectangle(1, 0, 0, 100, 100), rectangle(1, 900, 900, 10, 10)],
    )]);
    let b = built_cells(vec![cell("TOP", vec![rectangle(1, 0, 0, 100, 100)])]);

    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    the_difference_lies_inside(&a, &b, everywhere(), &found);
    assert_eq!(found.boxes(), Some(&[rect(900, 900, 910, 910)][..]));
}

/// Two files whose cells are named differently but drawn the same agree: the comparison is by
/// fingerprint, and a name is not content.
#[test]
fn cells_renamed_but_not_redrawn_agree() {
    let a = built_cells(vec![
        cell("TOP", vec![place("ALPHA", pt(0, 0))]),
        cell("ALPHA", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let b = built_cells(vec![
        cell("TOP", vec![place("BETA", pt(0, 0))]),
        cell("BETA", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(found.is_nothing());
}

/// A walk that runs out of its budget says to compare everything, which is what the comparison
/// did before this existed. It is not an error and it must not be a clean verdict.
#[test]
fn a_walk_that_cannot_finish_says_to_compare_everywhere() {
    let a = built_cells(vec![
        cell("TOP", vec![place("LEAF", pt(0, 0))]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let b = built_cells(vec![
        cell("TOP", vec![place("LEAF", pt(0, 0))]),
        cell("LEAF", vec![rectangle(1, 50, 0, 100, 100)]),
    ]);
    let nothing = Budget {
        pairs: 0,
        boxes: 0,
        ..Budget::default()
    };
    assert_eq!(
        suspects(&side(&a), &side(&b), everywhere(), &nothing).unwrap(),
        Suspects::Everywhere
    );
    let no_boxes = Budget {
        pairs: 100,
        boxes: 0,
        ..Budget::default()
    };
    assert_eq!(
        suspects(&side(&a), &side(&b), everywhere(), &no_boxes).unwrap(),
        Suspects::Everywhere
    );
}

/// Only what meets the area asked about is looked at, so a difference outside it is not reported
/// as somewhere to compare.
#[test]
fn a_difference_outside_the_area_is_not_suspect() {
    let a = built_cells(vec![cell("TOP", vec![rectangle(1, 900, 900, 10, 10)])]);
    let b = built_cells(vec![cell("TOP", vec![])]);
    let near = rect(-100, -100, 100, 100);
    let found = suspects(&side(&a), &side(&b), near, &Budget::default()).unwrap();
    assert!(found.is_nothing());
    the_difference_lies_inside(&a, &b, near, &found);
}

// ---------------------------------------------------------------------------------------
// The property, over generated pairs.
// ---------------------------------------------------------------------------------------

fn placed(name: &str, at: Point, angle_deg: f64, flip: bool) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip,
        magnification: 1.0,
        angle_deg,
        repetition: None,
        properties: vec![],
    })
}

/// The oracle, over generated pairs rather than one fixture: whatever the exact comparison finds
/// lies inside the suspect boxes, and a pair that was not edited at all is pruned to nothing.
///
/// Rotations and mirrors are in the mix because a placement's absolute transform is composed, not
/// copied, and a cell that agrees under one rotation does not agree under another. The cases are
/// small on purpose - every one of them writes a file and builds two indexes - and the generator
/// is the repository's inline xorshift so a failure names a case that can be run again.
#[test]
fn the_difference_always_lies_inside_the_suspect_boxes() {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |bound: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        i64::try_from(seed % u64::try_from(bound).unwrap()).unwrap()
    };
    let names = ["ONE", "TWO", "THREE"];
    let angles = [0.0, 90.0, 180.0, 270.0];
    let mut pruned_to_nothing = 0;
    let mut really_differed = 0;
    for case in 0..40 {
        let leaves: Vec<Vec<Element>> = names
            .iter()
            .map(|_| {
                (0..1 + next(3))
                    .map(|_| {
                        rectangle(
                            1 + next(2) as u64,
                            next(40),
                            next(40),
                            1 + next(20) as u64,
                            1 + next(20) as u64,
                        )
                    })
                    .collect()
            })
            .collect();
        let top: Vec<Element> = (0..2 + next(4))
            .map(|_| {
                placed(
                    names[next(3) as usize],
                    pt(next(5) * 50, next(5) * 50),
                    angles[next(4) as usize],
                    next(2) == 1,
                )
            })
            .collect();

        let mut other_leaves = leaves.clone();
        let mut other_top = top.clone();
        let edits = next(3);
        for _ in 0..edits {
            match next(3) {
                // Redraw one rectangle of one leaf: the cell keeps its name and its place.
                0 => {
                    let which = next(3) as usize;
                    other_leaves[which][0] = rectangle(
                        1 + next(2) as u64,
                        next(40),
                        next(40),
                        1 + next(20) as u64,
                        1 + next(20) as u64,
                    );
                }
                // Move one placement.
                1 => {
                    let which = next(i64::try_from(other_top.len()).unwrap()) as usize;
                    other_top[which] = placed(
                        names[next(3) as usize],
                        pt(next(5) * 50, next(5) * 50),
                        0.0,
                        false,
                    );
                }
                // Add a shape to the top cell itself.
                _ => other_top.push(rectangle(
                    1 + next(2) as u64,
                    next(300),
                    next(300),
                    1 + next(30) as u64,
                    1 + next(30) as u64,
                )),
            }
        }

        let library = |top: Vec<Element>, leaves: &[Vec<Element>]| {
            let mut cells = vec![cell("TOP", top)];
            for (name, elements) in names.iter().zip(leaves) {
                cells.push(cell(name, elements.clone()));
            }
            built_cells(cells)
        };
        let a = library(top, &leaves);
        let b = library(other_top, &other_leaves);

        let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
        assert_ne!(found, Suspects::Everywhere, "case {case} pruned nothing");
        the_difference_lies_inside(&a, &b, everywhere(), &found);
        if found.is_nothing() {
            pruned_to_nothing += 1;
        }
        if !compare(&side(&a), &side(&b), everywhere(), &LayerFilter::All)
            .unwrap()
            .is_empty()
        {
            really_differed += 1;
        }
    }
    // Both arms have to be exercised or the property above is only half checked: a generator that
    // never edits anything would pass it by pruning everything away.
    assert!(pruned_to_nothing > 0, "no case was left alone");
    assert!(really_differed > 0, "no case actually differed");
}

// ---------------------------------------------------------------------------------------
// Repetitions.
// ---------------------------------------------------------------------------------------

/// A placement repeated over a grid, so one entry in the file is many copies in the layout.
fn repeated(name: &str, at: Point, cols: u64, rows: u64, step: i64) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: Some(rectilis_oasis::Repetition::Grid {
            cols,
            rows,
            col_step: pt(step, 0),
            row_step: pt(0, step),
        }),
        properties: vec![],
    })
}

/// A repetition that did not change cancels like any other placement: the copies are never walked.
#[test]
fn a_repetition_that_agrees_cancels() {
    let cells = vec![
        cell("TOP", vec![repeated("LEAF", pt(0, 0), 8, 8, 200)]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ];
    let a = built_cells(cells.clone());
    let b = built_cells(cells);
    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(found.is_nothing());
}

/// An edit inside a repeated cell is suspect over the whole repetition and not only its first
/// copy. The copies are not walked one by one yet, so the box is the one the repetition covers -
/// coarse, and the difference has to lie inside it, which is what a wrong box would break.
#[test]
fn an_edit_inside_a_repeated_cell_is_suspect_over_every_copy() {
    let top = vec![repeated("LEAF", pt(0, 0), 4, 4, 200)];
    let a = built_cells(vec![
        cell("TOP", top.clone()),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let b = built_cells(vec![
        cell("TOP", top),
        cell("LEAF", vec![rectangle(1, 50, 0, 100, 100)]),
    ]);
    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(!found.is_nothing(), "the leaf was redrawn");
    the_difference_lies_inside(&a, &b, everywhere(), &found);
    // The last copy sits at (600, 600); a box covering only the first would not reach it.
    assert!(
        found.meets(&rect(600, 600, 700, 700)),
        "the far copy of the repetition"
    );
}

/// Two repetitions of the same cell differing only in how many copies they hold do not cancel,
/// and the geometry only one of them places is suspect.
#[test]
fn a_repetition_of_a_different_size_does_not_cancel() {
    let a = built_cells(vec![
        cell("TOP", vec![repeated("LEAF", pt(0, 0), 2, 2, 200)]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let b = built_cells(vec![
        cell("TOP", vec![repeated("LEAF", pt(0, 0), 3, 3, 200)]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 100)]),
    ]);
    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(!found.is_nothing());
    the_difference_lies_inside(&a, &b, everywhere(), &found);
}

/// Three levels, with the middle one turned and moved, so the descent has to carry a transform
/// that is neither the identity nor the placement's own. A composition done the other way round
/// puts the suspect box somewhere the difference is not, which is what the two assertions here
/// catch between them: one that the box is where the geometry really ends up, and one that
/// nothing near the untransformed position is suspect.
///
/// MID places LEAF at (300, 0); TOP places MID at (1000, 1000) turned a quarter turn, which sends
/// LEAF's own (0, 0) to (1000, 1300) and its 100 unit square to x 900..1000, y 1300..1400.
#[test]
fn a_descent_through_a_turned_cell_lands_where_the_geometry_does() {
    let top = vec![placed("MID", pt(1000, 1000), 90.0, false)];
    let mid = cell("MID", vec![place("LEAF", pt(300, 0))]);
    let built = |x: i64| {
        built_cells(vec![
            cell("TOP", top.clone()),
            mid.clone(),
            cell("LEAF", vec![rectangle(1, x, 0, 100, 100)]),
        ])
    };
    let a = built(0);
    let b = built(50);

    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(!found.is_nothing(), "the leaf was redrawn");
    the_difference_lies_inside(&a, &b, everywhere(), &found);
    assert!(
        found.meets(&rect(900, 1300, 1000, 1400)),
        "where the turned placement really puts the leaf, got {:?}",
        found.boxes(),
    );
    assert!(
        !found.meets(&rect(0, 0, 500, 500)),
        "nothing is drawn near the origin, so nothing there needs comparing"
    );
}

// ---------------------------------------------------------------------------------------
// The bounds.
// ---------------------------------------------------------------------------------------

/// A chain of cells, each placing the next, with a rectangle at the bottom. `deep` cells.
fn chain(deep: usize, x: i64) -> Built {
    let mut cells = Vec::with_capacity(deep);
    for i in 0..deep - 1 {
        let name = if i == 0 {
            "TOP".to_string()
        } else {
            format!("C{i}")
        };
        cells.push(cell(&name, vec![place(&format!("C{}", i + 1), pt(1, 0))]));
    }
    cells.push(cell(
        &format!("C{}", deep - 1),
        vec![rectangle(1, x, 0, 10, 10)],
    ));
    built_cells(cells)
}

/// A hierarchy deeper than the walk may descend gives up rather than overflowing the stack, which
/// is the repository's contract for every walk (see `tests/stack.rs`). The two files differ at the
/// bottom, so the walk really does descend the whole way.
///
/// What it answers changed on 2026-11-03: the give-up is where the walk ran out and not
/// everywhere, so a chain comes back as the box its subtree reaches rather than as the whole die.
/// The flat comparison is no oracle on this fixture - it refuses a hierarchy this deep with
/// `DepthExceeded { limit: 64 }`, which is a shallower bound than this walk's - so soundness for
/// the give-up is held by `running_out_of_pairs_gives_up_where_it_ran_out`, which does run it.
#[test]
fn a_hierarchy_deeper_than_the_bound_gives_up() {
    let deep = usize::try_from(MAX_WALK_DEPTH).unwrap() + 10;
    let (a, b) = (chain(deep, 0), chain(deep, 5));
    let over = everywhere();
    let shallow = Budget {
        depth: 4,
        ..Budget::default()
    };
    let found = suspects(&side(&a), &side(&b), over, &shallow).unwrap();
    let boxes = found
        .boxes()
        .expect("the give-up is where it ran out, not everywhere");
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert!(
        boxes[0].max.x - boxes[0].min.x < 1_000 && boxes[0].max.y - boxes[0].min.y < 1_000,
        "the box is the subtree it could not finish, which is where the chain's geometry is, \
         and not the area it was asked about: {boxes:?}"
    );
    // At the default it is the depth that stops it, and the answer is that same box: not a crash,
    // not a wrong answer, and not a claim that the whole area has to be compared.
    assert_eq!(
        suspects(&side(&a), &side(&b), over, &Budget::default()).unwrap(),
        found
    );
}

/// Just inside the bound, the same shape of hierarchy is walked to the bottom and the difference
/// there is found, so the test above is about the bound and not about deep chains in general.
#[test]
fn a_hierarchy_just_inside_the_bound_is_walked_to_the_bottom() {
    let deep = 20;
    let (a, b) = (chain(deep, 0), chain(deep, 5));
    let found = suspects(&side(&a), &side(&b), everywhere(), &Budget::default()).unwrap();
    assert!(!found.is_nothing(), "the bottom cell was redrawn");
    the_difference_lies_inside(&a, &b, everywhere(), &found);
    let boxes = found.boxes().unwrap();
    assert!(
        boxes.iter().all(|r| r.width() <= 15),
        "the suspect boxes are the bottom rectangle, not a whole branch: {boxes:?}"
    );
}

/// Running out of the pair budget is given up on **where it ran out**, not everywhere. Before
/// 2026-11-03 one subtree the walk could not finish threw away every box it had already
/// established, so a pair sharing most of its die got no pruning at all because of one changed
/// cell. The shared half here must still be shown to agree.
#[test]
fn running_out_of_pairs_gives_up_where_it_ran_out() {
    // SAME sits on the left and is identical on both sides; the chain on the right differs at its
    // bottom, three levels down, and the budget stops the walk before it gets there.
    let cells = |shift: i64| {
        vec![
            cell(
                "TOP",
                vec![place("SAME", pt(0, 0)), place("DEEP_0", pt(500_000, 0))],
            ),
            cell("SAME", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
            cell("DEEP_0", vec![place("DEEP_1", pt(0, 0))]),
            cell("DEEP_1", vec![place("DEEP_2", pt(0, 0))]),
            cell("DEEP_2", vec![rectangle(1, shift, 0, 1_000, 1_000)]),
        ]
    };
    let (a, b) = (built_cells(cells(0)), built_cells(cells(300)));
    let over = everywhere();
    // One pair for the tops, one for DEEP_0 against DEEP_0, and the third is refused.
    let tight = Budget {
        pairs: 2,
        ..Budget::default()
    };
    let found = suspects(&side(&a), &side(&b), over, &tight).unwrap();
    assert_ne!(
        found,
        Suspects::Everywhere,
        "the walk gave up on the whole area for one subtree it could not finish"
    );
    the_difference_lies_inside(&a, &b, over, &found);
    assert!(
        !found.meets(&rect(-1_000, -1_000, 2_000, 2_000)),
        "the half that was shown to agree was thrown away with the half that was not: {found:?}"
    );
    assert!(
        found.meets(&rect(500_000, 0, 501_000, 1_000)),
        "the subtree it could not finish has to stay suspect: {found:?}"
    );
}

/// A cell level holding more of its own shapes than the budget allows is given up on where it is,
/// rather than read into memory. The walk holds a hash and a box per own shape of a level, which
/// nothing bounded until 2026-11-03: on a hardened block whose routing sits in its top cell that
/// was 357 MiB over the 38 MiB the flat comparison needs, for a pair it then pruned nothing from.
/// A level with that many own shapes is flat geometry, which is the flat comparison's work.
#[test]
fn a_level_with_more_own_shapes_than_the_budget_gives_up_only_there() {
    let fat = |shift: i64| {
        let mut shapes: Vec<Element> = (0..10)
            .map(|i| rectangle(1, 500_000 + i * 2_000, 0, 1_000, 1_000))
            .collect();
        shapes.push(rectangle(1, 600_000 + shift, 0, 1_000, 1_000));
        vec![
            cell("TOP", vec![place("SAME", pt(0, 0)), place("FAT", pt(0, 0))]),
            cell("SAME", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
            cell("FAT", shapes),
        ]
    };
    let (a, b) = (built_cells(fat(0)), built_cells(fat(500)));
    let over = everywhere();
    let few = Budget {
        shapes: 4,
        ..Budget::default()
    };
    let found = suspects(&side(&a), &side(&b), over, &few).unwrap();
    assert_ne!(found, Suspects::Everywhere, "{found:?}");
    the_difference_lies_inside(&a, &b, over, &found);
    assert!(
        !found.meets(&rect(-1_000, -1_000, 2_000, 2_000)),
        "SAME agrees and is nowhere near FAT, so its box cannot be suspect: {found:?}"
    );
    // The box is FAT's whole extent and not the one rectangle that moved: the level was given up
    // on rather than read, which is the point.
    let boxes = found.boxes().expect("boxes");
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert!(
        boxes[0].min.x <= 500_000 && boxes[0].max.x >= 601_500,
        "the box has to cover everything the level holds: {boxes:?}"
    );
    // And with room for them, the same pair narrows to the rectangle that moved.
    let roomy = Budget {
        shapes: 1_000,
        ..Budget::default()
    };
    let fine = suspects(&side(&a), &side(&b), over, &roomy).unwrap();
    the_difference_lies_inside(&a, &b, over, &fine);
    let fine_boxes = fine.boxes().expect("boxes");
    assert!(
        fine_boxes.iter().all(|r| r.min.x >= 599_000),
        "only the moved rectangle and where it moved to: {fine_boxes:?}"
    );
}

/// A give-up that covers everything it was asked about is reported as [`Suspects::Everywhere`],
/// the one spelling of "nothing was ruled out". Since 2026-11-03 running out of budget marks the
/// pair's own box rather than setting a global flag, and the root pair's box is the whole area, so
/// without that normalisation the same answer would arrive in two shapes and every caller would
/// have to know both.
#[test]
fn a_budget_too_small_for_even_the_tops_says_everywhere() {
    let cells = |shift: i64| {
        vec![
            cell("TOP", vec![place("ONE", pt(0, 0))]),
            cell("ONE", vec![rectangle(1, shift, 0, 1_000, 1_000)]),
        ]
    };
    let (a, b) = (built_cells(cells(0)), built_cells(cells(300)));
    let none = Budget {
        pairs: 0,
        ..Budget::default()
    };
    assert_eq!(
        suspects(&side(&a), &side(&b), everywhere(), &none).unwrap(),
        Suspects::Everywhere,
        "a box over the whole area has to come back as `Everywhere`"
    );
}

/// Placements are cancelled off counting multiples: two copies at one spot against one leave one
/// over. Leaving one over is conservative rather than exact - geometry is a union, so a cell
/// placed twice in the same place draws what one placement draws - and the walk is allowed to be
/// conservative, which is why the oracle below is the assertion that matters.
#[test]
fn a_placement_held_twice_against_once_leaves_one_over() {
    let twice = built_cells(vec![
        cell("TOP", vec![place("ONE", pt(0, 0)), place("ONE", pt(0, 0))]),
        cell("ONE", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
    ]);
    let once = built_cells(vec![
        cell("TOP", vec![place("ONE", pt(0, 0))]),
        cell("ONE", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
    ]);
    let over = everywhere();
    let found = suspects(&side(&twice), &side(&once), over, &Budget::default()).unwrap();
    the_difference_lies_inside(&twice, &once, over, &found);
    let boxes = found.boxes().expect("boxes");
    assert_eq!(boxes, vec![rect(0, 0, 1_000, 1_000)], "{boxes:?}");
}

/// A cell level placing more cells than the budget allows is given up on where it is, rather than
/// read into memory. This is the sibling of the shape bound and it is the one that was measured:
/// the walk holds one `Placed` per instance of a level, and on a block whose top cell places
/// 487,303 of them that was 122 MiB for the pair - which is bounded now rather than by the file.
#[test]
fn a_level_placing_more_cells_than_the_budget_gives_up_only_there() {
    // The wide level sits under TOP rather than being TOP: a give-up at the root covers the whole
    // area asked about and is reported as `Everywhere`, which is a different case and is held by
    // `a_budget_too_small_for_even_the_tops_says_everywhere`.
    let wide = |shift: i64| {
        vec![
            cell(
                "TOP",
                vec![place("SAME", pt(0, 0)), place("MANY", pt(500_000, 0))],
            ),
            cell("SAME", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
            cell(
                "MANY",
                vec![
                    place("WIDE", pt(0, 0)),
                    place("WIDE", pt(20_000, 0)),
                    place("WIDE", pt(40_000, 0)),
                ],
            ),
            cell("WIDE", vec![rectangle(1, shift, 0, 1_000, 1_000)]),
        ]
    };
    let (a, b) = (built_cells(wide(0)), built_cells(wide(300)));
    let over = everywhere();
    let few = Budget {
        placements: 2,
        ..Budget::default()
    };
    let found = suspects(&side(&a), &side(&b), over, &few).unwrap();
    assert_ne!(found, Suspects::Everywhere, "{found:?}");
    the_difference_lies_inside(&a, &b, over, &found);
    let boxes = found.boxes().expect("boxes");
    assert_eq!(
        boxes.len(),
        1,
        "the level was given up on as one box: {boxes:?}"
    );
    assert!(
        boxes[0].min.x <= 500_000 && boxes[0].max.x >= 541_000,
        "the box covers everything the level places: {boxes:?}"
    );
    assert!(
        boxes[0].min.x > 2_000,
        "SAME is nowhere near it and was shown to agree: {boxes:?}"
    );
    // With room for them, the same pair narrows to the three copies of WIDE and nowhere near SAME.
    let roomy = Budget {
        placements: 1_000,
        ..Budget::default()
    };
    let fine = suspects(&side(&a), &side(&b), over, &roomy).unwrap();
    the_difference_lies_inside(&a, &b, over, &fine);
    assert!(
        !fine.meets(&rect(-1_000, -1_000, 2_000, 2_000)),
        "SAME agrees, so its box cannot be suspect: {fine:?}"
    );
}

/// Two different cells at one position against one of them: the one with no twin is suspect. The
/// walk cancels placements inside a position by content, and what the cancelling leaves over on
/// either side has nothing to be paired with, so it is geometry one file holds and the other does
/// not. Dropping it would be unsound, which is a different failure from reporting it too coarsely,
/// and this is the fixture that tells them apart - the suite's generated pairs never put two
/// different cells at one point.
#[test]
fn a_second_cell_at_one_spot_with_no_twin_is_suspect() {
    let both = built_cells(vec![
        cell("TOP", vec![place("ONE", pt(0, 0)), place("TWO", pt(0, 0))]),
        cell("ONE", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
        cell("TWO", vec![rectangle(2, 400_000, 0, 1_000, 1_000)]),
    ]);
    let one = built_cells(vec![
        cell("TOP", vec![place("ONE", pt(0, 0))]),
        cell("ONE", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
        cell("TWO", vec![rectangle(2, 400_000, 0, 1_000, 1_000)]),
    ]);
    let over = everywhere();
    let found = suspects(&side(&both), &side(&one), over, &Budget::default()).unwrap();
    the_difference_lies_inside(&both, &one, over, &found);
    assert!(
        found.meets(&rect(400_000, 0, 401_000, 1_000)),
        "the cell only one file places has to be suspect where it draws: {found:?}"
    );
}

/// The same two cells at one position on both sides cancel whichever order the files hold them in.
/// The walk sorts a position's placements by content before pairing them off, so the file order
/// cannot decide the answer.
#[test]
fn two_cells_at_one_spot_cancel_in_either_file_order() {
    let forwards = built_cells(vec![
        cell("TOP", vec![place("ONE", pt(0, 0)), place("TWO", pt(0, 0))]),
        cell("ONE", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
        cell("TWO", vec![rectangle(2, 400_000, 0, 1_000, 1_000)]),
    ]);
    let backwards = built_cells(vec![
        cell("TOP", vec![place("TWO", pt(0, 0)), place("ONE", pt(0, 0))]),
        cell("ONE", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
        cell("TWO", vec![rectangle(2, 400_000, 0, 1_000, 1_000)]),
    ]);
    let over = everywhere();
    let found = suspects(
        &side(&forwards),
        &side(&backwards),
        over,
        &Budget::default(),
    )
    .unwrap();
    assert_eq!(found, Suspects::Boxes(vec![]), "nothing differs: {found:?}");
}

/// A repetition and a plain placement at one position, held in opposite order by the two files,
/// still cancel. Inside a position the walk pairs placements off by content, which is what the
/// sort's second key is for; pairing them off in file order instead would match the repetition
/// against the plain placement, and a pair where either side is a repetition is taken as suspect
/// over everything it reaches rather than descended into - so the file order alone would decide
/// whether two files that hold the same layout are reported as sharing it.
#[test]
fn a_repetition_beside_a_placement_cancels_in_either_file_order() {
    let forwards = built_cells(vec![
        cell(
            "TOP",
            vec![
                repeated("GRID", pt(0, 0), 4, 1, 50_000),
                place("ONE", pt(0, 0)),
            ],
        ),
        cell("GRID", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
        cell("ONE", vec![rectangle(2, 400_000, 0, 1_000, 1_000)]),
    ]);
    let backwards = built_cells(vec![
        cell(
            "TOP",
            vec![
                place("ONE", pt(0, 0)),
                repeated("GRID", pt(0, 0), 4, 1, 50_000),
            ],
        ),
        cell("GRID", vec![rectangle(1, 0, 0, 1_000, 1_000)]),
        cell("ONE", vec![rectangle(2, 400_000, 0, 1_000, 1_000)]),
    ]);
    let found = suspects(
        &side(&forwards),
        &side(&backwards),
        everywhere(),
        &Budget::default(),
    )
    .unwrap();
    assert!(found.is_nothing(), "nothing differs: {found:?}");
}
