// SPDX-License-Identifier: MIT OR Apache-2.0
//! The level of detail above the single instance: R-tree node summaries, the instance and tile
//! thresholds and tiles drawn from coverage grids. With the thresholds at zero a query is the one
//! it has always been; with them set, what is summarised is counted exactly and the work done is
//! bounded by the pixels, not by the instances.
use std::collections::BTreeMap;
use std::fs;

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CellId, Control, LayerKey, Rep};
use rectilis_index::pick::{PathStep, RepCopy};
use rectilis_index::placements::{CellOrder, cell_rows, placement_counts};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{
    CellBox, CoverageGrid, Density, HiddenCells, Query, QueryContext, QueryEvent, QueryOptions,
    QueryStats, ShapeBatch, Side, view_passes,
};
use rectilis_index::totals::expanded_totals;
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

fn build_bytes(bytes: &[u8], opts: &IndexOptions) -> Built {
    let dir = scratch();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, opts, &mut |_| {}).unwrap();
    Built { _dir: dir, idx }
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

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn library(cells: Vec<Cell>) -> OasisLibrary {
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

/// `rectangle` with a repetition on it.
fn repeated_rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64, rep: Repetition) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: pt(x, y),
        width: w,
        height: h,
        repetition: Some(rep),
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

fn bytes_of(lib: &OasisLibrary) -> Vec<u8> {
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

/// A `mids_per_side` square of MID cells at a pitch of 70,000 under TOP; each MID is `per_mid`
/// LEAF placements (100 x 60) on a lattice of pitch 300 and a 40 x 40 rectangle of its own.
fn lattice(mids_per_side: i64, per_mid: i64) -> Vec<u8> {
    let side = (per_mid as f64).sqrt().ceil() as i64;
    let mut mid: Vec<Element> = (0..per_mid)
        .map(|n| place("LEAF", pt((n % side) * 300, (n / side) * 300), None))
        .collect();
    mid.push(rectangle(2, 0, 0, 40, 40));
    let top: Vec<Element> = (0..mids_per_side * mids_per_side)
        .map(|m| {
            place(
                "MID",
                pt((m % mids_per_side) * 70_000, (m / mids_per_side) * 70_000),
                None,
            )
        })
        .collect();
    bytes_of(&library(vec![
        cell("TOP", top),
        cell("MID", mid),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]))
}

#[derive(Default)]
struct Out {
    shapes: BTreeMap<LayerKey, Vec<Vec<Point>>>,
    boxes: Vec<CellBox>,
    dens: Vec<Density>,
    grids: Vec<CoverageGrid>,
    /// The query's region: a grid is not cut to it, so what it shows is cut here.
    region: Option<Rect>,
}

fn run(idx: &Index, q: &Query, opts: &QueryOptions) -> (Out, QueryStats) {
    let mut out = Out {
        region: q.region,
        ..Out::default()
    };
    let stats = idx
        .query(q, opts, &mut |e: QueryEvent| {
            match e {
                QueryEvent::Shapes(ShapeBatch {
                    key,
                    starts,
                    points,
                }) => {
                    for w in starts.windows(2) {
                        out.shapes
                            .entry(key)
                            .or_default()
                            .push(points[w[0] as usize..w[1] as usize].to_vec());
                    }
                }
                QueryEvent::CellBoxes(b) => out.boxes.extend(b),
                QueryEvent::Densities(d) => out.dens.extend(d),
                QueryEvent::Coverage(g) => out.grids.extend(g),
                QueryEvent::Texts(_) | QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
                QueryEvent::Repeated(_) => panic!("repetitions are kept only when asked"),
            }
            Control::Continue
        })
        .unwrap();
    (out, stats)
}

fn layer(n: u64) -> LayerKey {
    LayerKey {
        layer: n,
        datatype: 0,
    }
}

fn shape_count(out: &Out, key: LayerKey) -> u64 {
    out.shapes.get(&key).map_or(0, |v| v.len() as u64)
}

/// Shapes of `key` summed into densities, or into the layers of coverage grids.
fn density_count(out: &Out, key: LayerKey) -> u64 {
    out.dens
        .iter()
        .filter(|d| d.key == key)
        .map(|d| d.count)
        .sum::<u64>()
        + out
            .grids
            .iter()
            .flat_map(|g| g.layers.iter())
            .filter(|l| l.key == Some(key))
            .map(|l| l.count)
            .sum::<u64>()
}

fn cell_named(idx: &Index, name: &str) -> CellId {
    idx.cell_by_name(name).unwrap()
}

/// How many LEAF rectangles a query accounts for, however each came out: drawn, summed into a
/// density, or counted in a box. A box of copies of a cell counts for that cell's rectangles per
/// copy; a box with an area stands for placements of the cell's own children.
fn leaf_total(idx: &Index, out: &Out) -> u64 {
    let (leaf, mid) = (cell_named(idx, "LEAF"), cell_named(idx, "MID"));
    let top = cell_named(idx, "TOP");
    let totals = expanded_totals(idx, &[top]).unwrap();
    let per = |c: CellId| {
        totals
            .get(&c)
            .and_then(|t| t.get(&(1, 0, false)))
            .copied()
            .unwrap_or(0)
    };
    let boxed: u64 = out
        .boxes
        .iter()
        .map(|b| match b.area {
            Some(_) if b.cell == mid => b.count,
            Some(_) => b.count * per(mid),
            None => b.count * if b.cell == leaf { 1 } else { per(b.cell) },
        })
        .sum();
    shape_count(out, layer(1)) + density_count(out, layer(1)) + boxed
}

fn top_query(idx: &Index, min_feature: u64, region: Option<Rect>) -> Query {
    Query {
        region,
        min_feature,
        ..Query::flat(cell_named(idx, "TOP"))
    }
}

// ---------------------------------------------------------------------------------------
// Off means the old answers.
// ---------------------------------------------------------------------------------------

#[test]
fn the_defaults_leave_the_level_of_detail_above_the_instance_off() {
    let o = QueryOptions::default();
    assert_eq!((o.lod_node_px, o.lod_instance_px, o.lod_tile_px), (0, 0, 0));
    let w = QueryOptions::with_lod();
    assert_eq!((w.lod_node_px, w.lod_instance_px, w.lod_tile_px), (8, 2, 2));
}

#[test]
fn without_a_feature_size_the_thresholds_change_nothing() {
    let b = build_bytes(&lattice(3, 400), &IndexOptions::default());
    for region in [None, Some(rect(0, 0, 100_000, 100_000))] {
        let q = top_query(&b.idx, 0, region);
        let (off, off_stats) = run(&b.idx, &q, &QueryOptions::default());
        let (on, on_stats) = run(&b.idx, &q, &QueryOptions::with_lod());
        assert_eq!(off.shapes, on.shapes);
        assert_eq!(off.boxes, on.boxes);
        assert_eq!(off.dens, on.dens);
        assert_eq!(off_stats, on_stats);
        assert_eq!(on_stats.nodes_summarised, 0);
    }
}

#[test]
fn zero_thresholds_inflate_every_block_in_reach_as_before() {
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    // A feature size larger than a LEAF: every instance is under a pixel, and with the node
    // threshold off each is still reached through its block.
    let q = top_query(&b.idx, 1_000, None);
    let (out, stats) = run(&b.idx, &q, &QueryOptions::default());
    assert_eq!(stats.nodes_summarised, 0);
    // 4 MIDs, 640 LEAF each: 10 blocks of 64 per MID.
    assert_eq!(stats.blocks_inflated, 4 * 10 + 1);
    assert_eq!(leaf_total(&b.idx, &out), 4 * 640);
}

// ---------------------------------------------------------------------------------------
// The feature size itself: where a drawn shape becomes a summed one.
// ---------------------------------------------------------------------------------------

/// `min_feature` is the size a shape must reach to be drawn, not the size it must pass: one
/// exactly that size across is a polygon, and the boundary is on the longer side.
#[test]
fn a_shape_the_feature_size_across_is_drawn_and_a_smaller_one_is_summed() {
    let lib = library(vec![cell(
        "TOP",
        vec![
            rectangle(1, 0, 0, 100, 100),
            rectangle(2, 1_000, 0, 99, 99),
            rectangle(3, 2_000, 0, 99, 100),
        ],
    )]);
    let b = build_bytes(&bytes_of(&lib), &IndexOptions::default());
    let q = top_query(&b.idx, 100, None);
    let (out, _) = run(&b.idx, &q, &QueryOptions::default());
    let drawn_and_summed = |n| (shape_count(&out, layer(n)), density_count(&out, layer(n)));
    assert_eq!(
        drawn_and_summed(1),
        (1, 0),
        "exactly the feature size is drawn"
    );
    assert_eq!(drawn_and_summed(2), (0, 1), "under it is summed");
    assert_eq!(drawn_and_summed(3), (1, 0), "the longer side reaches it");
}

/// The same boundary where the first copy stands for a whole repetition: copies exactly the
/// feature size across are drawn one by one, and below it the repetition is summed as one density
/// of every copy instead of one density each.
#[test]
fn a_repetition_the_feature_size_across_is_drawn_copy_by_copy() {
    let line = |count| Repetition::Line {
        count,
        step: pt(1_000, 0),
    };
    let lib = library(vec![cell(
        "TOP",
        vec![
            repeated_rectangle(1, 0, 0, 100, 100, line(4)),
            repeated_rectangle(2, 0, 10_000, 99, 99, line(4)),
        ],
    )]);
    let b = build_bytes(&bytes_of(&lib), &IndexOptions::default());
    let q = top_query(&b.idx, 100, None);
    let (out, _) = run(&b.idx, &q, &QueryOptions::default());
    assert_eq!(shape_count(&out, layer(1)), 4, "every copy is drawn");
    assert_eq!(density_count(&out, layer(1)), 0);
    let summed: Vec<&Density> = out.dens.iter().filter(|d| d.key == layer(2)).collect();
    assert_eq!(summed.len(), 1, "the first copy stood for the repetition");
    assert_eq!(summed[0].count, 4);
    assert_eq!(shape_count(&out, layer(2)), 0);
}

// ---------------------------------------------------------------------------------------
// Nodes.
// ---------------------------------------------------------------------------------------

#[test]
fn a_whole_cell_under_the_node_threshold_is_one_exact_box() {
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    let mid = cell_named(&b.idx, "MID");
    // Brute force over the cell's blocks.
    let (mut placements, mut area) = (0u64, 0u128);
    let leaf_box = b
        .idx
        .cell(cell_named(&b.idx, "LEAF"))
        .unwrap()
        .bbox
        .unwrap();
    b.idx
        .instances(mid, &mut |i| {
            let n = i.rep.as_ref().map_or(1, Rep::count);
            placements += n;
            area += i
                .placement
                .transform(pt(0, 0))
                .apply_rect(&leaf_box)
                .unwrap()
                .area()
                * u128::from(n);
            Control::Continue
        })
        .unwrap();
    assert_eq!((placements, area), (640, 640 * 100 * 60));
    // MID is about 8,000 units across: under the node threshold (8 px) at a feature size of 1,000 or
    // more, and 4,000 is well inside it.
    let q = Query {
        min_feature: 4_000,
        ..Query::flat(mid)
    };
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    let nodes: Vec<&CellBox> = out.boxes.iter().filter(|b| b.area.is_some()).collect();
    assert_eq!(nodes.len(), 1, "{:?}", out.boxes);
    assert_eq!(nodes[0].cell, mid);
    assert_eq!(nodes[0].count, placements);
    assert_eq!(nodes[0].area, Some(area as u64));
    assert_eq!(stats.nodes_summarised, 1);
    // Only the 40 x 40 rectangle MID has of its own is left, and it is a density.
    assert_eq!(stats.blocks_inflated, 0);
    assert_eq!(
        density_count(&out, layer(2)) + shape_count(&out, layer(2)),
        1
    );
}

#[test]
fn node_summaries_scale_with_a_magnified_top() {
    let b = build_bytes(&lattice(1, 640), &IndexOptions::default());
    let mid = cell_named(&b.idx, "MID");
    let mut q = Query {
        min_feature: 100_000,
        ..Query::flat(mid)
    };
    let (plain, _) = run(&b.idx, &q, &QueryOptions::with_lod());
    q.transform.magnification = 3.0;
    q.min_feature = 300_000;
    let (big, _) = run(&b.idx, &q, &QueryOptions::with_lod());
    let a = plain.boxes.iter().find(|b| b.area.is_some()).unwrap();
    let c = big.boxes.iter().find(|b| b.area.is_some()).unwrap();
    assert_eq!(a.count, c.count);
    assert_eq!(c.area.unwrap(), a.area.unwrap() * 9);
}

#[test]
fn node_summaries_conserve_every_placement() {
    let b = build_bytes(&lattice(3, 900), &IndexOptions::default());
    let total = 9 * 900;
    let want = expanded_totals(&b.idx, &b.idx.top_cells()).unwrap()[&cell_named(&b.idx, "TOP")]
        [&(1, 0, false)];
    assert_eq!(want, total);
    let all = rect(0, 0, 3 * 70_000, 3 * 70_000);
    for min_feature in [1, 40, 150, 500, 2_000, 8_000, 50_000, 400_000] {
        for region in [
            None,
            Some(all),
            Some(rect(60_000, 60_000, 140_000, 140_000)),
        ] {
            let q = top_query(&b.idx, min_feature, region);
            let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
            if region.is_none() {
                assert_eq!(
                    leaf_total(&b.idx, &out),
                    total,
                    "min_feature {min_feature}: {stats:?}"
                );
            }
            // Every box with an area is a whole number of placements and lies in the region.
            for n in out.boxes.iter().filter(|n| n.area.is_some()) {
                assert!(n.count > 0);
                if let Some(r) = region {
                    assert!(
                        r.intersects(&n.bbox) && r.min.x <= n.bbox.min.x && n.bbox.max.x <= r.max.x
                    );
                }
            }
        }
    }
}

#[test]
fn big_nodes_are_walked_down_and_small_ones_are_not_read() {
    let b = build_bytes(&lattice(1, 4_096), &IndexOptions::default());
    let mid = cell_named(&b.idx, "MID");
    // 64 leaves of 64 placements; MID is 19,200 units across.
    let leaves = 64;
    let edge = |min_feature| {
        let q = Query {
            min_feature,
            ..Query::flat(mid)
        };
        run(&b.idx, &q, &QueryOptions::with_lod())
    };
    // Under the threshold at the root: nothing is read.
    let (out, stats) = edge(10_000);
    assert_eq!((stats.blocks_inflated, stats.nodes_summarised), (0, 1));
    assert_eq!(leaf_total(&b.idx, &out), 4_096);
    // Leaf nodes of 8 x 8 placements are about 2,400 units: summarised at 700 (3.4 px, inside the
    // node threshold of 8).
    let (out, stats) = edge(700);
    assert_eq!(stats.blocks_inflated, 0);
    assert!(stats.nodes_summarised > 1 && stats.nodes_summarised <= leaves);
    assert_eq!(leaf_total(&b.idx, &out), 4_096);
    // One unit a pixel: nothing is under a threshold, so every block is read and every LEAF drawn.
    let (out, stats) = edge(1);
    assert_eq!(stats.nodes_summarised, 0);
    assert_eq!(stats.blocks_inflated, leaves);
    assert_eq!(shape_count(&out, layer(1)), 4_096);
}

#[test]
fn a_node_cut_by_the_region_is_walked_down_not_summarised_whole() {
    let b = build_bytes(&lattice(1, 4_096), &IndexOptions::default());
    // A window that cuts through the middle of the lattice.
    let window = rect(5_000, 5_000, 12_000, 12_000);
    let q = top_query(&b.idx, 700, Some(window));
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    for n in out.boxes.iter().filter(|n| n.area.is_some()) {
        assert!(
            window.min.x <= n.bbox.min.x
                && window.min.y <= n.bbox.min.y
                && n.bbox.max.x <= window.max.x
                && n.bbox.max.y <= window.max.y,
            "{n:?} leaves the window"
        );
    }
    assert!(stats.nodes_summarised > 0 && stats.blocks_inflated > 0);
    // A placement is counted once whichever way it came out, and none outside the window.
    let exact = {
        let q = top_query(&b.idx, 0, Some(window));
        let (o, _) = run(&b.idx, &q, &QueryOptions::default());
        shape_count(&o, layer(1))
    };
    let lod = leaf_total(&b.idx, &out);
    // The nodes at the edge are cut, so the total can only fall short, by what the cut leaves out.
    assert!(lod <= exact + (exact / 4), "{lod} against {exact}");
    assert!(lod * 2 > exact, "{lod} against {exact}");
}

// ---------------------------------------------------------------------------------------
// Instances.
// ---------------------------------------------------------------------------------------

#[test]
fn the_instance_threshold_scales_with_pixels() {
    let b = build_bytes(&lattice(1, 64), &IndexOptions::default());
    let mid = cell_named(&b.idx, "MID");
    // LEAF is 100 across: 2.5 pixels at a feature size of 40.
    let q = Query {
        min_feature: 40,
        ..Query::flat(mid)
    };
    let only_instances = |px| QueryOptions {
        lod_instance_px: px,
        ..QueryOptions::default()
    };
    let (out, stats) = run(&b.idx, &q, &only_instances(0));
    assert_eq!(stats.instances_summarised, 0);
    assert_eq!(
        shape_count(&out, layer(1)) + density_count(&out, layer(1)),
        64
    );
    let (out, stats) = run(&b.idx, &q, &only_instances(2));
    assert_eq!(stats.instances_summarised, 0, "100 is not under 2 x 40");
    assert_eq!(
        shape_count(&out, layer(1)) + density_count(&out, layer(1)),
        64
    );
    let (out, stats) = run(&b.idx, &q, &only_instances(3));
    assert_eq!(stats.instances_summarised, 64);
    assert_eq!(
        shape_count(&out, layer(1)) + density_count(&out, layer(1)),
        0
    );
    let leaf = cell_named(&b.idx, "LEAF");
    assert_eq!(
        out.boxes
            .iter()
            .filter(|b| b.cell == leaf)
            .map(|b| b.count)
            .sum::<u64>(),
        64
    );
}

#[test]
fn a_cell_box_of_copies_carries_the_area_of_one_copy() {
    // 64 copies of LEAF (100 x 60) in MID, summarised as copies at a feature size of 40 x 3.
    let b = build_bytes(&lattice(1, 64), &IndexOptions::default());
    let mid = cell_named(&b.idx, "MID");
    let q = Query {
        min_feature: 40,
        ..Query::flat(mid)
    };
    let copies = QueryOptions {
        lod_instance_px: 3,
        ..QueryOptions::default()
    };
    let (out, _) = run(&b.idx, &q, &copies);
    assert!(!out.boxes.is_empty());
    for bx in &out.boxes {
        assert!(bx.area.is_none());
        assert_eq!(bx.child_area, 100 * 60);
    }
    // A node summary carries no area of one copy.
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    let mid = cell_named(&b.idx, "MID");
    let q = Query {
        min_feature: 4_000,
        ..Query::flat(mid)
    };
    let (out, _) = run(&b.idx, &q, &QueryOptions::with_lod());
    let nodes: Vec<&CellBox> = out.boxes.iter().filter(|b| b.area.is_some()).collect();
    assert_eq!(nodes.len(), 1);
    assert!(nodes.iter().all(|n| n.child_area == 0));
}

#[test]
fn a_merged_repetition_box_keeps_the_area_of_one_copy() {
    // One long explicit repetition: its pieces merge into the box of the piece before.
    let offsets: Vec<Point> = (0..20_000)
        .map(|k| pt(if k == 0 { 0 } else { 200 }, 0))
        .collect();
    let rep = Repetition::Explicit { offsets };
    let bytes = bytes_of(&library(vec![
        cell("TOP", vec![place("LEAF", pt(0, 0), Some(rep))]),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]));
    let b = build_bytes(&bytes, &IndexOptions::default());
    let q = Query {
        min_feature: 40,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    let copies = QueryOptions {
        lod_instance_px: 3,
        ..QueryOptions::default()
    };
    let (out, _) = run(&b.idx, &q, &copies);
    let leaf = cell_named(&b.idx, "LEAF");
    let total: u64 = out
        .boxes
        .iter()
        .filter(|x| x.cell == leaf)
        .map(|x| x.count)
        .sum();
    assert_eq!(total, 20_000);
    for bx in out.boxes.iter().filter(|x| x.cell == leaf) {
        assert_eq!(bx.child_area, 100 * 60);
    }
}

// ---------------------------------------------------------------------------------------
// Work counters on a lot of instances.
// ---------------------------------------------------------------------------------------

/// 20 x 20 MIDs of 50,000 LEAF placements each: 20 million instances in the walk, 50,400 records.
fn twenty_million() -> Built {
    build_bytes(&lattice(20, 50_000), &IndexOptions::default())
}

#[test]
fn a_whole_die_of_twenty_million_instances_reads_no_instance_blocks() {
    let b = twenty_million();
    let top = cell_named(&b.idx, "TOP");
    let die = b.idx.cell(top).unwrap().bbox.unwrap();
    let totals = expanded_totals(&b.idx, &[top]).unwrap();
    assert_eq!(totals[&top][&(1, 0, false)], 20_000_000);

    // A 128 pixel wide view of the die.
    let px = die.width().div_ceil(128);
    let pixels = 128 * die.height().div_ceil(px);
    let q = top_query(&b.idx, px, Some(die));
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    // Only the top cell's own 400 placements, in 7 blocks, are read: each MID is a few pixels
    // across, so TOP's nodes are not under the threshold but everything below them is.
    assert!(stats.blocks_inflated <= 7, "{stats:?}");
    assert!(stats.nodes_summarised > 0);
    // Every placement is counted once, and what was emitted is a few boxes per pixel at most.
    assert_eq!(leaf_total(&b.idx, &out), 20_000_000);
    assert!(
        (out.boxes.len() as u64) <= 8 * pixels,
        "{} boxes for {pixels} pixels",
        out.boxes.len()
    );
    assert!(stats.instances_visited <= 400);
}

#[test]
fn a_one_percent_window_reads_a_bounded_number_of_blocks_and_shapes() {
    let b = twenty_million();
    let top = cell_named(&b.idx, "TOP");
    let die = b.idx.cell(top).unwrap().bbox.unwrap();
    // A tenth of the die a side, in the middle: about 4 MIDs' worth, 128 pixels across.
    let (cx, cy) = ((die.min.x + die.max.x) / 2, (die.min.y + die.max.y) / 2);
    let (hw, hh) = (die.width() as i64 / 20, die.height() as i64 / 20);
    let window = rect(cx - hw, cy - hh, cx + hw, cy + hh);
    let px = window.width().div_ceil(128);
    let q = top_query(&b.idx, px, Some(window));
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    // The window's edge cuts nodes, and only those are read: far fewer blocks than the
    // 782 a MID has, and a handful of drawn shapes.
    assert!(stats.blocks_inflated <= 400, "{stats:?}");
    assert!(stats.shapes <= 20_000, "{stats:?}");
    assert!(out.boxes.len() <= 20_000, "{} boxes", out.boxes.len());
    // And it is the same count of LEAF placements the window holds, to within the cut nodes.
    let (exact_out, _) = run(
        &b.idx,
        &Query {
            min_feature: 0,
            ..q.clone()
        },
        &QueryOptions {
            max_instances: u64::MAX,
            ..QueryOptions::default()
        },
    );
    let want = shape_count(&exact_out, layer(1));
    let got = leaf_total(&b.idx, &out);
    assert!(
        got <= want + want / 10 && got * 10 >= want * 9,
        "{got} against {want}"
    );
}

#[test]
fn zoomed_in_far_enough_the_level_of_detail_changes_nothing() {
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    // 700 units across at 0.5 units a pixel.
    let window = rect(100, 100, 800, 800);
    let q = top_query(&b.idx, 1, Some(window));
    let (a, sa) = run(&b.idx, &q, &QueryOptions::default());
    let (c, sc) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert_eq!(a.shapes, c.shapes);
    assert_eq!(a.dens, c.dens);
    assert_eq!(sa.shapes, sc.shapes);
    assert_eq!(sc.nodes_summarised, 0);
}

#[test]
fn the_cell_cache_size_does_not_change_what_a_view_gets() {
    let b = build_bytes(&lattice(3, 400), &IndexOptions::default());
    let q = top_query(&b.idx, 500, None);
    let big = QueryOptions::with_lod();
    let none = QueryOptions {
        cell_cache_bytes: 0,
        ..QueryOptions::with_lod()
    };
    let (a, _) = run(&b.idx, &q, &big);
    let (c, _) = run(&b.idx, &q, &none);
    assert_eq!(a.shapes, c.shapes);
    assert_eq!(a.boxes, c.boxes);
    assert_eq!(a.dens, c.dens);
}

// ---------------------------------------------------------------------------------------
// Tiles.
// ---------------------------------------------------------------------------------------

/// Unit squares at a pitch of 3 on layer 1 and 20 x 20 squares at a pitch of 100 on layer 2:
/// `n * n` of each, none overlapping.
fn squares(n: i64) -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..n {
        for j in 0..n {
            els.push(rectangle(1, 3 * i, 3 * j, 1, 1));
            els.push(rectangle(2, 100 * i, 100 * j, 20, 20));
        }
    }
    bytes_of(&library(vec![cell("TOP", els)]))
}

fn small_tiles() -> IndexOptions {
    IndexOptions {
        tile_all: true,
        leaf_target_shapes: 64,
        ..IndexOptions::default()
    }
}

/// The area of `key` a query shows: its densities', its coverage grids' (each cell as full as its
/// value, cut to the region as a consumer that draws into it cuts it) and its shapes' boxes.
fn total_area(out: &Out, key: LayerKey) -> f64 {
    let mut grids = 0.0;
    for g in &out.grids {
        for (k, l) in g.layers.iter().enumerate() {
            if l.key != Some(key) {
                continue;
            }
            for oy in 0..g.side as usize {
                for ox in 0..g.side as usize {
                    let cell = g.cell_rect(ox, oy);
                    let shown = match out.region {
                        Some(r) => cell.intersection(&r).map_or(0, |c| c.area()),
                        None => cell.area(),
                    };
                    grids += f64::from(g.value(k, ox, oy)) / f64::from(l.top) * shown as f64;
                }
            }
        }
    }
    grids
        + out
            .dens
            .iter()
            .filter(|d| d.key == key)
            .map(|d| d.area as f64)
            .sum::<f64>()
        + out.shapes.get(&key).map_or(0.0, |v| {
            v.iter()
                .map(|p| {
                    let r = Rect::bounding(p.iter().copied()).unwrap();
                    r.area() as f64
                })
                .sum()
        })
}

#[test]
fn tiles_far_below_a_pixel_come_from_their_summaries() {
    let b = build_bytes(&squares(60), &small_tiles());
    let top = cell_named(&b.idx, "TOP");
    let die = b.idx.cell(top).unwrap().bbox.unwrap();
    let q = Query {
        region: Some(die),
        min_feature: 1_000,
        ..Query::flat(top)
    };
    let (a, sa) = run(&b.idx, &q, &QueryOptions::default());
    let wide = QueryOptions {
        lod_tile_px: 8,
        ..QueryOptions::default()
    };
    let (c, sc) = run(&b.idx, &q, &wide);
    assert!(sc.tiles_summarised >= sa.tiles_summarised);
    assert!(sc.tiles_read <= sa.tiles_read);
    for key in [layer(1), layer(2)] {
        assert_eq!(
            shape_count(&a, key) + density_count(&a, key),
            shape_count(&c, key) + density_count(&c, key),
            "shapes are conserved"
        );
    }
}

#[test]
fn tiles_drawn_from_coverage_hold_the_same_area_without_being_read() {
    let b = build_bytes(&squares(60), &small_tiles());
    let top = cell_named(&b.idx, "TOP");
    let die = b.idx.cell(top).unwrap().bbox.unwrap();
    // Layer 1 is 3,600 unit squares and layer 2 is 3,600 squares of 400: true areas.
    let want = [(layer(1), 3_600.0), (layer(2), 3_600.0 * 400.0)];
    // A region that holds the whole die with room to spare, so no grid cell is cut by it.
    let wide = rect(
        die.min.x - 5_000,
        die.min.y - 5_000,
        die.max.x + 5_000,
        die.max.y + 5_000,
    );
    for min_feature in [60, 250, 600] {
        let q = Query {
            region: Some(wide),
            min_feature,
            ..Query::flat(top)
        };
        let (plain, _) = run(&b.idx, &q, &QueryOptions::default());
        let (grid, gs) = run(&b.idx, &q, &QueryOptions::with_lod());
        for (key, area) in want {
            let got = total_area(&grid, key);
            assert!(
                (got - area).abs() <= area * 0.02 + 1.0,
                "min_feature {min_feature} {key:?}: {got} against {area} ({gs:?})"
            );
            assert_eq!(
                shape_count(&plain, key) + density_count(&plain, key),
                shape_count(&grid, key) + density_count(&grid, key),
                "min_feature {min_feature} {key:?}: counts"
            );
        }
        // Tiles are 512 across, a coverage cell 32: drawn from the grid at 250 (500 is the
        // reach, so the tile itself is too big to sum) and summed whole at 600.
        match min_feature {
            250 => assert!(
                gs.tiles_from_coverage > 0 && gs.tiles_summarised == 0,
                "{gs:?}"
            ),
            600 => assert!(
                gs.tiles_summarised > 0 && gs.tiles_from_coverage == 0,
                "{gs:?}"
            ),
            _ => {}
        }
    }
}

#[test]
fn a_coverage_view_decodes_far_fewer_tiles() {
    let b = build_bytes(&squares(80), &small_tiles());
    let top = cell_named(&b.idx, "TOP");
    let die = b.idx.cell(top).unwrap().bbox.unwrap();
    let q = Query {
        region: Some(die),
        min_feature: die.width() / 64,
        ..Query::flat(top)
    };
    let (_, plain) = run(&b.idx, &q, &QueryOptions::default());
    let (_, lod) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert!(plain.tiles_read > 8, "{plain:?}");
    assert!(
        lod.tiles_read * 4 <= plain.tiles_read,
        "{} tiles read against {}",
        lod.tiles_read,
        plain.tiles_read
    );
    assert!(lod.tiles_from_coverage > 0);
}

#[test]
fn a_coverage_cell_cut_by_the_region_keeps_only_the_share_inside() {
    let b = build_bytes(&squares(60), &small_tiles());
    let top = cell_named(&b.idx, "TOP");
    // A strip 10 units wide between two columns of 20-unit squares: it holds none of layer 2, and
    // a cell that keeps its whole area would show the area of everything in the cell.
    let strip = rect(2_040, 0, 2_050, 5_920);
    let q = Query {
        region: Some(strip),
        min_feature: 250,
        ..Query::flat(top)
    };
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert!(stats.tiles_from_coverage > 0, "{stats:?}");
    let got = total_area(&out, layer(2));
    // Layer 2 covers 4 % of the die; the strip is 59,200 units square.
    assert!(
        got <= 0.06 * strip.area() as f64,
        "{got} in {}",
        strip.area()
    );
}

// ---------------------------------------------------------------------------------------
// Fine tile grids and cell rasters.
// ---------------------------------------------------------------------------------------

/// A 40 x 40 lattice of abutting 10 x 10 squares on layer 1 (1,600 shapes: a fine grid) and five
/// 50 x 50 squares on layer 2, over `0..=400`.
fn dense_lattice() -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..40 {
        for j in 0..40 {
            els.push(rectangle(1, 10 * i, 10 * j, 10, 10));
        }
    }
    for (x, y) in [(0, 0), (100, 0), (200, 0), (300, 0), (350, 350)] {
        els.push(rectangle(2, x, y, 50, 50));
    }
    bytes_of(&library(vec![cell("TOP", els)]))
}

fn tiled() -> IndexOptions {
    IndexOptions {
        tile_all: true,
        ..IndexOptions::default()
    }
}

/// The area a layer's grids cover, in output units, and the shapes they stand for.
fn grid_area(out: &Out, key: LayerKey) -> (f64, u64) {
    let mut area = 0.0;
    let mut count = 0;
    for g in &out.grids {
        for (k, l) in g
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| l.key == Some(key))
        {
            count += l.count;
            for oy in 0..g.side as usize {
                for ox in 0..g.side as usize {
                    let v = f64::from(g.value(k, ox, oy)) / f64::from(l.top);
                    area += v * g.cell_rect(ox, oy).area() as f64;
                }
            }
        }
    }
    (area, count)
}

#[test]
fn the_new_thresholds_are_documented_and_off_by_default() {
    let o = QueryOptions::default();
    assert_eq!(o.lod_raster_px, 0);
    assert_eq!(o.raster_cache_bytes, 16 << 20);
    assert_eq!(QueryOptions::with_lod().lod_raster_px, 32);
}

#[test]
fn a_tile_between_the_coarse_grid_and_its_shapes_is_drawn_from_its_fine_grids() {
    let b = build_bytes(&dense_lattice(), &tiled());
    let top = cell_named(&b.idx, "TOP");
    // A 6.3-unit fine cell is under the 16 of two pixels at 8 and the 32-unit coarse cell is
    // over it, so only the fine grid is in reach.
    let q = Query {
        region: Some(rect(-100, -100, 600, 600)),
        min_feature: 8,
        ..Query::flat(top)
    };
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert_eq!(stats.tiles_from_fine_coverage, 1, "{stats:?}");
    assert_eq!(stats.tiles_from_coverage, 0);
    assert_eq!(stats.coverage_grids, out.grids.len() as u64);
    assert_eq!(out.grids.len(), 1, "one grid for the tile part");
    assert_eq!(out.grids[0].layers.len(), 2, "a layer each");
    let (area, count) = grid_area(&out, layer(1));
    assert_eq!(count, 1_600);
    assert!(
        (area - 160_000.0).abs() <= 0.02 * 160_000.0,
        "grid covers {area}, the squares 160000"
    );
    let (area2, count2) = grid_area(&out, layer(2));
    assert_eq!(count2, 5);
    assert!(
        (area2 - 12_500.0).abs() <= 0.05 * 12_500.0,
        "grid covers {area2}, the squares 12500"
    );
    // No shape is read: every layer is drawn from its grid.
    assert_eq!(stats.shapes, 0);
    assert_eq!(stats.tiles_read, 0);
    // Pooled to at most two pixels: 64 cells of 6.3 units pooled by two is 32 cells of 12.5.
    assert_eq!(out.grids[0].side, 32);
}

#[test]
fn fine_grids_need_the_level_of_detail_and_a_cell_within_reach() {
    let b = build_bytes(&dense_lattice(), &tiled());
    let top = cell_named(&b.idx, "TOP");
    let q = |m| Query {
        region: Some(rect(-100, -100, 600, 600)),
        min_feature: m,
        ..Query::flat(top)
    };
    // Off: no grids.
    let (out, stats) = run(&b.idx, &q(8), &QueryOptions::default());
    assert!(out.grids.is_empty() && stats.tiles_from_fine_coverage == 0);
    // A cell of 6.3 units against a reach of 2 pixels of 1: the shapes are read.
    let (out, stats) = run(&b.idx, &q(1), &QueryOptions::with_lod());
    assert!(
        out.grids.is_empty() && stats.tiles_from_fine_coverage == 0,
        "{stats:?}"
    );
    assert_eq!(
        shape_count(&out, layer(1)) + density_count(&out, layer(1)),
        1_600
    );
    // Without a feature size nothing is summarised.
    let (out, stats) = run(&b.idx, &q(0), &QueryOptions::with_lod());
    assert!(out.grids.is_empty() && stats.tiles_from_fine_coverage == 0);
    assert_eq!(shape_count(&out, layer(1)), 1_600);
}

#[test]
fn a_fine_view_is_the_same_each_time() {
    let b = build_bytes(&dense_lattice(), &tiled());
    let top = cell_named(&b.idx, "TOP");
    let q = Query {
        min_feature: 5,
        ..Query::flat(top)
    };
    let (a, _) = run(&b.idx, &q, &QueryOptions::with_lod());
    let (c, _) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert_eq!(a.grids, c.grids);
    assert!(!a.grids.is_empty());
}

fn oriented(name: &str, at: Point, flip: bool, angle_deg: f64, rep: Option<Repetition>) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip,
        magnification: 1.0,
        angle_deg,
        repetition: rep,
        properties: vec![],
    })
}

/// A cell of 600 x 400 with a lopsided layer 1 (three rectangles in the lower left, none
/// elsewhere), a layer 2 square at the top right and enough padding on layer 3 to be worth a
/// raster.
fn lopsided() -> Cell {
    let mut els = vec![
        rectangle(1, 0, 0, 200, 100),
        rectangle(1, 0, 100, 100, 100),
        rectangle(1, 100, 100, 50, 50),
        rectangle(2, 500, 300, 100, 100),
    ];
    for i in 0..8 {
        els.push(rectangle(3, 20 + 70 * i, 200, 20, 20));
    }
    cell("CELL", els)
}

/// The centre of mass of layer `key` in a grid, by cell centres.
fn centroid(g: &CoverageGrid, key: LayerKey) -> (f64, f64) {
    let (mut sx, mut sy, mut w) = (0.0, 0.0, 0.0);
    for (k, l) in g
        .layers
        .iter()
        .enumerate()
        .filter(|(_, l)| l.key == Some(key))
    {
        for oy in 0..g.side as usize {
            for ox in 0..g.side as usize {
                let v = f64::from(g.value(k, ox, oy)) / f64::from(l.top);
                let r = g.cell_rect(ox, oy);
                let a = v * r.area() as f64;
                sx += a * (r.min.x + r.max.x) as f64 / 2.0;
                sy += a * (r.min.y + r.max.y) as f64 / 2.0;
                w += a;
            }
        }
    }
    (sx / w, sy / w)
}

#[test]
fn a_raster_is_laid_the_way_the_placement_turns_and_mirrors_the_cell() {
    let spots: Vec<(Point, bool, f64)> = [
        (false, 0.0),
        (false, 90.0),
        (false, 180.0),
        (false, 270.0),
        (true, 0.0),
        (true, 90.0),
        (true, 180.0),
        (true, 270.0),
    ]
    .iter()
    .enumerate()
    .map(|(i, &(flip, angle))| (pt(10_000 * (i as i64 + 1), 10_000), flip, angle))
    .collect();
    let mut top: Vec<Element> = spots
        .iter()
        .map(|&(at, flip, angle)| oriented("CELL", at, flip, angle, None))
        .collect();
    top.push(rectangle(9, 0, 0, 10, 10));
    let b = build_bytes(
        &bytes_of(&library(vec![cell("TOP", top), lopsided()])),
        &IndexOptions::default(),
    );
    let q = Query {
        // 600 units over 20 pixels: a placement is 20 pixels across, a raster cell 0.6.
        min_feature: 30,
        texts: false,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    let (grids, gs) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert_eq!(gs.instances_from_cell_raster, 8, "{gs:?}");
    assert_eq!(gs.cell_rasters_built, 1);
    let exact_opts = QueryOptions {
        lod_raster_px: 0,
        ..QueryOptions::with_lod()
    };
    let q_exact = Query {
        min_feature: 1,
        ..q.clone()
    };
    let (exact, es) = run(&b.idx, &q_exact, &exact_opts);
    assert_eq!(es.instances_from_cell_raster, 0);
    for (k, &(at, ..)) in spots.iter().enumerate() {
        // The placement's grids lie within 1,000 units of its origin.
        let near = |bb: &Rect| {
            (bb.min.x - at.x).abs() < 1_000 && (bb.min.y - at.y).abs() < 1_000
                || (bb.max.x - at.x).abs() < 1_000 && (bb.max.y - at.y).abs() < 1_000
        };
        let mine: Vec<&CoverageGrid> = grids.grids.iter().filter(|g| near(&g.bbox)).collect();
        assert_eq!(mine.len(), 1, "placement {k}");
        let (cx, cy) = centroid(mine[0], layer(1));
        // The exact centre of mass of the same placement's rectangles.
        let (mut sx, mut sy, mut w) = (0.0, 0.0, 0.0);
        for poly in exact.shapes.get(&layer(1)).unwrap() {
            let r = Rect::bounding(poly.iter().copied()).unwrap();
            if !near(&r) {
                continue;
            }
            let a = r.area() as f64;
            sx += a * (r.min.x + r.max.x) as f64 / 2.0;
            sy += a * (r.min.y + r.max.y) as f64 / 2.0;
            w += a;
        }
        let (ex, ey) = (sx / w, sy / w);
        // One raster cell of the level used is 75 units across.
        assert!(
            (cx - ex).abs() < 40.0 && (cy - ey).abs() < 40.0,
            "placement {k}: raster centre ({cx}, {cy}), shapes ({ex}, {ey})"
        );
    }
}

/// `n` x `n` placements of `CELL` (12 rectangles on three layers, 400 x 400) on a lattice of 1,000.
fn array_of_cells(n: u64) -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..4 {
        els.push(rectangle(1, 50 * i, 0, 40, 400));
    }
    for i in 0..4 {
        els.push(rectangle(2, 0, 100 * i, 400, 40));
    }
    for i in 0..4 {
        els.push(rectangle(3, 20 + 90 * i, 20 + 90 * i, 30, 30));
    }
    let rep = Repetition::Grid {
        cols: n,
        rows: n,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    bytes_of(&library(vec![
        cell("TOP", vec![place("CELL", pt(0, 0), Some(rep))]),
        cell("CELL", els),
    ]))
}

#[test]
fn placements_between_two_and_thirty_two_pixels_share_one_raster() {
    let b = build_bytes(&array_of_cells(20), &IndexOptions::default());
    let top = cell_named(&b.idx, "TOP");
    // 400 units at 40 per pixel is ten pixels.
    let q = Query {
        min_feature: 40,
        texts: false,
        ..Query::flat(top)
    };
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert_eq!(stats.instances_from_cell_raster, 400, "{stats:?}");
    assert_eq!(stats.cell_rasters_built, 1);
    assert_eq!(stats.instances_visited, 0);
    assert_eq!(stats.shapes, 0);
    assert_eq!(out.grids.len(), 400, "a grid per placement");
    assert!(out.grids.iter().all(|g| g.layers.len() == 3));
    // The placements share their layers.
    assert!(std::sync::Arc::ptr_eq(
        &out.grids[0].layers,
        &out.grids[399].layers
    ));
    // What they cover is what the cells hold: 4 bars of 40 x 400 on layer 1, 4 of 400 x 40 on
    // layer 2 and 4 squares of 30 on layer 3.
    for (key, per_cell, rects) in [
        (layer(1), 4.0 * 40.0 * 400.0, 4),
        (layer(2), 4.0 * 400.0 * 40.0, 4),
        (layer(3), 4.0 * 30.0 * 30.0, 4),
    ] {
        let (area, count) = grid_area(&out, key);
        let want = 400.0 * per_cell;
        assert!(
            (area - want).abs() <= 0.03 * want,
            "{key:?}: {area} against {want}"
        );
        assert_eq!(count, 400 * rects);
    }
    // Zoomed out to under two pixels the placements are plain boxes and the raster is not built.
    let far = Query {
        min_feature: 400,
        ..q.clone()
    };
    let (_, far_stats) = run(&b.idx, &far, &QueryOptions::with_lod());
    assert_eq!(far_stats.cell_rasters_built, 0);
    assert_eq!(far_stats.instances_from_cell_raster, 0);
    // Close enough that a placement is over 32 pixels it is descended into.
    let near = Query {
        min_feature: 10,
        ..q
    };
    let (near_out, near_stats) = run(&b.idx, &near, &QueryOptions::with_lod());
    assert_eq!(near_stats.instances_from_cell_raster, 0);
    assert_eq!(near_stats.instances_visited, 400);
    assert!(near_out.grids.is_empty());
}

#[test]
fn rasters_are_the_same_whether_the_cache_keeps_them_or_not() {
    // Fifty different cells of enough shapes, each placed twice.
    let mut cells = Vec::new();
    let mut top = Vec::new();
    for c in 0..50i64 {
        let name = format!("C{c}");
        let els: Vec<Element> = (0..10)
            .map(|i| rectangle(1 + (i % 3) as u64, 40 * i, 10 * c % 90, 30, 30))
            .collect();
        cells.push(cell(&name, els));
        top.push(place(&name, pt(1_000 * c, 0), None));
        top.push(place(&name, pt(1_000 * c, 2_000), None));
    }
    let mut all = vec![cell("TOP", top)];
    all.extend(cells);
    let b = build_bytes(&bytes_of(&library(all)), &IndexOptions::default());
    let q = Query {
        min_feature: 20,
        texts: false,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    let roomy = QueryOptions::with_lod();
    let tight = QueryOptions {
        raster_cache_bytes: 1,
        ..QueryOptions::with_lod()
    };
    let (a, sa) = run(&b.idx, &q, &roomy);
    let (c, sc) = run(&b.idx, &q, &tight);
    assert_eq!(sa.cell_rasters_built, 50);
    assert!(sc.cell_rasters_built > 50, "{sc:?}");
    assert_eq!(a.grids, c.grids);
    assert_eq!(a.shapes, c.shapes);
    assert_eq!(sa.instances_from_cell_raster, 100);
}

#[test]
fn a_cell_refused_a_raster_at_one_size_is_still_rastered_at_another() {
    // BIG holds 300 LEAF, one layer each, spread over a 600 unit box. Seen from afar its raster is
    // built from the LEAF as boxes and stays under the layer limit; seen closer, the LEAF are read
    // and it has too many layers to be a raster. BIG is placed at two sizes (magnification 1 and
    // 8), with other rasterable cells between, so a cache that drops what it holds meets BIG at
    // the small size again after it has been refused the large one.
    let mut cells = Vec::new();
    let mut big: Vec<Element> = vec![rectangle(400, 0, 0, 600, 600)];
    for k in 0..300i64 {
        let name = format!("LEAF{k}");
        cells.push(cell(&name, vec![rectangle(1 + k as u64, 0, 0, 100, 100)]));
        big.push(place(&name, pt((k * 37) % 500, (k * 91) % 500), None));
    }
    cells.push(cell("BIG", big));
    let magnified = |x: i64, y: i64, m: f64| {
        Element::Placement(rectilis_oasis::Placement {
            cell: NameRef::Name("BIG".into()),
            at: pt(x, y),
            flip: false,
            magnification: m,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        })
    };
    let mut top = vec![
        magnified(0, 0, 1.0),
        magnified(6_000, 0, 8.0),
        magnified(30_000, 0, 1.0),
        magnified(30_000, 30_000, 1.0),
    ];
    for c in 0..6i64 {
        let name = format!("X{c}");
        let els: Vec<Element> = (0..10)
            .map(|i| rectangle(1 + (i % 3) as u64, 40 * i, 10 * c, 30, 30))
            .collect();
        cells.push(cell(&name, els));
        for at in [
            (8_000, 0),
            (8_000, 20_000),
            (30_000, 10_000),
            (12_000, 30_000),
        ] {
            top.push(place(&name, pt(at.0 + 1_500 * c, at.1), None));
        }
    }
    let mut all = vec![cell("TOP", top)];
    all.extend(cells);
    let b = build_bytes(&bytes_of(&library(all)), &IndexOptions::default());
    let q = Query {
        min_feature: 160,
        texts: false,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    let tight = QueryOptions {
        raster_cache_bytes: 1,
        ..QueryOptions::with_lod()
    };
    let (a, sa) = run(&b.idx, &q, &QueryOptions::with_lod());
    let (c, sc) = run(&b.idx, &q, &tight);
    assert!(sa.instances_from_cell_raster > 0, "{sa:?}");
    // How many placements are drawn from a raster must not depend on what the cache dropped.
    assert_eq!(
        (sa.instances_from_cell_raster, sa.instances_visited),
        (sc.instances_from_cell_raster, sc.instances_visited),
        "{sa:?} {sc:?}"
    );
    assert_eq!(a.boxes, c.boxes);
    assert_eq!(a.grids, c.grids);
    assert_eq!(a.shapes, c.shapes);
}

#[test]
fn rasters_of_cells_that_hold_cells_cover_what_those_hold() {
    // TOP has two MID, each a 40 x 40 box on layer 2 and 4 LEAF at a pitch of 100; a LEAF is 8
    // bars of 8 x 60 on layer 1 (3,840 square units, and 8 shapes: enough for a raster of its own).
    let leaf: Vec<Element> = (0..8).map(|i| rectangle(1, 8 * i, 0, 8, 60)).collect();
    let mid: Vec<Element> = (0..4)
        .map(|i| place("LEAF", pt(100 * i, 0), None))
        .chain([rectangle(2, 0, 100, 40, 40)])
        // Enough records for MID to get a raster of its own.
        .chain((0..4).map(|i| rectangle(3, 100 * i + 50, 100, 4, 4)))
        .collect();
    let top = vec![
        place("MID", pt(0, 0), None),
        place("MID", pt(5_000, 0), None),
    ];
    let b = build_bytes(
        &bytes_of(&library(vec![
            cell("TOP", top),
            cell("MID", mid),
            cell("LEAF", leaf),
        ])),
        &IndexOptions::default(),
    );
    // MID is 364 wide: 26 pixels at 14. Its raster is built at 16 cells a side, 23 units a cell,
    // which is no finer than the placement shows; a LEAF (64 wide) is a little under three of them,
    // so it is read and not summarised as a box.
    let q = Query {
        min_feature: 14,
        texts: false,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    let (out, stats) = run(&b.idx, &q, &QueryOptions::with_lod());
    // The cells inside a raster's cell are read, not rastered in turn: a raster is the same
    // wherever it is built.
    assert_eq!(stats.cell_rasters_built, 1, "{stats:?}");
    assert_eq!(stats.instances_from_cell_raster, 2);
    // The four LEAF in the one MID raster are read once, to build it.
    assert_eq!(stats.instances_visited, 4);
    let (area2, count2) = grid_area(&out, layer(2));
    assert!((area2 - 2.0 * 1_600.0).abs() <= 0.1 * 3_200.0, "{area2}");
    assert_eq!(count2, 2);
    let (area1, count1) = grid_area(&out, layer(1));
    let want = 2.0 * 4.0 * 3_840.0;
    assert!(
        (area1 - want).abs() <= 0.05 * want,
        "{area1} against {want}"
    );
    assert_eq!(count1, 2 * 4 * 8);
    assert!(
        out.grids
            .iter()
            .flat_map(|g| g.layers.iter())
            .all(|l| l.key.is_some()),
        "no neutral grid"
    );
}

#[test]
fn a_raster_is_built_no_finer_than_its_placement_shows() {
    // TOP places BIG twice; BIG holds 16 LEAF on a pitch of 100 (364 wide, a LEAF 64 wide), and a
    // LEAF is 8 bars. BIG is drawn at a size where its raster stands in for it, so one raster is
    // built from BIG's own query, and how many of the 16 LEAF that query reads depends on how
    // many raster cells the placement shows.
    let leaf: Vec<Element> = (0..8).map(|i| rectangle(1, 8 * i, 0, 8, 60)).collect();
    let big: Vec<Element> = (0..16)
        .map(|i| place("LEAF", pt(100 * (i % 4), 100 * (i / 4)), None))
        .collect();
    let top = vec![
        place("BIG", pt(0, 0), None),
        place("BIG", pt(5_000, 0), None),
    ];
    let b = build_bytes(
        &bytes_of(&library(vec![
            cell("TOP", top),
            cell("BIG", big),
            cell("LEAF", leaf),
        ])),
        &IndexOptions::default(),
    );
    let at = |min_feature: u64| {
        let q = Query {
            min_feature,
            texts: false,
            ..Query::flat(cell_named(&b.idx, "TOP"))
        };
        run(&b.idx, &q, &QueryOptions::with_lod())
    };
    // 10 pixels: 8 raster cells to a side, 46 units each, so a LEAF (64 wide) is under two of them
    // and is summarised as a box; nothing below BIG is read.
    let (_, small) = at(37);
    assert_eq!(small.cell_rasters_built, 1, "{small:?}");
    assert_eq!(small.instances_from_cell_raster, 2);
    assert_eq!(small.instances_visited, 0, "{small:?}");
    // 28 pixels: 16 cells to a side, a LEAF is over two of them and is read.
    let (_, large) = at(13);
    assert_eq!(large.cell_rasters_built, 1, "{large:?}");
    assert_eq!(large.instances_from_cell_raster, 2);
    assert_eq!(large.instances_visited, 16, "{large:?}");
    // The same view twice is the same raster, built the same way.
    let (a, _) = at(37);
    let (c, _) = at(37);
    assert_eq!(a.grids, c.grids);
}

#[test]
fn shapes_under_a_pixel_stay_near_where_they_are() {
    // Two clusters of fifty 10-unit squares a hundred thousand apart, in a cell of its own: at a
    // hundred units a pixel they are all under a pixel.
    let mut els: Vec<Element> = (0..50).map(|i| rectangle(1, 20 * i, 0, 10, 10)).collect();
    els.extend((0..50).map(|i| rectangle(1, 100_000 + 20 * i, 0, 10, 10)));
    let b = build_bytes(
        &bytes_of(&library(vec![cell("TOP", els)])),
        &IndexOptions::default(),
    );
    let q = Query {
        min_feature: 100,
        texts: false,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    // Off, one density holds the layer's shapes over the box of both clusters.
    let (plain, _) = run(&b.idx, &q, &QueryOptions::default());
    assert_eq!(plain.dens.len(), 1);
    assert!(plain.dens[0].bbox.width() > 100_000);
    // On, each cluster is a density (or a few) of its own: the shapes are all there, and none of
    // the boxes spans the gap.
    let (lod, _) = run(&b.idx, &q, &QueryOptions::with_lod());
    assert!(lod.dens.len() >= 2, "{:?}", lod.dens);
    assert_eq!(density_count(&lod, layer(1)), 100);
    assert_eq!(total_area(&lod, layer(1)), 100.0 * 100.0);
    for d in &lod.dens {
        assert!(d.bbox.width() <= 1_000, "{d:?}");
    }
}

/// C0 holds C1 holds ... C11, each child half its parent, ten rectangles in each cell. TOP places
/// C0 and, magnified 128 times, C7 (so both are 2^22 across); `c7_first` swaps the two.
fn chain(c7_first: bool) -> Vec<u8> {
    let mut cells = Vec::new();
    for n in 0..12u32 {
        let l = 1i64 << (22 - n);
        let mut els: Vec<Element> = (0..9)
            .map(|i| {
                rectangle(
                    1 + u64::from(n % 3),
                    i * l / 10,
                    0,
                    (l / 20) as u64,
                    (l / 4) as u64,
                )
            })
            .collect();
        if n < 11 {
            els.push(place(&format!("C{}", n + 1), pt(0, l / 2), None));
        } else {
            els.push(rectangle(1, 0, l / 2, (l / 4) as u64, (l / 4) as u64));
        }
        cells.push(cell(&format!("C{n}"), els));
    }
    let c0 = place("C0", pt(0, 0), None);
    let c7 = Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name("C7".into()),
        at: pt(1 << 23, 0),
        flip: false,
        magnification: 128.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![],
    });
    let top = if c7_first { vec![c7, c0] } else { vec![c0, c7] };
    let mut all = vec![cell("TOP", top)];
    all.extend(cells);
    bytes_of(&library(all))
}

/// The boxes of the grids a query delivers, with the cells of each of their layers.
type Grids = Vec<(Rect, Vec<Vec<u8>>)>;

fn chain_grids(idx: &Index, opts: &QueryOptions) -> Result<Grids, rectilis_index::IndexError> {
    let q = Query {
        min_feature: (1u64 << 22) / 16,
        texts: false,
        ..Query::flat(cell_named(idx, "TOP"))
    };
    let mut out = Vec::new();
    idx.query(&q, opts, &mut |e: QueryEvent| {
        if let QueryEvent::Coverage(gs) = e {
            for g in gs {
                out.push((g.bbox, g.layers.iter().map(|l| l.cells.to_vec()).collect()));
            }
        }
        Control::Continue
    })?;
    out.sort_by_key(|(b, _)| (b.min.x, b.min.y));
    Ok(out)
}

#[test]
fn a_raster_does_not_depend_on_the_cache_the_order_or_the_depth_it_was_built_at() {
    let a = build_bytes(&chain(false), &IndexOptions::default());
    let b = build_bytes(&chain(true), &IndexOptions::default());
    let roomy = QueryOptions {
        max_depth: 64,
        ..QueryOptions::with_lod()
    };
    let tight = QueryOptions {
        raster_cache_bytes: 1,
        ..roomy
    };
    let base = chain_grids(&a.idx, &roomy).unwrap();
    assert_eq!(base.len(), 2, "C0 and the magnified C7 are both rasters");
    assert_eq!(base, chain_grids(&a.idx, &tight).unwrap(), "cache size");
    assert_eq!(
        base,
        chain_grids(&b.idx, &roomy).unwrap(),
        "placement order"
    );
    assert_eq!(base, chain_grids(&b.idx, &tight).unwrap());
    // The depth limit is applied to a cached raster as to a built one, whatever came first.
    for depth in [9, 10, 11, 12, 13, 14, 20] {
        let o = QueryOptions {
            max_depth: depth,
            ..roomy
        };
        // A raster that is built at whatever level fits is the one built with room to spare.
        if let Ok(g) = chain_grids(&a.idx, &o) {
            assert_eq!(g, base, "max_depth {depth}");
        }
        let (x, y) = (
            chain_grids(&a.idx, &o).is_ok(),
            chain_grids(&b.idx, &o).is_ok(),
        );
        assert_eq!(x, y, "max_depth {depth}");
        let t = QueryOptions {
            max_depth: depth,
            ..tight
        };
        assert_eq!(
            x,
            chain_grids(&a.idx, &t).is_ok(),
            "max_depth {depth}, tight cache"
        );
        // A raster never refuses what a descent with the same level of detail accepts.
        let no_raster = QueryOptions {
            lod_raster_px: 0,
            ..o
        };
        if chain_grids(&a.idx, &no_raster).is_ok() {
            assert!(
                x,
                "max_depth {depth}: the raster is refused, the descent is not"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------
// A repetition below the level of detail has the area of its copies, not of its box.
// ---------------------------------------------------------------------------------------

#[test]
fn a_sparse_repetition_sums_to_the_area_of_the_same_shapes_written_one_by_one() {
    const N: i64 = 60;
    let rep = Repetition::Grid {
        cols: N as u64,
        rows: N as u64,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    let mut repeated = rectangle(1, 0, 0, 10, 10);
    let Element::Rectangle(r) = &mut repeated else {
        unreachable!()
    };
    r.repetition = Some(rep);
    let separate: Vec<Element> = (0..N)
        .flat_map(|i| (0..N).map(move |j| rectangle(1, 1_000 * i, 1_000 * j, 10, 10)))
        .collect();
    let a = build_bytes(
        &bytes_of(&library(vec![cell("TOP", vec![repeated])])),
        &IndexOptions::default(),
    );
    let b = build_bytes(
        &bytes_of(&library(vec![cell("TOP", separate)])),
        &IndexOptions::default(),
    );
    let whole = rect(0, 0, N * 1_000, N * 1_000);
    let half = rect(0, 0, N * 500, N * 1_000);
    for region in [None, Some(whole), Some(half)] {
        let mut seen = Vec::new();
        for built in [&a, &b] {
            let (out, _) = run(
                &built.idx,
                &top_query(&built.idx, 100, region),
                &QueryOptions::default(),
            );
            assert!(out.shapes.is_empty(), "nothing is big enough to draw");
            seen.push((total_area(&out, layer(1)), density_count(&out, layer(1))));
        }
        let (repeated_area, separate_area) = (seen[0].0, seen[1].0);
        if region != Some(half) {
            // Whole, the two are the same to rounding. Cut through the middle, the repetition's
            // box is cut and its copies are not, so it may count the whole of one it cuts.
            assert!(
                (repeated_area - separate_area).abs() <= separate_area * 0.01 + 1.0,
                "{region:?}: repeated {repeated_area}, separate {separate_area}"
            );
        }
        // Never a slab: the copies cover 1 % of their box.
        assert!(
            repeated_area <= 0.02 * (N * N * 1_000_000) as f64,
            "{seen:?}"
        );
    }
}

/// Every library to compare the two totals over: lattices, and seeded random libraries, a third
/// of them with placements of a cell that is never defined (a ghost).
fn totals_cases() -> Vec<(String, Vec<u8>)> {
    use rectilis_fixtures::{library_bytes, random_library};
    use rectilis_gds::{Element as GdsElement, Sref, Strans};
    let mut cases = vec![
        ("lattice 3 x 900".to_string(), lattice(3, 900)),
        ("lattice 1 x 5".to_string(), lattice(1, 5)),
    ];
    for seed in 0..24 {
        let mut lib = random_library(seed);
        if seed % 3 == 0 {
            for s in lib.structures.iter_mut().step_by(2) {
                s.elements.push(GdsElement::Sref(Sref {
                    sname: "RECTILIS_MISSING".into(),
                    strans: Strans::default(),
                    origin: pt(7, 7),
                    properties: vec![],
                }));
            }
        }
        cases.push((format!("random {seed}"), library_bytes(&lib).unwrap()));
    }
    cases
}

#[test]
fn top_totals_equal_the_expanded_totals_of_the_top() {
    use rectilis_index::totals::top_totals_with;
    let (mut tops, mut ghosts) = (0, 0);
    for (label, bytes) in totals_cases() {
        let b = build_bytes(&bytes, &IndexOptions::default());
        // Every cell as the top, ghosts included.
        for top in b.idx.cells() {
            ghosts += usize::from(b.idx.cell(top).unwrap().ghost);
            let want = expanded_totals(&b.idx, &[top])
                .unwrap()
                .remove(&top)
                .unwrap_or_default();
            let got = top_totals_with(&b.idx, top, None).unwrap();
            assert_eq!(got, want, "{label}, top {top:?}");
            tops += 1;
        }
    }
    assert!(ghosts > 0, "a ghost child was compared");
    assert!(tops > 100, "{tops} tops");
}

#[test]
fn top_totals_can_be_cancelled() {
    use rectilis_index::IndexError;
    use rectilis_index::model::CancelFlag;
    use rectilis_index::totals::top_totals_with;
    let b = build_bytes(&lattice(3, 900), &IndexOptions::default());
    let top = cell_named(&b.idx, "TOP");
    let flag = CancelFlag::new();
    assert_eq!(
        top_totals_with(&b.idx, top, Some(&flag)).unwrap(),
        expanded_totals(&b.idx, &[top]).unwrap()[&top]
    );
    flag.cancel();
    assert!(matches!(
        top_totals_with(&b.idx, top, Some(&flag)),
        Err(IndexError::Cancelled)
    ));
}

// ---------------------------------------------------------------------------------------
// What a view leaves out: hidden cells and the placement looked into (F3).
// ---------------------------------------------------------------------------------------

fn run_in(idx: &Index, q: &Query, opts: &QueryOptions, ctx: QueryContext<'_>) -> Out {
    run_with(idx, q, opts, ctx).0
}

/// `run_in` with the statistics.
fn run_with(
    idx: &Index,
    q: &Query,
    opts: &QueryOptions,
    ctx: QueryContext<'_>,
) -> (Out, QueryStats) {
    let mut out = Out {
        region: q.region,
        ..Out::default()
    };
    let stats = idx
        .query_with(q, opts, ctx, &mut |e: QueryEvent| {
            match e {
                QueryEvent::Shapes(ShapeBatch {
                    key,
                    starts,
                    points,
                }) => {
                    for w in starts.windows(2) {
                        out.shapes
                            .entry(key)
                            .or_default()
                            .push(points[w[0] as usize..w[1] as usize].to_vec());
                    }
                }
                QueryEvent::CellBoxes(b) => out.boxes.extend(b),
                QueryEvent::Densities(d) => out.dens.extend(d),
                QueryEvent::Coverage(g) => out.grids.extend(g),
                QueryEvent::Texts(_) | QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
                QueryEvent::Repeated(_) => panic!("repetitions are kept only when asked"),
            }
            Control::Continue
        })
        .unwrap();
    (out, stats)
}

/// A hidden cell is in no answer, by itself or inside a summary. At 4,000 units to the pixel each
/// MID is a box, which stands for the placement of MID and is there as it is with nothing
/// hidden; at 1,000 each MID is walked and its leaves summarised, and hiding the leaves leaves
/// MID's own rectangle and nothing of theirs: a box of that rectangle at 1,000, which it is then
/// under a pixel of, and the rectangle itself at 10.
#[test]
fn a_hidden_cell_reaches_no_summary() {
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    let top = top_query(&b.idx, 4_000, None);
    let lod = QueryOptions::with_lod();
    let (seen, _) = run(&b.idx, &top, &lod);
    assert_eq!(leaf_total(&b.idx, &seen), 4 * 640);
    // Not one leaf is drawn as itself: they are all in boxes and summaries.
    assert_eq!(shape_count(&seen, layer(1)), 0);
    let (mid, leaf) = (cell_named(&b.idx, "MID"), cell_named(&b.idx, "LEAF"));
    let hidden = HiddenCells::of_names(&b.idx, &["LEAF".into()]).unwrap();
    assert!(hidden.reaches(mid));
    assert!(hidden.reaches(cell_named(&b.idx, "TOP")));
    assert!(!hidden.is_hidden(mid));
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    let out = run_in(&b.idx, &top, &lod, ctx);
    assert_eq!(boxed(&out, mid), boxed(&seen, mid));
    assert!(out.boxes.iter().all(|c| c.cell != leaf && c.area.is_none()));
    let near = top_query(&b.idx, 1_000, None);
    let (seen, _) = run(&b.idx, &near, &lod);
    assert_eq!(leaf_total(&b.idx, &seen), 4 * 640);
    // What LEAF leaves of a MID is its own 40 square, under a pixel at 1,000 units: each MID is a
    // box of that square, as in a file with the leaves deleted, and nothing of a leaf.
    let out = run_in(&b.idx, &near, &lod, ctx);
    assert_eq!(boxed(&out, mid), 4, "{:?}", out.boxes);
    for c in &out.boxes {
        assert_eq!(
            (c.cell, c.bbox.width(), c.bbox.height()),
            (mid, 40, 40),
            "{c:?}"
        );
    }
    // At 10 units to the pixel each MID is walked: its rectangle is drawn and no leaf.
    let out = run_in(&b.idx, &top_query(&b.idx, 10, None), &lod, ctx);
    assert_eq!(leaf_total(&b.idx, &out), 0, "{:?}", out.boxes);
    assert!(out.boxes.is_empty(), "{:?}", out.boxes);
    assert_eq!(
        shape_count(&out, layer(2)) + density_count(&out, layer(2)),
        4
    );
    // Exact, hiding MID leaves nothing: TOP has no shapes of its own.
    let hidden = HiddenCells::of_names(&b.idx, &["MID".into()]).unwrap();
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    let exact = run_in(&b.idx, &top_query(&b.idx, 0, None), &lod, ctx);
    assert!(exact.shapes.is_empty() && exact.boxes.is_empty());
    assert!(HiddenCells::of_names(&b.idx, &["NOPE".into()]).is_err());
}

/// The placements under the top, the cell list's rows and their orders.
#[test]
fn the_cell_list_counts_placements_under_the_top() {
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    let top = cell_named(&b.idx, "TOP");
    let counts = placement_counts(&b.idx, top, None).unwrap();
    assert_eq!(counts[&top], 1);
    assert_eq!(counts[&cell_named(&b.idx, "MID")], 4);
    assert_eq!(counts[&cell_named(&b.idx, "LEAF")], 4 * 640);
    let by = |order| -> Vec<String> {
        cell_rows(&b.idx, top, order, None)
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect()
    };
    assert_eq!(by(CellOrder::Name), ["LEAF", "MID", "TOP"]);
    assert_eq!(by(CellOrder::Placements), ["LEAF", "MID", "TOP"]);
    assert_eq!(by(CellOrder::Area), ["TOP", "MID", "LEAF"]);
    let rows = cell_rows(&b.idx, top, CellOrder::Shapes, None).unwrap();
    let shapes: Vec<(String, u64)> = rows.iter().map(|r| (r.name.clone(), r.shapes)).collect();
    assert_eq!(
        shapes,
        [("LEAF".into(), 1), ("MID".into(), 1), ("TOP".into(), 0)]
    );
    assert_eq!(rows[0].area, 100 * 60);
}

/// A view looking into one MID: the dimmed pass leaves exactly that copy out, the full pass is
/// that copy alone, and the two together are the whole answer once.
#[test]
fn the_placement_looked_into_is_left_out_of_the_context_once() {
    let b = build_bytes(&lattice(2, 640), &IndexOptions::default());
    let top = cell_named(&b.idx, "TOP");
    let mid = cell_named(&b.idx, "MID");
    let placement = rectilis_index::model::Placement {
        at: pt(70_000, 0),
        mirror_x: false,
        angle_deg: 0.0,
        magnification: 1.0,
    };
    // The chain `Index::context_path` finds for the view document's step into this MID.
    let path = vec![PathStep {
        parent: top,
        cell: mid,
        placement,
        copy: RepCopy::Single,
        transform: placement.transform(pt(0, 0)),
    }];
    let passes = view_passes(&path);
    assert_eq!(passes.len(), 2);
    assert!(passes[0].dimmed && !passes[1].dimmed);
    let lod = QueryOptions::with_lod();
    let ctx = QueryContext {
        context: passes[0].context(&path),
        ..QueryContext::default()
    };
    let rest = run_in(&b.idx, &top_query(&b.idx, 0, None), &lod, ctx);
    assert_eq!(shape_count(&rest, layer(1)), 3 * 640);
    assert_eq!(shape_count(&rest, layer(2)), 3);
    assert!(
        rest.shapes[&layer(2)]
            .iter()
            .all(|p| p[0].x != 70_000 || p[0].y != 0)
    );
    let inside = QueryContext {
        context: passes[1].context(&path),
        ..QueryContext::default()
    };
    let cell = run_in(&b.idx, &top_query(&b.idx, 0, None), &lod, inside);
    assert_eq!(shape_count(&cell, layer(1)), 640);
    assert_eq!(shape_count(&cell, layer(2)), 1);
    assert!(cell.shapes[&layer(2)].iter().all(|p| p[0].x >= 70_000));
    // At a level of detail too, the dimmed pass walks the one MID it leaves out rather than
    // summarising it.
    let rest = run_in(&b.idx, &top_query(&b.idx, 4_000, None), &lod, ctx);
    assert_eq!(leaf_total(&b.idx, &rest), 3 * 640);
    let cell = run_in(&b.idx, &top_query(&b.idx, 4_000, None), &lod, inside);
    assert_eq!(leaf_total(&b.idx, &cell), 640);
    // A chain whose first step is not in the top names nothing: around it is everything, and
    // inside it nothing.
    let elsewhere = vec![PathStep {
        parent: mid,
        ..path[0].clone()
    }];
    let around = QueryContext {
        context: passes[0].context(&elsewhere),
        ..QueryContext::default()
    };
    let all = run_in(&b.idx, &top_query(&b.idx, 0, None), &lod, around);
    assert_eq!(shape_count(&all, layer(1)), 4 * 640);
    let inside = QueryContext {
        context: passes[1].context(&elsewhere),
        ..QueryContext::default()
    };
    assert!(
        run_in(&b.idx, &top_query(&b.idx, 0, None), &lod, inside)
            .shapes
            .is_empty()
    );
}

/// Everything a query drew, however it came out: a polygon, a density's shapes or the shapes a
/// grid's layers stand for, counted once each; boxes are not counted.
fn drawn(out: &Out) -> u64 {
    let shapes: u64 = out.shapes.values().map(|v| v.len() as u64).sum();
    let dens: u64 = out.dens.iter().map(|d| d.count).sum();
    let grids: u64 = out
        .grids
        .iter()
        .flat_map(|g| g.layers.iter())
        .filter(|l| l.key.is_some())
        .map(|l| l.count)
        .sum();
    shapes + dens + grids
}

/// One step of a view's chain: copy `copy` of the placement of `cell` in `parent` at `at`, the
/// copy standing at `offset`, under a top that places `parent` untransformed.
fn step(parent: CellId, cell: CellId, at: Point, copy: RepCopy, offset: Point) -> PathStep {
    let placement = rectilis_index::model::Placement {
        at,
        mirror_x: false,
        angle_deg: 0.0,
        magnification: 1.0,
    };
    PathStep {
        parent,
        cell,
        placement,
        copy,
        transform: placement.transform(offset),
    }
}

/// TOP places WRAP twice as a two-copy array; WRAP places a 20 x 20 array of CELL, the cell of
/// [`array_of_cells`].
fn wrapped_arrays() -> Vec<u8> {
    let mut els = Vec::new();
    for i in 0..4 {
        els.push(rectangle(1, 50 * i, 0, 40, 400));
        els.push(rectangle(2, 0, 100 * i, 400, 40));
        els.push(rectangle(3, 20 + 90 * i, 20 + 90 * i, 30, 30));
    }
    let grid = |n: u64, pitch: i64| Repetition::Grid {
        cols: n,
        rows: if n == 2 { 1 } else { n },
        col_step: pt(pitch, 0),
        row_step: pt(0, pitch),
    };
    bytes_of(&library(vec![
        cell("TOP", vec![place("WRAP", pt(0, 0), Some(grid(2, 30_000)))]),
        cell("WRAP", vec![place("CELL", pt(0, 0), Some(grid(20, 1_000)))]),
        cell("CELL", els),
    ]))
}

/// A raster is built off the chain a view looks into, so it is the same whatever side of the
/// chain the query that needed it answers with: the copy looked into draws, at a level of detail,
/// every shape it holds, and a plain query sharing the cache afterwards draws every shape too.
#[test]
fn a_raster_built_inside_a_copy_looked_into_is_the_whole_cell() {
    let b = build_bytes(&wrapped_arrays(), &IndexOptions::default());
    let (top, wrap) = (cell_named(&b.idx, "TOP"), cell_named(&b.idx, "WRAP"));
    let path = vec![step(
        top,
        wrap,
        pt(0, 0),
        RepCopy::Grid { col: 1, row: 0 },
        pt(30_000, 0),
    )];
    let exact = run(&b.idx, &Query::flat(top), &QueryOptions::default()).0;
    assert_eq!(drawn(&exact), 2 * 400 * 12);
    let cache = QueryCache::new(32 << 20);
    let lod = QueryOptions::with_lod();
    // 400 units at 40 per pixel is ten pixels: every CELL is drawn from a raster.
    let q = Query {
        min_feature: 40,
        texts: false,
        ..Query::flat(top)
    };
    let inside = QueryContext {
        cache: Some(&cache),
        context: Some((&path, Side::Inside)),
        ..QueryContext::default()
    };
    let cell = run_in(&b.idx, &q, &lod, inside);
    assert!(
        cell.boxes.is_empty() && !cell.grids.is_empty(),
        "{} boxes {:?}, {} grids, {} drawn",
        cell.boxes.len(),
        cell.boxes.first(),
        cell.grids.len(),
        drawn(&cell)
    );
    assert_eq!(drawn(&cell), 400 * 12);
    let plain = QueryContext {
        cache: Some(&cache),
        ..QueryContext::default()
    };
    let all = run_in(&b.idx, &q, &lod, plain);
    assert_eq!(drawn(&all), 2 * 400 * 12);
}

/// MID (four LEAF rectangles and one of its own) placed under TOP by `placements`.
fn mids(placements: Vec<Element>) -> Vec<u8> {
    let mut mid: Vec<Element> = (0..4)
        .map(|n| place("LEAF", pt(n * 300, 0), None))
        .collect();
    mid.push(rectangle(2, 0, 0, 40, 40));
    bytes_of(&library(vec![
        cell("TOP", placements),
        cell("MID", mid),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
    ]))
}

/// What each side of a view looking into `path` draws, exactly: the shapes on layers 1 and 2.
fn sides(b: &Built, path: &[PathStep]) -> [(u64, u64); 2] {
    [Side::Around, Side::Inside].map(|side| {
        let ctx = QueryContext {
            context: Some((path, side)),
            ..QueryContext::default()
        };
        let out = run_in(
            &b.idx,
            &top_query(&b.idx, 0, None),
            &QueryOptions::with_lod(),
            ctx,
        );
        (shape_count(&out, layer(1)), shape_count(&out, layer(2)))
    })
}

/// Copies that stand on one another are still each a copy: a view looks into exactly one of
/// them, and the dimmed rest keeps the others.
#[test]
fn of_coincident_copies_a_view_looks_into_one() {
    let top = |b: &Built| (cell_named(&b.idx, "TOP"), cell_named(&b.idx, "MID"));
    // Two placements alike in every way.
    let b = build_bytes(
        &mids(vec![
            place("MID", pt(0, 0), None),
            place("MID", pt(0, 0), None),
        ]),
        &IndexOptions::default(),
    );
    let (t, m) = top(&b);
    let path = vec![step(t, m, pt(0, 0), RepCopy::Single, pt(0, 0))];
    assert_eq!(sides(&b, &path), [(4, 1), (4, 1)]);
    // Two offsets alike in one explicit repetition.
    let offsets = vec![pt(0, 0), pt(70_000, 0), pt(70_000, 0)];
    let b = build_bytes(
        &mids(vec![place(
            "MID",
            pt(0, 0),
            Some(Repetition::Explicit { offsets }),
        )]),
        &IndexOptions::default(),
    );
    let (t, m) = top(&b);
    let at = pt(70_000, 0);
    let path = vec![step(t, m, pt(0, 0), RepCopy::Listed(at), at)];
    assert_eq!(sides(&b, &path), [(8, 2), (4, 1)]);
}

/// How many copies of `c` the boxes of `out` stand for.
fn boxed(out: &Out, c: CellId) -> u64 {
    out.boxes
        .iter()
        .filter(|b| b.cell == c)
        .map(|b| b.count)
        .sum()
}

/// Around one copy of a big array looked into, the other copies are summarised as they are with
/// nothing looked into, not walked one by one; inside it, only that copy is walked.
#[test]
fn a_copy_of_a_big_array_looked_into_leaves_the_rest_summarised() {
    let rep = Repetition::Grid {
        cols: 400,
        rows: 400,
        col_step: pt(100, 0),
        row_step: pt(0, 100),
    };
    let b = build_bytes(
        &bytes_of(&library(vec![
            cell("TOP", vec![place("UNIT", pt(0, 0), Some(rep))]),
            cell(
                "UNIT",
                vec![rectangle(1, 0, 0, 80, 80), rectangle(2, 10, 10, 20, 20)],
            ),
        ])),
        &IndexOptions::default(),
    );
    let (top, unit) = (cell_named(&b.idx, "TOP"), cell_named(&b.idx, "UNIT"));
    let at = pt(200 * 100, 300 * 100);
    let path = [step(
        top,
        unit,
        pt(0, 0),
        RepCopy::Grid { col: 200, row: 300 },
        at,
    )];
    // A copy is 100 units across: one pixel at 100 units to the pixel.
    let q = Query {
        min_feature: 100,
        texts: false,
        ..Query::flat(top)
    };
    let lod = QueryOptions::with_lod();
    let side = |side| QueryContext {
        context: Some((&path[..], side)),
        ..QueryContext::default()
    };
    let (plain, s) = run_with(&b.idx, &q, &lod, QueryContext::default());
    assert_eq!(boxed(&plain, unit), 160_000);
    assert!(s.instances_visited < 10, "{s:?}");
    let (around, s) = run_with(&b.idx, &q, &lod, side(Side::Around));
    assert_eq!(boxed(&around, unit), 160_000 - 1);
    assert!(s.instances_visited < 10, "{s:?}");
    let (inside, s) = run_with(&b.idx, &q, &lod, side(Side::Inside));
    assert_eq!(s.instances_visited, 1, "{s:?}");
    assert!(inside.boxes.is_empty(), "{:?}", inside.boxes);
    assert_eq!(drawn(&inside), 2);
}

/// With a depth limit above the copy looked into, the copy is still walked down to: the depth cut
/// boxes what is past the limit and never the placement on the way, so around the copy is the
/// other copy's box, once, and inside it the copy's own cells, boxed.
#[test]
fn a_depth_limit_above_the_copy_looked_into_boxes_each_side_once() {
    let b = build_bytes(&wrapped_arrays(), &IndexOptions::default());
    let (top, wrap) = (cell_named(&b.idx, "TOP"), cell_named(&b.idx, "WRAP"));
    let unit = cell_named(&b.idx, "CELL");
    let path = [step(
        top,
        wrap,
        pt(0, 0),
        RepCopy::Grid { col: 1, row: 0 },
        pt(30_000, 0),
    )];
    let q = Query {
        depth: 0,
        texts: false,
        ..Query::flat(top)
    };
    let lod = QueryOptions::with_lod();
    let side = |side| QueryContext {
        context: Some((&path[..], side)),
        ..QueryContext::default()
    };
    let around = run_in(&b.idx, &q, &lod, side(Side::Around));
    assert_eq!((boxed(&around, wrap), boxed(&around, unit)), (1, 0));
    let inside = run_in(&b.idx, &q, &lod, side(Side::Inside));
    assert_eq!((boxed(&inside, wrap), boxed(&inside, unit)), (0, 400));
}

/// `lattice(2, 640)` with as many FILL placements as LEAF in each MID, between them.
fn filled_lattice() -> Vec<u8> {
    let side = 26;
    let mut mid: Vec<Element> = (0..640)
        .map(|n| place("LEAF", pt((n % side) * 300, (n / side) * 300), None))
        .collect();
    mid.extend((0..640).map(|n| place("FILL", pt((n % side) * 300 + 150, (n / side) * 300), None)));
    mid.push(rectangle(2, 0, 0, 40, 40));
    let top: Vec<Element> = (0..4)
        .map(|m| place("MID", pt((m % 2) * 70_000, (m / 2) * 70_000), None))
        .collect();
    bytes_of(&library(vec![
        cell("TOP", top),
        cell("MID", mid),
        cell("LEAF", vec![rectangle(1, 0, 0, 100, 60)]),
        cell("FILL", vec![rectangle(3, 0, 0, 100, 60)]),
    ]))
}

/// Hiding a leaf keeps the level of detail: its parents are summarised as they are with nothing
/// hidden, from the same blocks, and the summaries count what is left and nothing of the hidden
/// leaf.
#[test]
fn hiding_a_leaf_keeps_the_level_of_detail() {
    let b = build_bytes(&filled_lattice(), &IndexOptions::default());
    // Each MID is walked at 1,000 units to the pixel, and its placements summarised.
    let q = top_query(&b.idx, 1_000, None);
    // Rasters off, so that what is summarised is the node summaries.
    let lod = QueryOptions {
        lod_raster_px: 0,
        ..QueryOptions::with_lod()
    };
    let (plain, ps) = run(&b.idx, &q, &lod);
    let placed = |o: &Out| -> u64 {
        o.boxes
            .iter()
            .filter(|c| c.area.is_some())
            .map(|c| c.count)
            .sum()
    };
    assert!(ps.nodes_summarised > 0, "{ps:?}");
    assert_eq!(placed(&plain), 4 * 1_280);
    let hidden = HiddenCells::of_names(&b.idx, &["FILL".into()]).unwrap();
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    let (out, s) = run_with(&b.idx, &q, &lod, ctx);
    assert_eq!(
        (s.nodes_summarised, s.blocks_inflated, s.instances_visited),
        (
            ps.nodes_summarised,
            ps.blocks_inflated,
            ps.instances_visited
        ),
        "{s:?} against {ps:?}"
    );
    assert_eq!(placed(&out), 4 * 640);
    assert_eq!(
        density_count(&out, layer(3)) + shape_count(&out, layer(3)),
        0
    );
    // Hiding LEAF and FILL leaves each MID its own rectangle and no summary: a box of that 40
    // square at 1,000 units to the pixel, and the rectangle drawn at 10.
    let both = HiddenCells::of_names(&b.idx, &["FILL".into(), "LEAF".into()]).unwrap();
    let ctx = QueryContext {
        hidden: Some(&both),
        ..QueryContext::default()
    };
    let (out, _) = run_with(&b.idx, &q, &lod, ctx);
    assert_eq!(placed(&out), 0);
    let mid = cell_named(&b.idx, "MID");
    assert_eq!(boxed(&out, mid), 4, "{:?}", out.boxes);
    assert!(
        out.boxes
            .iter()
            .all(|c| c.bbox.width() == 40 && c.bbox.height() == 40)
    );
    let (out, _) = run_with(&b.idx, &top_query(&b.idx, 10, None), &lod, ctx);
    assert_eq!(placed(&out), 0);
    assert_eq!(
        shape_count(&out, layer(2)) + density_count(&out, layer(2)),
        4
    );
}

/// A cell that places a hidden cell is still drawn from a raster, one made without the hidden
/// cell and kept apart from the plain one in a shared cache.
#[test]
fn a_raster_leaves_a_hidden_cell_out_and_is_kept_apart() {
    let mut els = Vec::new();
    for i in 0..4 {
        els.push(rectangle(1, 50 * i, 0, 40, 400));
        els.push(rectangle(2, 0, 100 * i, 400, 40));
        els.push(place("DOT", pt(20 + 90 * i, 20 + 90 * i), None));
    }
    let rep = Repetition::Grid {
        cols: 20,
        rows: 20,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    let b = build_bytes(
        &bytes_of(&library(vec![
            cell("TOP", vec![place("CELL", pt(0, 0), Some(rep))]),
            cell("CELL", els),
            cell("DOT", vec![rectangle(4, 0, 0, 150, 150)]),
        ])),
        &IndexOptions::default(),
    );
    // A DOT is big enough to be drawn into the raster, not boxed in it.
    let top = cell_named(&b.idx, "TOP");
    // 400 units at 40 per pixel is ten pixels: every CELL is drawn from a raster.
    let q = Query {
        min_feature: 40,
        texts: false,
        ..Query::flat(top)
    };
    let lod = QueryOptions::with_lod();
    let cache = QueryCache::new(32 << 20);
    let hidden = HiddenCells::of_names(&b.idx, &["DOT".into()]).unwrap();
    let on = |hidden: Option<&HiddenCells>| {
        let ctx = QueryContext {
            cache: Some(&cache),
            hidden,
            ..QueryContext::default()
        };
        run_with(&b.idx, &q, &lod, ctx)
    };
    let (plain, _) = on(None);
    assert_eq!(density_count(&plain, layer(4)), 400 * 4);
    let (out, s) = on(Some(&hidden));
    assert_eq!(s.instances_from_cell_raster, 400, "{s:?}");
    assert_eq!(density_count(&out, layer(4)), 0);
    assert_eq!(density_count(&out, layer(1)), 400 * 4);
    let (again, s) = on(None);
    assert_eq!(
        s.cell_rasters_built, 0,
        "the plain raster is still cached: {s:?}"
    );
    assert_eq!(density_count(&again, layer(4)), 400 * 4);
}

/// A cell with nothing of its own and only hidden cells below it draws nothing, so at a level of
/// detail it is not boxed either.
#[test]
fn a_cell_of_hidden_cells_alone_is_not_boxed() {
    let rep = Repetition::Grid {
        cols: 50,
        rows: 50,
        col_step: pt(1_000, 0),
        row_step: pt(0, 1_000),
    };
    let b = build_bytes(
        &bytes_of(&library(vec![
            cell("TOP", vec![place("SHELL", pt(0, 0), Some(rep))]),
            cell(
                "SHELL",
                vec![
                    place("FILL", pt(0, 0), None),
                    place("FILL", pt(200, 0), None),
                ],
            ),
            cell("FILL", vec![rectangle(3, 0, 0, 100, 60)]),
        ])),
        &IndexOptions::default(),
    );
    let shell = cell_named(&b.idx, "SHELL");
    // A SHELL is 300 units across: under a pixel at 4,000 units to the pixel.
    let q = Query {
        min_feature: 4_000,
        texts: false,
        ..Query::flat(cell_named(&b.idx, "TOP"))
    };
    let lod = QueryOptions::with_lod();
    let (plain, _) = run(&b.idx, &q, &lod);
    assert_eq!(boxed(&plain, shell), 2_500);
    let hidden = HiddenCells::of_names(&b.idx, &["FILL".into()]).unwrap();
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    let (out, _) = run_with(&b.idx, &q, &lod, ctx);
    assert!(out.boxes.is_empty(), "{:?}", out.boxes);
}

/// What a hidden cell leaves of the box of the cells above it: a box covers what is drawn and no
/// more, whether it is a copy of a cell or a summary of an R-tree node, and the extent of a cell
/// with the set left out is its own shapes and what is left below it.
#[test]
fn a_box_covers_only_what_hiding_leaves() {
    // 400 SHELLs placed one by one, so TOP has an R-tree; each SHELL is a 100 square of its own
    // and a BIG 4,000 across, which is all of its stored box but that square.
    let mut top = Vec::new();
    for n in 0..400 {
        top.push(place(
            "SHELL",
            pt((n % 20) * 10_000, (n / 20) * 10_000),
            None,
        ));
    }
    let b = build_bytes(
        &bytes_of(&library(vec![
            cell("TOP", top),
            cell(
                "SHELL",
                vec![rectangle(2, 0, 0, 100, 100), place("BIG", pt(0, 0), None)],
            ),
            cell("BIG", vec![rectangle(3, 0, 0, 4_000, 4_000)]),
        ])),
        &IndexOptions::default(),
    );
    let (top, shell, big) = (
        cell_named(&b.idx, "TOP"),
        cell_named(&b.idx, "SHELL"),
        cell_named(&b.idx, "BIG"),
    );
    assert_eq!(
        b.idx.cell(shell).unwrap().bbox,
        Some(rect(0, 0, 4_000, 4_000))
    );
    let none = HiddenCells::new(&b.idx, &[]).unwrap();
    assert_eq!(
        none.visible_bbox(&b.idx, shell).unwrap(),
        Some(rect(0, 0, 4_000, 4_000))
    );
    let hidden = HiddenCells::of_names(&b.idx, &["BIG".into()]).unwrap();
    assert_eq!(hidden.visible_bbox(&b.idx, big).unwrap(), None);
    assert_eq!(
        hidden.visible_bbox(&b.idx, shell).unwrap(),
        Some(rect(0, 0, 100, 100))
    );
    let shown = rect(0, 0, 190_100, 190_100);
    assert_eq!(hidden.visible_bbox(&b.idx, top).unwrap(), Some(shown));

    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    let hull = |out: &Out| {
        out.boxes
            .iter()
            .map(|c| c.bbox)
            .reduce(|a, c| a.union(&c))
            .expect("the query boxes something")
    };
    // At 2,500 units to the pixel a SHELL is under two pixels either way: each copy is a box.
    let copies = QueryOptions {
        lod_node_px: 0,
        lod_raster_px: 0,
        ..QueryOptions::with_lod()
    };
    let q = top_query(&b.idx, 2_500, None);
    let (plain, _) = run(&b.idx, &q, &copies);
    assert_eq!(hull(&plain), rect(0, 0, 194_000, 194_000));
    let (out, _) = run_with(&b.idx, &q, &copies, ctx);
    assert_eq!(boxed(&out, shell), 400);
    for c in &out.boxes {
        assert_eq!((c.bbox.width(), c.bbox.height()), (100, 100), "{c:?}");
        assert_eq!(c.child_area, 100 * 100, "{c:?}");
    }
    assert_eq!(hull(&out), shown);
    // With the node summaries on, a node's box is the placements it still holds, as they are: at
    // 10,000 units to the pixel a node of TOP's tree is a few pixels across.
    let nodes = QueryOptions {
        lod_raster_px: 0,
        ..QueryOptions::with_lod()
    };
    let q = top_query(&b.idx, 10_000, None);
    let (plain, ps) = run(&b.idx, &q, &nodes);
    assert!(ps.nodes_summarised > 0, "{ps:?}");
    assert_eq!(hull(&plain), rect(0, 0, 194_000, 194_000));
    let (out, s) = run_with(&b.idx, &q, &nodes, ctx);
    assert!(s.nodes_summarised > 0, "{s:?}");
    assert_eq!(hull(&out), shown);
    let placed: u64 = out.boxes.iter().map(|c| c.count).sum();
    assert_eq!(placed, 400);
    let area: u64 = out
        .boxes
        .iter()
        .map(|c| c.area.unwrap_or(c.count * 100 * 100))
        .sum();
    assert_eq!(area, 400 * 100 * 100);
}

/// Everything a query sends, each item as text and sorted, so that two queries that send the
/// same things in another order compare equal.
fn sent(out: &Out) -> Vec<String> {
    let mut v: Vec<String> = out
        .shapes
        .iter()
        .flat_map(|(k, shapes)| shapes.iter().map(move |s| format!("{k:?} {s:?}")))
        .chain(out.boxes.iter().map(|b| format!("{b:?}")))
        .chain(out.dens.iter().map(|d| format!("{d:?}")))
        .chain(out.grids.iter().map(|g| format!("{g:?}")))
        .collect();
    v.sort();
    v
}

/// Holds a file with `hide` hidden to answering as `deleted`, the same file with every placement
/// of those cells deleted (and the cells kept, so that every cell has the same id in both): each
/// cell's box with the set left out is its stored box in `deleted`, and the queries of `TOP` at
/// each feature size and level of detail send the same things.
fn answers_as_if_deleted(
    kept: &Built,
    deleted: &Built,
    hide: &[&str],
    views: &[(u64, QueryOptions)],
) {
    let names: Vec<String> = hide.iter().map(|n| n.to_string()).collect();
    let hidden = HiddenCells::of_names(&kept.idx, &names).unwrap();
    for id in 0..kept.idx.cell_count() {
        let id = CellId(id);
        let name = kept.idx.cell(id).unwrap().name.to_string();
        assert_eq!(deleted.idx.cell_by_name(&name), Some(id), "{name}");
        if hide.contains(&name.as_str()) {
            continue;
        }
        assert_eq!(
            hidden.visible_bbox(&kept.idx, id).unwrap(),
            deleted.idx.cell(id).unwrap().bbox,
            "{name}"
        );
    }
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    for (min_feature, opts) in views {
        let (out, _) = run_with(
            &kept.idx,
            &top_query(&kept.idx, *min_feature, None),
            opts,
            ctx,
        );
        let (want, _) = run(
            &deleted.idx,
            &top_query(&deleted.idx, *min_feature, None),
            opts,
        );
        assert_eq!(sent(&out), sent(&want), "at {min_feature} with {opts:?}");
    }
}

/// The views `answers_as_if_deleted` is held to: everything drawn, copies boxed, R-tree nodes
/// summarised and the whole level of detail.
fn every_view(min_features: &[u64]) -> Vec<(u64, QueryOptions)> {
    let mut v = vec![(0, QueryOptions::default())];
    for &f in min_features {
        v.push((
            f,
            QueryOptions {
                lod_node_px: 0,
                lod_raster_px: 0,
                ..QueryOptions::with_lod()
            },
        ));
        v.push((
            f,
            QueryOptions {
                lod_raster_px: 0,
                ..QueryOptions::with_lod()
            },
        ));
        v.push((f, QueryOptions::with_lod()));
    }
    v
}

/// SHELL (a 100 square of its own, and BIG, 4,000 across, at its origin) as a cell whose box hiding
/// BIG shrinks, and BIG; with `big` false, SHELL does not place BIG.
fn shell_and_big(big: bool) -> Vec<Cell> {
    let mut shell = vec![rectangle(2, 0, 0, 100, 100)];
    if big {
        shell.push(place("BIG", pt(0, 0), None));
    }
    vec![
        cell("SHELL", shell),
        cell("BIG", vec![rectangle(3, 0, 0, 4_000, 4_000)]),
    ]
}

/// A turned, a mirrored and a turned and mirrored placement of a cell whose box hiding shrank, and
/// a regular array of it, are boxed as the same placements of the cell without what was hidden.
#[test]
fn turned_mirrored_and_arrayed_copies_of_a_shrunk_cell_answer_as_if_deleted() {
    let file = |big: bool| {
        let grid = Repetition::Grid {
            cols: 3,
            rows: 2,
            col_step: pt(10_000, 0),
            row_step: pt(0, 10_000),
        };
        let mut cells = vec![cell(
            "TOP",
            vec![
                oriented("SHELL", pt(50_000, 0), false, 90.0, None),
                oriented("SHELL", pt(0, 50_000), true, 0.0, None),
                oriented("SHELL", pt(50_000, 50_000), true, 270.0, None),
                oriented("SHELL", pt(100_000, 0), false, 180.0, Some(grid)),
            ],
        )];
        cells.extend(shell_and_big(big));
        build_bytes(&bytes_of(&library(cells)), &IndexOptions::default())
    };
    let (kept, deleted) = (file(true), file(false));
    let top = cell_named(&kept.idx, "TOP");
    let hidden = HiddenCells::of_names(&kept.idx, &["BIG".into()]).unwrap();
    // The 100 square turned 90 is (-100, 0) to (0, 100), mirrored (0, -100) to (100, 0), both
    // (-100, -100) to (0, 0), and turned 180 that too, from (100,000, 0) and on 10,000 apart.
    assert_eq!(
        hidden.visible_bbox(&kept.idx, top).unwrap(),
        Some(rect(0, -100, 120_000, 50_000))
    );
    answers_as_if_deleted(
        &kept,
        &deleted,
        &["BIG"],
        &every_view(&[10, 500, 2_500, 20_000]),
    );
}

/// The build cuts an explicit repetition of more than 2^18 offsets into pieces and places each
/// piece in TOP's R-tree by the box of the whole repetition. A cell hidden beside it has TOP's
/// tree boxed again, and each piece is still boxed as the whole, so that a leaf holding a short
/// piece is summarised, or not, as it would be in the file with the hidden placement deleted.
#[test]
fn a_cut_repetition_beside_a_hidden_cell_answers_as_if_deleted() {
    let long = 8 * (1 << 18) + 5;
    let file = |hidden: bool| {
        let offsets: Vec<Point> = (0..long).map(|i| pt(i * 10, 0)).collect();
        let mut top = vec![place(
            "LEAF",
            pt(0, 0),
            Some(Repetition::Explicit { offsets }),
        )];
        // Single placements along the row, so that TOP has an R-tree and the pieces share leaves.
        top.extend((0..300).map(|n| place("LEAF", pt(n * 9_000, 1_000), None)));
        if hidden {
            top.push(place("H", pt(2_621_000, 50_000), None));
        }
        build_bytes(
            &bytes_of(&library(vec![
                cell("TOP", top),
                cell("LEAF", vec![rectangle(1, 0, 0, 5, 5)]),
                cell("H", vec![rectangle(2, 0, 0, 100, 100)]),
            ])),
            &IndexOptions::default(),
        )
    };
    let (kept, deleted) = (file(true), file(false));
    let top = cell_named(&kept.idx, "TOP");
    assert!(!kept.idx.node_summaries(top).unwrap().is_empty());
    answers_as_if_deleted(
        &kept,
        &deleted,
        &["H"],
        &every_view(&[1_000, 100_000, 1_000_000, 3_000_000]),
    );
}

/// With cells hidden, the leaf blocks a region search reads are picked by what each leaf still
/// holds: a region inside the top's box that meets only BIG, which is hidden, reads none of TOP's
/// blocks, although their stored boxes, which hold BIG, meet it.
#[test]
fn a_region_meeting_only_hidden_cells_reads_no_block() {
    let file = |big: bool| {
        let mut top: Vec<Element> = (0..400)
            .map(|n| place("SHELL", pt(n * 10_000, 0), None))
            .collect();
        top.push(rectangle(1, -10_000, 0, 100, 5_000));
        let mut cells = vec![cell("TOP", top)];
        cells.extend(shell_and_big(big));
        build_bytes(&bytes_of(&library(cells)), &IndexOptions::default())
    };
    let (kept, deleted) = (file(true), file(false));
    let hidden = HiddenCells::of_names(&kept.idx, &["BIG".into()]).unwrap();
    let ctx = QueryContext {
        hidden: Some(&hidden),
        ..QueryContext::default()
    };
    let region = Some(rect(0, 200, 4_000_000, 3_000));
    let opts = QueryOptions::default();
    let (plain, ps) = run(&kept.idx, &top_query(&kept.idx, 0, region), &opts);
    assert!(ps.blocks_inflated > 0, "{ps:?}");
    assert!(!plain.shapes.is_empty());
    let (out, s) = run_with(&kept.idx, &top_query(&kept.idx, 0, region), &opts, ctx);
    let (want, ds) = run(&deleted.idx, &top_query(&deleted.idx, 0, region), &opts);
    assert_eq!(sent(&out), sent(&want));
    assert_eq!((s.blocks_inflated, ds.blocks_inflated), (0, 0), "{s:?}");
}
