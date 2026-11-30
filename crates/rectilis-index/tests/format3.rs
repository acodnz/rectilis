// SPDX-License-Identifier: MIT OR Apache-2.0
//! What format version 3 stores above the single instance: each cell's child counts, a summary of
//! every R-tree node and a coverage grid per tile part. Each is checked against a brute-force walk
//! of what it summarises, and a damaged one against `Index::open`.
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use rectilis_fixtures::{cases, library_bytes, oasis_cases, random_library};
use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::coverage::{self, CELLS, FINE_CELLS, FINE_TOP};
use rectilis_index::format::{
    COVERAGE_GRID, FINE_GRID, Header, SECTION_CHECK_CRC, SectionEntry, section,
};
use rectilis_index::iblocks::blocks_inflated;
use rectilis_index::model::{CellId, Control, Rep};
use rectilis_index::rtree::Node;
use rectilis_index::totals::{Counts, expanded_totals};
use rectilis_index::{Index, IndexError, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Repetition, Validation,
    WriteOptions, write_oasis,
};
use zerocopy::FromBytes;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

struct Built {
    dir: tempfile::TempDir,
    idx: Index,
}

fn build_bytes(bytes: &[u8], opts: &IndexOptions) -> Built {
    let dir = scratch();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, opts, &mut |_| {}).unwrap();
    Built { dir, idx }
}

fn tiled() -> IndexOptions {
    IndexOptions {
        tile_all: true,
        ..IndexOptions::default()
    }
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

// ---------------------------------------------------------------------------------------
// Sources.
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

fn oasis_rect(layer: u64, x: i64, y: i64, w: u64, h: u64, rep: Option<Repetition>) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: pt(x, y),
        width: w,
        height: h,
        repetition: rep,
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

fn oasis_bytes(lib: &OasisLibrary) -> Vec<u8> {
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(lib, &options, &mut bytes).unwrap();
    bytes
}

/// `mids` copies of MID in a row under TOP; MID holds `per_mid` single placements of LEAF on a
/// square lattice, a few of them repeated, and LEAF is one rectangle. Every instance of MID and
/// LEAF is its own record, so each MID has many leaf blocks.
fn hierarchy(mids: i64, per_mid: i64) -> Vec<u8> {
    let side = (per_mid as f64).sqrt().ceil() as i64;
    let mut mid = Vec::new();
    for n in 0..per_mid {
        let at = pt((n % side) * 300, (n / side) * 300);
        let rep = match n % 7 {
            0 => Some(Repetition::Grid {
                cols: 2,
                rows: 3,
                col_step: pt(100_000, 0),
                row_step: pt(0, 100_000),
            }),
            3 => Some(Repetition::Explicit {
                offsets: vec![pt(0, 0), pt(-50_000, 0), pt(0, -50_000), pt(7, 9)],
            }),
            _ => None,
        };
        mid.push(oasis_place("LEAF", at, rep));
    }
    mid.push(oasis_rect(2, 0, 0, 40, 40, None));
    let top: Vec<Element> = (0..mids)
        .map(|m| oasis_place("MID", pt(m * 1_000_000, 0), None))
        .collect();
    oasis_bytes(&oasis_library(vec![
        oasis_cell("TOP", top),
        oasis_cell("MID", mid),
        oasis_cell("LEAF", vec![oasis_rect(1, 0, 0, 100, 60, None)]),
    ]))
}

struct Fx {
    label: String,
    bytes: Vec<u8>,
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
        });
    }
    for seed in 0..10 {
        out.push(Fx {
            label: format!("random_{seed}"),
            bytes: library_bytes(&random_library(seed)).unwrap(),
        });
    }
    for case in oasis_cases() {
        let mut bytes = Vec::new();
        let options = WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        };
        if write_oasis(&case.library, &options, &mut bytes).is_ok() {
            out.push(Fx {
                label: format!("oasis_{}", case.name),
                bytes,
            });
        }
    }
    out.push(Fx {
        label: "hierarchy".into(),
        bytes: hierarchy(3, 150),
    });
    out.push(Fx {
        label: "hierarchy_big".into(),
        bytes: hierarchy(2, 900),
    });
    out
}

// ---------------------------------------------------------------------------------------
// Brute force over the instance blocks.
// ---------------------------------------------------------------------------------------

/// A cell's children with multiplicities, from its instance blocks.
fn child_counts_by_blocks(idx: &Index, id: CellId) -> Vec<(CellId, u64)> {
    let mut m: BTreeMap<CellId, u64> = BTreeMap::new();
    idx.instances(id, &mut |i| {
        let e = m.entry(i.child).or_default();
        *e = e.saturating_add(i.rep.as_ref().map_or(1, Rep::count));
        Control::Continue
    })
    .unwrap();
    m.into_iter().collect()
}

/// `expanded_totals` as the CLI computed it before child counts were stored.
fn totals_by_blocks(idx: &Index, tops: &[CellId]) -> HashMap<CellId, Counts> {
    let mut children: HashMap<CellId, Vec<(CellId, u64)>> = HashMap::new();
    let mut stack: Vec<CellId> = tops.to_vec();
    while let Some(id) = stack.pop() {
        if children.contains_key(&id) {
            continue;
        }
        let list = child_counts_by_blocks(idx, id);
        stack.extend(list.iter().map(|&(c, _)| c));
        children.insert(id, list);
    }
    let mut order: Vec<(u32, CellId)> = children
        .keys()
        .map(|&id| (idx.cell(id).unwrap().depth_below, id))
        .collect();
    order.sort_unstable();
    let mut totals: HashMap<CellId, Counts> = HashMap::new();
    for (_, id) in order {
        let mut counts = Counts::new();
        for lc in idx.layer_counts(id).unwrap() {
            let e = counts
                .entry((lc.key.layer, lc.key.datatype, lc.text))
                .or_default();
            *e = e.saturating_add(lc.expanded);
        }
        for &(child, times) in &children[&id] {
            if let Some(below) = totals.get(&child) {
                for (&key, &n) in below {
                    let e = counts.entry(key).or_default();
                    *e = e.saturating_add(n.saturating_mul(times));
                }
            }
        }
        totals.insert(id, counts);
    }
    totals
}

#[test]
fn child_counts_equal_the_instance_block_walk() {
    let mut seen_children = 0;
    for fx in fixtures() {
        for opts in [IndexOptions::default(), tiled()] {
            let b = build_bytes(&fx.bytes, &opts);
            for id in b.idx.cells() {
                let want = child_counts_by_blocks(&b.idx, id);
                seen_children += want.len();
                assert_eq!(b.idx.child_counts(id).unwrap(), want, "{} {id:?}", fx.label);
            }
        }
    }
    assert!(seen_children > 50, "the fixtures hold few instances");
}

#[test]
fn ghost_cells_have_no_children_but_their_parents_list_them() {
    // OASIS placements of a cell the file never defines.
    let lib = oasis_library(vec![oasis_cell(
        "TOP",
        vec![
            oasis_place("GHOST", pt(0, 0), None),
            oasis_place(
                "GHOST",
                pt(10, 0),
                Some(Repetition::Grid {
                    cols: 5,
                    rows: 4,
                    col_step: pt(10, 0),
                    row_step: pt(0, 10),
                }),
            ),
            oasis_rect(1, 0, 0, 5, 5, None),
        ],
    )]);
    let b = build_bytes(&oasis_bytes(&lib), &IndexOptions::default());
    let top = b.idx.cell_by_name("TOP").unwrap();
    let ghost = b.idx.cell_by_name("GHOST").unwrap();
    assert!(b.idx.cell(ghost).unwrap().ghost);
    assert_eq!(b.idx.child_counts(top).unwrap(), vec![(ghost, 21)]);
    assert_eq!(b.idx.child_counts(ghost).unwrap(), vec![]);
}

#[test]
fn a_zero_column_grid_counts_for_nothing_and_a_huge_one_saturates() {
    let lib = oasis_library(vec![
        oasis_cell(
            "TOP",
            vec![
                oasis_place("A", pt(0, 0), None),
                oasis_place(
                    "A",
                    pt(0, 0),
                    Some(Repetition::Grid {
                        cols: 1 << 40,
                        rows: 1 << 40,
                        col_step: pt(10, 0),
                        row_step: pt(0, 10),
                    }),
                ),
                oasis_place(
                    "B",
                    pt(0, 0),
                    Some(Repetition::Grid {
                        cols: 3,
                        rows: 2,
                        col_step: pt(10, 0),
                        row_step: pt(0, 10),
                    }),
                ),
            ],
        ),
        oasis_cell("A", vec![oasis_rect(1, 0, 0, 5, 5, None)]),
        oasis_cell("B", vec![oasis_rect(1, 0, 0, 5, 5, None)]),
    ]);
    let b = build_bytes(&oasis_bytes(&lib), &IndexOptions::default());
    let top = b.idx.cell_by_name("TOP").unwrap();
    let (a, c) = (
        b.idx.cell_by_name("A").unwrap(),
        b.idx.cell_by_name("B").unwrap(),
    );
    assert_eq!(
        b.idx.child_counts(top).unwrap(),
        vec![(a, u64::MAX), (c, 6)]
    );
    assert_eq!(
        b.idx.child_counts(top).unwrap(),
        child_counts_by_blocks(&b.idx, top)
    );
}

#[test]
fn expanded_totals_equal_the_block_walk_without_reading_a_block() {
    for fx in fixtures() {
        let b = build_bytes(&fx.bytes, &IndexOptions::default());
        let tops = b.idx.top_cells();
        let want = totals_by_blocks(&b.idx, &tops);
        let before = blocks_inflated();
        let got = expanded_totals(&b.idx, &tops).unwrap();
        assert_eq!(
            blocks_inflated(),
            before,
            "{}: totals inflated an instance block",
            fx.label
        );
        assert_eq!(got, want, "{}", fx.label);
    }
}

// ---------------------------------------------------------------------------------------
// Node summaries.
// ---------------------------------------------------------------------------------------

/// The placements and area under every node of a cell's tree, from its instance blocks.
fn summaries_by_blocks(idx: &Index, id: CellId) -> Vec<(u64, u64)> {
    let nodes: &[Node] = idx.instance_tree(id).unwrap();
    // Leaf k is block k.
    let mut per_leaf: Vec<(u64, u64)> = Vec::new();
    let leaves = nodes.iter().filter(|n| n.is_leaf()).count();
    for k in 0..leaves as u32 {
        let (mut placements, mut area) = (0u64, 0u128);
        idx.instance_block(id, k, &mut |i| {
            let n = i.rep.as_ref().map_or(1, Rep::count);
            let one = match idx.cell(i.child).unwrap().bbox {
                Some(b) => i
                    .placement
                    .transform(pt(0, 0))
                    .apply_rect(&b)
                    .map_or(0, |r: Rect| r.area()),
                None => 0,
            };
            placements = placements.saturating_add(n);
            area = area.saturating_add(one.saturating_mul(u128::from(n)));
            Control::Continue
        })
        .unwrap();
        per_leaf.push((placements, u64::try_from(area).unwrap_or(u64::MAX)));
    }
    let mut out: Vec<(u64, u64)> = Vec::new();
    let mut leaf = 0;
    for node in nodes {
        if node.is_leaf() {
            out.push(per_leaf[leaf]);
            leaf += 1;
        } else {
            let (first, count) = (node.first.get() as usize, node.count.get() as usize);
            let sum = out[first..first + count].iter().fold((0u64, 0u64), |a, b| {
                (a.0.saturating_add(b.0), a.1.saturating_add(b.1))
            });
            out.push(sum);
        }
    }
    out
}

#[test]
fn node_summaries_equal_the_block_walk() {
    let mut nodes_checked = 0;
    for fx in fixtures() {
        let b = build_bytes(&fx.bytes, &IndexOptions::default());
        for id in b.idx.cells() {
            let got: Vec<(u64, u64)> = b
                .idx
                .node_summaries(id)
                .unwrap()
                .iter()
                .map(|s| (s.placements.get(), s.area.get()))
                .collect();
            let want = summaries_by_blocks(&b.idx, id);
            // A tree of one node has no summary.
            let want = if want.len() == 1 { vec![] } else { want };
            assert_eq!(got, want, "{} {id:?}", fx.label);
            nodes_checked += got.len();
        }
    }
    assert!(nodes_checked > 10, "{nodes_checked} nodes");
}

#[test]
fn the_root_summary_counts_every_placement_of_a_big_cell() {
    let b = build_bytes(&hierarchy(2, 500), &IndexOptions::default());
    let mid = b.idx.cell_by_name("MID").unwrap();
    let sums = b.idx.node_summaries(mid).unwrap();
    let root = sums.last().unwrap();
    // 500 placements; n % 7 == 0 are 2 x 3, n % 7 == 3 are explicit lists of four.
    let (grids, lists) = (
        (0..500).filter(|n| n % 7 == 0).count(),
        (0..500).filter(|n| n % 7 == 3).count(),
    );
    let want = 500 - grids - lists + grids * 6 + lists * 4;
    assert_eq!(root.placements.get(), want as u64);
    assert!(root.area.get() >= want as u64 * 100 * 60);
    assert!(
        b.idx.instance_tree(mid).unwrap().len() > 8,
        "a one-leaf tree proves little"
    );
}

// ---------------------------------------------------------------------------------------
// Coverage grids.
// ---------------------------------------------------------------------------------------

fn small_tiles() -> IndexOptions {
    IndexOptions {
        tile_all: true,
        leaf_target_shapes: 64,
        ..IndexOptions::default()
    }
}

/// A flat cell of unit squares at a pitch of three on layer 1, and 20 x 20 squares at a pitch of
/// 100 on layer 2, so no two shapes of a layer overlap.
fn squares(n: i64) -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..n {
        for j in 0..n {
            els.push(oasis_rect(1, 3 * i, 3 * j, 1, 1, None));
            els.push(oasis_rect(2, 100 * i, 100 * j, 20, 20, None));
        }
    }
    oasis_bytes(&oasis_library(vec![oasis_cell("TOP", els)]))
}

#[test]
fn tile_coverage_adds_up_to_the_summaries() {
    let n = 60;
    let b = build_bytes(&squares(n), &small_tiles());
    let top = b.idx.cell_by_name("TOP").unwrap();
    let tiles = b.idx.tiles(top).unwrap();
    assert!(tiles.len() > 4, "{} tiles", tiles.len());
    // The cell's box is 0..(100 * (n - 1) + 20) square, so the root side is the next power of two
    // over it, a tile's side halves with each level and a grid cell is an eighth of that.
    let root_side = ((100 * (n - 1) + 20 + 1) as u64).next_power_of_two() as f64;
    let mut with_grids = 0;
    for (k, t) in tiles.iter().enumerate() {
        let sums = b.idx.tile_summaries(t).unwrap();
        let Some(grids) = b.idx.tile_coverage(top, k).unwrap() else {
            assert!(sums.is_empty(), "tile {k} has shapes but no coverage");
            continue;
        };
        with_grids += 1;
        assert_eq!(grids.len(), sums.len() * CELLS, "tile {k}");
        let side = root_side / f64::from(1u32 << t.level);
        let cell = 2.0 * side / COVERAGE_GRID as f64;
        let cell_area = cell * cell;
        for (l, s) in sums.iter().enumerate() {
            let grid = &grids[l * CELLS..(l + 1) * CELLS];
            let nonzero = grid.iter().filter(|&&v| v > 0).count() as f64;
            assert!(nonzero > 0.0, "tile {k} layer {l}");
            let covered: f64 = grid.iter().map(|&v| f64::from(v) / 255.0).sum::<f64>() * cell_area;
            let slack = nonzero * cell_area / 255.0;
            assert!(
                (covered - s.area.get() as f64).abs() <= slack,
                "tile {k} layer {l}: grid covers {covered}, summary says {} (slack {slack})",
                s.area.get()
            );
        }
    }
    assert!(with_grids > 4);
}

#[test]
fn tile_coverage_is_exact_for_aligned_rectangles() {
    // One layer-1 rectangle filling a quarter of the root tile exactly: coverage 255 in the cells
    // it spans, 0 elsewhere.
    let els = vec![
        oasis_rect(1, 0, 0, 512, 512, None),
        oasis_rect(1, 1_536, 1_536, 512, 512, None),
    ];
    let bytes = oasis_bytes(&oasis_library(vec![oasis_cell("TOP", els)]));
    let b = build_bytes(&bytes, &small_tiles());
    let top = b.idx.cell_by_name("TOP").unwrap();
    let tiles = b.idx.tiles(top).unwrap();
    let mut total = 0f64;
    for (n, t) in tiles.iter().enumerate() {
        if t.shape_count.get() == 0 {
            continue;
        }
        let grids = b.idx.tile_coverage(top, n).unwrap().expect("coverage");
        total += grids.iter().map(|&v| f64::from(v) / 255.0).sum::<f64>();
        assert!(grids.iter().all(|&v| v == 0 || v == 255), "{grids:?}");
    }
    // Level 0 has a 4,096 side, so the grid spans 8,192: each 512 square fills whole cells.
    let per_rect = (512.0 / (8_192.0 / COVERAGE_GRID as f64)).powi(2);
    assert_eq!(total, 2.0 * per_rect);
}

#[test]
fn coverage_grid_cells_tile_the_bounds() {
    let bounds = Rect {
        min: pt(-7, 3),
        max: pt(1_000_001, 77),
    };
    let mut area = 0u128;
    let mut prev_right = None;
    for ix in 0..COVERAGE_GRID {
        let c = coverage::cell_rect(&bounds, ix, 0);
        assert_eq!(c.min.y, bounds.min.y);
        if let Some(r) = prev_right {
            assert_eq!(c.min.x, r, "columns must meet");
        }
        prev_right = Some(c.max.x);
        area += c.area();
    }
    assert_eq!(prev_right, Some(bounds.max.x));
    assert_eq!(
        coverage::cell_rect(&bounds, COVERAGE_GRID - 1, COVERAGE_GRID - 1).max,
        bounds.max
    );
    assert_eq!(coverage::cell_rect(&bounds, 0, 0).min, bounds.min);
    assert!(area > 0);
}

// ---------------------------------------------------------------------------------------
// Fine coverage grids.
// ---------------------------------------------------------------------------------------

/// A 40 x 40 lattice of abutting 10 x 10 squares on layer 1 (1,600 shapes, enough for a fine
/// grid) and five 50 x 50 squares on layer 2, all inside `0..=400` and moved by `(dx, dy)`.
fn dense_lattice(dx: i64, dy: i64) -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..40 {
        for j in 0..40 {
            els.push(oasis_rect(1, dx + 10 * i, dy + 10 * j, 10, 10, None));
        }
    }
    for (x, y) in [(0, 0), (100, 0), (200, 0), (300, 0), (350, 350)] {
        els.push(oasis_rect(2, dx + x, dy + y, 50, 50, None));
    }
    oasis_bytes(&oasis_library(vec![oasis_cell("TOP", els)]))
}

fn fine_of(b: &Built) -> (CellId, usize, coverage::FineGrids) {
    let top = b.idx.cell_by_name("TOP").unwrap();
    for n in 0..b.idx.tiles(top).unwrap().len() {
        if let Some(fine) = b.idx.tile_fine_coverage(top, n).unwrap() {
            return (top, n, fine);
        }
    }
    panic!("no tile part has fine grids");
}

#[test]
fn a_dense_part_has_fine_grids_for_all_its_layers_over_the_box_of_its_shapes() {
    let b = build_bytes(&dense_lattice(5_000, -3_000), &tiled());
    let (top, n, fine) = fine_of(&b);
    let tile = b.idx.tiles(top).unwrap()[n];
    let sums = b.idx.tile_summaries(&tile).unwrap();
    assert_eq!(sums.len(), 2);
    assert_eq!(fine.layers.len(), 2);
    // The box hugs the shapes (one past, as a tile's grid is), not the tile.
    assert_eq!(
        fine.bounds,
        Rect {
            min: pt(5_000, -3_000),
            max: pt(5_401, -2_599)
        }
    );
    // The five squares of layer 2 cover 5 x 2,500 square units of the 160,801 under the grid.
    let sparse = &fine.layers[1];
    assert_eq!(sparse.len(), FINE_CELLS);
    let lit = sparse.iter().filter(|&&v| v > 0).count();
    assert!(
        lit > 0 && lit < FINE_CELLS / 4,
        "{lit} cells of layer 2 are covered"
    );
    let grid = &fine.layers[0];
    assert_eq!(grid.len(), FINE_CELLS);
    assert!(grid.iter().all(|&v| v <= FINE_TOP));
    // A cell wholly inside the lattice is full; none is empty where the lattice is.
    let side = FINE_GRID;
    let mut full = 0;
    for iy in 0..side {
        for ix in 0..side {
            let cell = coverage::fine_cell_rect(&fine.bounds, ix, iy);
            let v = grid[iy * side + ix];
            assert!(v > 0, "cell ({ix}, {iy}) is empty");
            if cell.max.x <= 5_400 && cell.max.y <= -2_600 {
                assert_eq!(v, FINE_TOP, "cell ({ix}, {iy})");
                full += 1;
            }
        }
    }
    assert!(full > 60 * 60, "{full} full cells");
    // The coverage adds up to the layer's area within what four bits can say.
    let cell_area = (401.0 / side as f64).powi(2);
    let covered: f64 = grid.iter().map(|&v| f64::from(v) / 15.0).sum::<f64>() * cell_area;
    let slack = (side * side) as f64 * cell_area / 15.0 / 2.0 * 1.01;
    assert!(
        (covered - sums[0].area.get() as f64).abs() <= slack,
        "grid covers {covered}, summary says {} (slack {slack})",
        sums[0].area.get()
    );
}

#[test]
fn a_sparse_part_has_no_fine_grids() {
    let b = build_bytes(&squares(10), &small_tiles());
    let top = b.idx.cell_by_name("TOP").unwrap();
    for n in 0..b.idx.tiles(top).unwrap().len() {
        assert!(
            b.idx.tile_fine_coverage(top, n).unwrap().is_none(),
            "tile {n}"
        );
    }
}

#[test]
fn a_part_of_one_repeated_shape_is_too_few_records_for_fine_grids() {
    // One shape repeated 1,500 times on a lattice is a part of 1,500 shapes by the summaries but
    // one record: the part is not dense (it holds one shape), so no grid.
    let rep = Repetition::Grid {
        cols: 50,
        rows: 30,
        col_step: pt(12, 0),
        row_step: pt(0, 12),
    };
    let bytes = oasis_bytes(&oasis_library(vec![oasis_cell(
        "TOP",
        vec![oasis_rect(1, 0, 0, 10, 10, Some(rep))],
    )]));
    let b = build_bytes(&bytes, &tiled());
    let top = b.idx.cell_by_name("TOP").unwrap();
    for n in 0..b.idx.tiles(top).unwrap().len() {
        assert!(b.idx.tile_fine_coverage(top, n).unwrap().is_none());
    }
}

// ---------------------------------------------------------------------------------------
// Damaged files.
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
    for (offset, len, entry_at) in section_ranges(index).values().copied() {
        let flags = u32::from_le_bytes(index[entry_at + 4..entry_at + 8].try_into().unwrap());
        if flags & SECTION_CHECK_CRC != 0 {
            let crc = crc32fast::hash(&index[offset..offset + len]);
            index[entry_at + 24..entry_at + 28].copy_from_slice(&crc.to_le_bytes());
        }
    }
}

struct Damaged {
    _dir: tempfile::TempDir,
    good: Vec<u8>,
    source: PathBuf,
}

fn damaged_base(bytes: &[u8], opts: &IndexOptions) -> Damaged {
    let b = build_bytes(bytes, opts);
    Damaged {
        good: fs::read(b.idx.path()).unwrap(),
        source: b.idx.source_path().to_owned(),
        _dir: b.dir,
    }
}

impl Damaged {
    /// Opens a copy of the index after `edit`, with the section checksums made good again.
    fn open(
        &self,
        edit: impl FnOnce(&mut Vec<u8>, &HashMap<u32, (usize, usize, usize)>),
    ) -> Result<Index, IndexError> {
        let mut bytes = self.good.clone();
        let secs = section_ranges(&bytes);
        edit(&mut bytes, &secs);
        recompute_section_crcs(&mut bytes);
        let path = self._dir.path().join("damaged.rctidx");
        fs::write(&path, &bytes).unwrap();
        Index::open(&path, &self.source)
    }
}

fn corrupt_what(r: Result<Index, IndexError>) -> &'static str {
    match r {
        Err(IndexError::Corrupt { what, .. }) => what,
        Err(other) => panic!("not Corrupt: {other}"),
        Ok(_) => panic!("opened"),
    }
}

fn put_u64(bytes: &mut [u8], at: usize, v: u64) {
    bytes[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

#[test]
fn a_good_copy_opens() {
    let d = damaged_base(&hierarchy(2, 40), &IndexOptions::default());
    d.open(|_, _| {}).unwrap();
}

#[test]
fn damaged_child_counts_are_corrupt() {
    let d = damaged_base(&hierarchy(2, 40), &IndexOptions::default());
    let kind = section::CHILD_COUNTS;
    // TOP, MID, LEAF are cells 0..3: three one-byte run lengths, then TOP's run [1, 2] (MID,
    // twice), MID's run [2, ..] (LEAF) and LEAF's empty one.
    type Edit = Box<dyn Fn(&mut Vec<u8>, usize)>;
    let cases: Vec<(&str, Edit)> = vec![
        (
            "child count lengths do not match their runs",
            Box::new(|b, at| b[at] += 1),
        ),
        ("child id out of range", Box::new(|b, at| b[at + 3] = 200)),
        (
            "child is not shallower than its parent",
            // MID's first child becomes cell 0, TOP.
            Box::new(|b, at| b[at + 5] = 0),
        ),
    ];
    for (want, edit) in cases {
        let got = corrupt_what(d.open(|b, secs| edit(b, secs[&kind].0)));
        assert_eq!(got, want);
    }
}

#[test]
fn child_counts_that_do_not_ascend_or_name_children_of_a_leaf_are_corrupt() {
    // Two children of TOP: A then B.
    let lib = oasis_library(vec![
        oasis_cell(
            "TOP",
            vec![
                oasis_place("A", pt(0, 0), None),
                oasis_place("B", pt(0, 0), None),
            ],
        ),
        oasis_cell("A", vec![oasis_rect(1, 0, 0, 5, 5, None)]),
        oasis_cell("B", vec![oasis_rect(1, 0, 0, 5, 5, None)]),
    ]);
    let d = damaged_base(&oasis_bytes(&lib), &IndexOptions::default());
    let kind = section::CHILD_COUNTS;
    // Three lengths [4, 0, 0], then TOP's run [1, 1, 1, 1]: child 1 once, then +1 once.
    d.open(|b, secs| {
        let at = secs[&kind].0;
        assert_eq!(&b[at..at + 3], &[4, 0, 0]);
        assert_eq!(&b[at + 3..at + 7], &[1, 1, 1, 1]);
    })
    .unwrap();
    // The second delta of zero repeats a child.
    let got = corrupt_what(d.open(|b, secs| b[secs[&kind].0 + 5] = 0));
    assert_eq!(got, "child counts not in ascending order");
    // A run cut inside an entry, with the lengths kept consistent: TOP's run is three bytes and
    // A's is one byte of the next entry.
    let got = corrupt_what(d.open(|b, secs| {
        let at = secs[&kind].0;
        b[at] = 3;
        b[at + 1] = 1;
    }));
    assert!(got.contains("child"), "{got}");
    // A cell with no instances (A) that lists a child.
    let got = corrupt_what(d.open(|b, secs| {
        let at = secs[&kind].0;
        b[at] = 2;
        b[at + 1] = 2;
    }));
    assert!(got.contains("child") || got.contains("instances"), "{got}");
}

#[test]
fn damaged_node_summaries_are_corrupt() {
    let d = damaged_base(&hierarchy(2, 500), &IndexOptions::default());
    let kind = section::NODE_SUMMARIES;
    // Make the last record (the last cell's root) disagree with its children's sum.
    for field in [0usize, 8] {
        let got = corrupt_what(d.open(|b, secs| {
            let (at, len, _) = secs[&kind];
            // The cell with the most nodes is MID; its root is the last of its run, but any
            // inner node will do, so lower the highest-indexed inner node found.
            let nodes = section_ranges(b)[&section::INSTANCE_TREES];
            let tree = <[Node]>::ref_from_bytes(&b[nodes.0..nodes.0 + nodes.1])
                .unwrap()
                .to_vec();
            let inner = tree
                .iter()
                .rposition(|n| !n.is_leaf())
                .expect("an inner node");
            // TOP's tree is one node and has no summary, so MID's start the section.
            assert!(inner >= 1 && len >= inner * 16);
            let slot = at + (inner - 1) * 16 + field;
            let v = u64::from_le_bytes(b[slot..slot + 8].try_into().unwrap());
            put_u64(b, slot, v.wrapping_add(1));
        }));
        assert_eq!(got, "node summary is not the sum of its children's");
    }
}

#[test]
fn node_summaries_of_the_wrong_length_are_corrupt() {
    let d = damaged_base(&hierarchy(2, 500), &IndexOptions::default());
    let got = corrupt_what(d.open(|b, secs| {
        let (at, len, entry) = secs[&section::NODE_SUMMARIES];
        assert!(len >= 32);
        // Shorten the section by one record.
        let _ = at;
        b[entry + 16..entry + 24].copy_from_slice(&((len - 16) as u64).to_le_bytes());
    }));
    assert_eq!(got, "node summaries do not match the instance trees");
}

#[test]
fn damaged_tile_coverage_is_corrupt() {
    let d = damaged_base(&squares(40), &small_tiles());
    let kind = section::TILE_COVERAGE;
    // The directory shortened past its tile records.
    let got = corrupt_what(d.open(|b, secs| {
        let (_, _, entry) = secs[&kind];
        b[entry + 16..entry + 24].copy_from_slice(&8u64.to_le_bytes());
    }));
    assert_eq!(got, "tile coverage shorter than its directory");
    // A blob that points past the end of the section.
    let got = corrupt_what(d.open(|b, secs| {
        let (at, ..) = secs[&kind];
        put_u64(b, at, u64::MAX / 2);
        b[at + 8] = 1;
    }));
    assert_eq!(got, "tile coverage outside its section");
}

#[test]
fn damaged_coverage_data_is_an_error_when_read() {
    let d = damaged_base(&squares(40), &small_tiles());
    let kind = section::TILE_COVERAGE;
    let idx = d
        .open(|b, secs| {
            // Flip a byte in the first blob: the section checksum is recomputed, so only the
            // blob's own CRC can notice.
            let (at, len, _) = secs[&kind];
            let dir = {
                let tiles = section_ranges(b)[&section::TILE_DIR].1 / 56;
                tiles * 16
            };
            assert!(len > dir + 8);
            b[at + dir + 2] ^= 0xFF;
        })
        .unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let mut failed = false;
    for n in 0..idx.tiles(top).unwrap().len() {
        match idx.tile_coverage(top, n) {
            Err(IndexError::Corrupt { .. }) => failed = true,
            Ok(_) => {}
            Err(other) => panic!("{other}"),
        }
    }
    assert!(failed, "the damaged blob was never read");
}

#[test]
fn damaged_fine_coverage_is_corrupt() {
    let d = damaged_base(&dense_lattice(0, 0), &tiled());
    let kind = section::TILE_FINE_COVERAGE;
    d.open(|_, _| {}).unwrap();
    // The directory shortened past its tile records.
    let got = corrupt_what(d.open(|b, secs| {
        let (_, _, entry) = secs[&kind];
        b[entry + 16..entry + 24].copy_from_slice(&8u64.to_le_bytes());
    }));
    assert_eq!(got, "tile coverage shorter than its directory");
    // A blob that points past the end of the section.
    let got = corrupt_what(d.open(|b, secs| {
        let (at, ..) = secs[&kind];
        put_u64(b, at, u64::MAX / 2);
        b[at + 8] = 1;
    }));
    assert_eq!(got, "tile coverage outside its section");
}

#[test]
fn damaged_fine_coverage_data_is_an_error_when_read() {
    let d = damaged_base(&dense_lattice(0, 0), &tiled());
    let kind = section::TILE_FINE_COVERAGE;
    let idx = d
        .open(|b, secs| {
            // Flip a byte in the first blob: the section checksum is recomputed, so only the
            // blob's own CRC can notice.
            let (at, len, _) = secs[&kind];
            let dir = section_ranges(b)[&section::TILE_DIR].1 / 56 * 16;
            assert!(len > dir + 8);
            b[at + dir + 2] ^= 0xFF;
        })
        .unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let mut failed = false;
    for n in 0..idx.tiles(top).unwrap().len() {
        match idx.tile_fine_coverage(top, n) {
            Err(IndexError::Corrupt { .. }) => failed = true,
            Ok(_) => {}
            Err(other) => panic!("{other}"),
        }
    }
    assert!(failed, "the damaged blob was never read");
}

#[test]
fn nothing_is_read_for_a_wrong_cell_or_tile() {
    let b = build_bytes(&squares(10), &small_tiles());
    let top = b.idx.cell_by_name("TOP").unwrap();
    assert!(b.idx.child_counts(CellId(u32::MAX)).is_err());
    assert!(b.idx.node_summaries(CellId(u32::MAX)).is_err());
    assert!(b.idx.tile_coverage(top, usize::MAX).is_err());
    assert!(b.idx.tile_coverage(CellId(u32::MAX), 0).is_err());
    assert!(b.idx.tile_fine_coverage(top, usize::MAX).is_err());
    assert!(b.idx.tile_fine_coverage(CellId(u32::MAX), 0).is_err());
}
