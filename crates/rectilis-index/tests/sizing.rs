// SPDX-License-Identifier: MIT OR Apache-2.0
//! `QueryOptions::sized`: the query's options and its per-query memory for a budget, which
//! `rectilis render` and the viewer share.
use std::fs;
use std::path::Path;

use rectilis_fixtures::{cases, library_bytes};
use rectilis_geom::Point;
use rectilis_index::blocks::{MAX_LONE_FOOTPRINT, MAX_RECORD_FOOTPRINT};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::CellId;
use rectilis_index::query::{PENDING_BYTES, QueryOptions};
use rectilis_index::sizing::check_held;
use rectilis_index::{Index, IndexError, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, Polygon, Rectangle, Repetition,
    Validation, WriteOptions, write_oasis,
};

const MIB: u64 = 1 << 20;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn open(dir: &Path, name: &str, bytes: &[u8]) -> Index {
    open_with(dir, name, bytes, &IndexOptions::default())
}

fn open_with(dir: &Path, name: &str, bytes: &[u8], opts: &IndexOptions) -> Index {
    let src = dir.join(name);
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, opts, &mut |_| {}).unwrap();
    idx
}

fn oasis(cells: Vec<Cell>) -> Vec<u8> {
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
    let opts = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &opts, &mut bytes).unwrap();
    bytes
}

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn square(layer: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(0, 0),
        width: 2,
        height: 2,
        repetition: None,
        properties: vec![],
    })
}

/// A zigzag polygon of `n` vertices.
fn polygon(n: i64) -> Element {
    let points = (0..n)
        .map(|i| Point::new((i & 1) << 40, ((i & 1) << 39) | (((i >> 1) & 1) << 40)))
        .collect();
    Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    })
}

fn only_top(idx: &Index) -> CellId {
    match idx.top_cells().as_slice() {
        [only] => *only,
        other => panic!("{} top cells", other.len()),
    }
}

/// The formula `rectilis render` used before it moved into the index crate, written out again from
/// what the index says it needs.
fn expected_per_query(idx: &Index, top: CellId, budget: u64) -> (QueryOptions, u64) {
    let needs = idx.decode_needs();
    let polygon = needs
        .max_record_decoded
        .min(MAX_LONE_FOOTPRINT)
        .max(needs.untiled_record_decoded.min(1 << 40));
    let mut o = QueryOptions::with_lod();
    o.block_bytes = needs
        .max_block_footprint
        .clamp(1 << 20, MAX_RECORD_FOOTPRINT);
    o.lone_bytes = needs.max_part_footprint.min(MAX_LONE_FOOTPRINT);
    let ceiling = (budget / 16).clamp(64 * MIB, 512 * MIB);
    o.held_bytes = ceiling.min(idx.held_chain(top).max(MIB));
    o.cell_cache_bytes = o.cell_cache_bytes.min(budget / 16);
    o.raster_cache_bytes = o.raster_cache_bytes.min(budget / 64);
    let per_query = o
        .block_bytes
        .max(o.lone_bytes)
        .max(needs.untiled_cell_decoded.min(1 << 40))
        + o.held_bytes
        + PENDING_BYTES
        + 2 * polygon;
    (o, per_query)
}

#[test]
fn sizing_matches_render_formula() {
    let dir = scratch();
    for name in ["boxes_layers", "dense_tile", "deep_hierarchy"] {
        let case = cases().into_iter().find(|c| c.name == name).unwrap();
        let idx = open(dir.path(), name, &library_bytes(&case.library).unwrap());
        let top = idx.cell_by_name(&case.top).unwrap();
        for budget in [64 * MIB, 256 * MIB, 2048 * MIB] {
            let s = QueryOptions::sized(&idx, top, budget).unwrap();
            let (o, per_query) = expected_per_query(&idx, top, budget);
            let at = format!("{name} at {budget}");
            assert_eq!(s.options.block_bytes, o.block_bytes, "{at}");
            assert_eq!(s.options.lone_bytes, o.lone_bytes, "{at}");
            assert_eq!(s.options.held_bytes, o.held_bytes, "{at}");
            assert_eq!(s.options.cell_cache_bytes, o.cell_cache_bytes, "{at}");
            assert_eq!(s.options.raster_cache_bytes, o.raster_cache_bytes, "{at}");
            assert_eq!(s.options.lod_node_px, o.lod_node_px, "{at}");
            assert_eq!(s.options.lod_raster_px, o.lod_raster_px, "{at}");
            assert_eq!(s.per_query_bytes, per_query, "{at}");
            assert_eq!(
                s.cache_bytes,
                o.cell_cache_bytes + o.raster_cache_bytes,
                "{at}"
            );
            assert_eq!(s.exclusive_bytes, 0, "{at}");
        }
    }
}

#[test]
fn cache_shares_follow_the_budget() {
    let dir = scratch();
    let idx = open(
        dir.path(),
        "one.oas",
        &oasis(vec![cell("TOP", vec![square(1)])]),
    );
    let top = only_top(&idx);
    let small = QueryOptions::sized(&idx, top, 64 * MIB).unwrap().options;
    assert_eq!(small.cell_cache_bytes, 4 * MIB);
    assert_eq!(small.raster_cache_bytes, MIB);
    let big = QueryOptions::sized(&idx, top, 2048 * MIB).unwrap().options;
    assert_eq!(big.cell_cache_bytes, 64 * MIB);
    assert_eq!(big.raster_cache_bytes, 16 * MIB);
}

/// Five levels of a million explicit offsets hold over 64 MiB of instance blocks from the top.
#[cfg_attr(
    debug_assertions,
    ignore = "slow without optimisation; run with --release"
)]
#[test]
fn held_chain_over_ceiling_is_an_error() {
    let dir = scratch();
    let mut cells = vec![cell("SQ", vec![square(1)])];
    let mut below = "SQ".to_string();
    for level in 0..5 {
        let name = format!("C{level}");
        let offsets = (0..1_000_000i64)
            .map(|i| Point::new(i * 1_000, 0))
            .collect();
        cells.push(cell(
            &name,
            vec![Element::Placement(Placement {
                cell: NameRef::Name(below.clone()),
                at: Point::new(0, 0),
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: Some(Repetition::Explicit { offsets }),
                properties: vec![],
            })],
        ));
        below = name;
    }
    let idx = open(dir.path(), "chain.oas", &oasis(cells));
    let top = idx.cell_by_name("C4").unwrap();
    let need = idx.held_chain(top);
    assert!(need > 64 * MIB, "{need}");
    // The default budget allows 128 MiB, which the chain passes at the top and not below.
    let budget = 2048 * MIB;
    let ceiling = (budget / 16).clamp(64 * MIB, 512 * MIB);
    match QueryOptions::sized(&idx, top, budget) {
        Err(IndexError::HeldOverBudget {
            need: n,
            ceiling: c,
        }) => {
            assert_eq!((n, c), (need, ceiling));
        }
        Err(e) => panic!("{e}"),
        Ok(_) => assert!(need <= ceiling, "{need} fits {ceiling} and was refused"),
    }
    // At the smallest budget the ceiling is 64 MiB, which the chain passes whatever the layout.
    let err = QueryOptions::sized(&idx, top, 64 * MIB).err().unwrap();
    let IndexError::HeldOverBudget {
        need: n,
        ceiling: c,
    } = err
    else {
        panic!("{err}");
    };
    assert_eq!((n, c), (need, 64 * MIB));
    let text = err.to_string();
    assert!(text.contains("walking this layout holds up to"), "{text}");
    assert!(text.contains(&format!("{n} bytes")), "{text}");
    // From the cell below, the chain is one level.
    let low = idx.cell_by_name("C0").unwrap();
    assert!(QueryOptions::sized(&idx, low, 64 * MIB).is_ok());
}

#[test]
fn per_query_bytes_counts_untiled_cell_decoded() {
    let dir = scratch();
    // A polygon too big for a tile leaves its cell untiled, read whole from the source - and the
    // byte threshold has to be turned off to get one, because a cell holding this much is tiled
    // by default now. What is under test is what an untiled cell *costs*, not when a cell is
    // untiled, so the fixture asks for one rather than relying on a default that no longer gives
    // it. The quantity is still reached by default: an untiled cell is now under a mebibyte of
    // raw tile bytes, which is the point - `untiled_cell_decoded` is what a query must hold for a
    // cell it reads whole, and the threshold bounds it instead of leaving it to the layout.
    let idx = open_with(
        dir.path(),
        "untiled.oas",
        &oasis(vec![cell("TOP", vec![square(2), polygon(2_000_000)])]),
        &IndexOptions {
            tile_threshold_bytes: u64::MAX,
            ..IndexOptions::default()
        },
    );
    let needs = idx.decode_needs();
    assert!(needs.untiled_cell_decoded > 0, "{needs:?}");
    let top = only_top(&idx);
    let s = QueryOptions::sized(&idx, top, 2048 * MIB).unwrap();
    let part = s.options.block_bytes.max(s.options.lone_bytes);
    assert!(needs.untiled_cell_decoded > part, "{needs:?} {part}");
    assert!(
        s.per_query_bytes >= needs.untiled_cell_decoded + s.options.held_bytes + PENDING_BYTES,
        "{} for {needs:?}",
        s.per_query_bytes
    );
}

#[test]
fn per_query_bytes_grows_with_biggest_polygon() {
    let dir = scratch();
    let sized = |n: i64| {
        let idx = open(
            dir.path(),
            &format!("poly{n}.oas"),
            &oasis(vec![cell("TOP", vec![square(2), polygon(n)])]),
        );
        let top = only_top(&idx);
        QueryOptions::sized(&idx, top, 2048 * MIB)
            .unwrap()
            .per_query_bytes
    };
    let small = sized(1_000);
    let big = sized(400_000);
    assert!(big > small + 2 * 400_000 * 16 / 2, "{small} then {big}");
}

#[test]
fn polygon_bytes_is_the_biggest_decoded_polygon() {
    let dir = scratch();
    let idx = open(
        dir.path(),
        "polygon_bytes.oas",
        &oasis(vec![cell("TOP", vec![square(2), polygon(1_000)])]),
    );
    let top = only_top(&idx);
    let s = QueryOptions::sized(&idx, top, 1 << 30).unwrap();
    let needs = idx.decode_needs();
    let want = needs
        .max_record_decoded
        .min(MAX_LONE_FOOTPRINT)
        .max(needs.untiled_record_decoded.min(1 << 40));
    assert_eq!(s.polygon_bytes, want);
    assert!(s.polygon_bytes > 0);
}

/// A flat query at the default budget is held to no less than the defaults it ran with before it
/// took a budget at all, so a layout those read is not refused by the budget's default.
#[test]
fn a_flat_query_at_the_default_budget_is_no_stricter_than_the_defaults() {
    let budget = IndexOptions::default().memory_budget;
    let flat = QueryOptions::within(budget);
    let old = QueryOptions::default();
    assert!(flat.block_bytes >= old.block_bytes, "{flat:?}");
    assert!(flat.lone_bytes >= old.lone_bytes, "{flat:?}");
    assert!(flat.held_bytes >= old.held_bytes, "{flat:?}");
    // The least budget still bounds what it decodes.
    let small = QueryOptions::within(64 * MIB);
    assert_eq!(small.held_bytes, 64 * MIB);
    assert_eq!(small.lone_bytes, 32 * MIB);
}

/// The check every flat query makes before it runs: the held chain against the options' ceiling,
/// refused with what the walk needs and what it may hold.
#[test]
fn a_flat_query_checks_the_held_chain_before_it_runs() {
    let dir = scratch();
    let idx = open(
        dir.path(),
        "placed.oas",
        &oasis(vec![
            cell("SQ", vec![square(1)]),
            cell(
                "TOP",
                vec![Element::Placement(Placement {
                    cell: NameRef::Name("SQ".into()),
                    at: Point::new(0, 0),
                    flip: false,
                    magnification: 1.0,
                    angle_deg: 0.0,
                    repetition: None,
                    properties: vec![],
                })],
            ),
        ]),
    );
    let top = idx.cell_by_name("TOP").unwrap();
    let need = idx.held_chain(top);
    assert!(need > 0);
    assert!(check_held(&idx, top, need).is_ok());
    match check_held(&idx, top, need - 1) {
        Err(IndexError::HeldOverBudget { need: n, ceiling }) => {
            assert_eq!((n, ceiling), (need, need - 1));
        }
        other => panic!("{other:?}"),
    }
    let options = QueryOptions::within_for(&idx, top, 64 * MIB).unwrap();
    assert_eq!(
        options.held_bytes,
        QueryOptions::within(64 * MIB).held_bytes
    );
}
