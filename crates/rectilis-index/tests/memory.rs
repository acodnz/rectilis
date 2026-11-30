// SPDX-License-Identifier: MIT OR Apache-2.0
//! What a part, or a cell, with a layer for every shape costs to build and to read: a coverage
//! grid per layer would be 8 KiB (and a fine one 32 KiB) while it is built, so the number of
//! layers a part may keep grids for is capped.
use std::fs;

use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::model::Control;
use rectilis_index::query::{Query, QueryEvent, QueryOptions};
use rectilis_index::{Index, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Validation, WriteOptions,
    write_oasis,
};

fn library(cells: Vec<Cell>) -> Vec<u8> {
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
        table_offsets_in_end: false,
        use_modal: false,
        validation: Validation::None,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    bytes
}

/// A cell of `n` squares, each on a layer of its own, in a grid.
fn many_layers(name: &str, n: u64, spacing: i64) -> Cell {
    Cell {
        name: name.into(),
        elements: (0..n)
            .map(|i| {
                Element::Rectangle(Rectangle {
                    layer: i,
                    datatype: 0,
                    at: Point::new((i % 200) as i64 * spacing, (i / 200) as i64 * spacing),
                    width: 2,
                    height: 2,
                    repetition: None,
                    properties: vec![],
                })
            })
            .collect(),
        properties: vec![],
        name_properties: vec![],
    }
}

fn build(bytes: &[u8], opts: &IndexOptions) -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, opts, &mut |_| {}).unwrap();
    (dir, idx)
}

#[test]
fn a_part_with_a_layer_for_every_shape_keeps_no_grids_and_builds_in_bounded_memory() {
    let bytes = library(vec![many_layers("TOP", 20_000, 10)]);
    let opts = IndexOptions {
        tile_all: true,
        ..IndexOptions::default()
    };
    rectilis_index::coverage::reset_peak_accumulators();
    let (_dir, idx) = build(&bytes, &opts);
    // A grid for each of 20,000 layers would be 160 MB coarse and 640 MB fine while building;
    // the most a part may hold is the coarse limit, and the build runs a few parts at a time.
    let peak = rectilis_index::coverage::peak_accumulators();
    assert!(
        peak <= 8 * rectilis_index::coverage::COVERAGE_MAX_LAYERS,
        "{peak} grids at once"
    );
    let top = idx.cell_by_name("TOP").unwrap();
    let tiles = idx.tiles(top).unwrap();
    assert!(!tiles.is_empty());
    for n in 0..tiles.len() {
        assert!(idx.tile_coverage(top, n).unwrap().is_none());
        assert!(idx.tile_fine_coverage(top, n).unwrap().is_none());
    }
}

#[test]
fn a_cell_with_a_layer_for_every_shape_is_read_not_rastered_and_asks_little() {
    let mut top = Cell {
        name: "TOP".into(),
        elements: vec![],
        properties: vec![],
        name_properties: vec![],
    };
    for i in 0..4i64 {
        top.elements
            .push(Element::Placement(rectilis_oasis::Placement {
                cell: NameRef::Name("MANY".into()),
                at: Point::new(i * 5_000, 0),
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: None,
                properties: vec![],
            }));
    }
    let bytes = library(vec![top, many_layers("MANY", 1_000, 4)]);
    let (_dir, idx) = build(&bytes, &IndexOptions::default());
    let q = Query {
        min_feature: 100,
        texts: false,
        ..Query::flat(idx.cell_by_name("TOP").unwrap())
    };
    let stats = idx
        .query(&q, &QueryOptions::with_lod(), &mut |_: QueryEvent| {
            Control::Continue
        })
        .unwrap();
    // 1,000 layers would be 8 MB of areas for a raster; none is made, and the cell is read for
    // each of its four placements (the cell, under the limit once tried, is not tried again).
    assert_eq!(stats.cell_rasters_built, 0, "{stats:?}");
    assert_eq!(stats.instances_visited, 4);
}
