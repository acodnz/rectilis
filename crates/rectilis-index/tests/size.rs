// SPDX-License-Identifier: MIT OR Apache-2.0
//! The disk bound on shapes that are expensive to index: files of many small multi-layer cells
//! and cells of fragmented Manhattan polygons.
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

use rectilis_geom::Point;
use rectilis_index::build::IndexOptions;
use rectilis_index::open_or_build;
use rectilis_oasis::{
    Element, NameRef, OasisStreamWriter, Placement, Polygon, Rectangle, StreamWriteOptions,
};

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn writer(path: &Path) -> OasisStreamWriter<BufWriter<fs::File>> {
    let out = BufWriter::new(fs::File::create(path).unwrap());
    OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap()
}

fn finish(w: OasisStreamWriter<BufWriter<fs::File>>) {
    w.finish().unwrap().flush().unwrap();
}

/// `cells` leaf cells of one small rectangle on each of 40 layers, all placed by one top cell:
/// the shape of the `deep_hierarchy` benchmark seed.
fn write_many_small_cells(path: &Path, cells: usize) {
    let mut w = writer(path);
    for c in 0..cells {
        w.begin_cell(&format!("LEAF{c}"), &[]).unwrap();
        for layer in 0..40 {
            w.element(&Element::Rectangle(Rectangle {
                layer,
                datatype: 0,
                at: Point::new(layer as i64 * 20, 0),
                width: 10 + (c as u64 % 7),
                height: 12,
                repetition: None,
                properties: vec![],
            }))
            .unwrap();
        }
        w.end_cell().unwrap();
    }
    w.begin_cell("TOP", &[]).unwrap();
    for c in 0..cells {
        w.element(&Element::Placement(Placement {
            cell: NameRef::Name(format!("LEAF{c}")),
            at: Point::new((c % 100) as i64 * 1000, (c / 100) as i64 * 1000),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    w.end_cell().unwrap();
    finish(w);
}

#[test]
fn many_small_multi_layer_cells_stay_within_the_bound() {
    let dir = scratch();
    let src = dir.path().join("deep.oas");
    let cells = 3_000;
    write_many_small_cells(&src, cells);
    let (idx, report) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let bound =
        report.source_bytes + 16 * report.instances + 160 * u64::from(report.cells) + (64 << 10);
    eprintln!(
        "many small cells: source {} index {} bound {} tables {} ({:.3} of source)",
        report.source_bytes, report.index_bytes, bound, report.tables_bytes, report.tables_ratio
    );
    assert!(
        report.index_bytes <= bound,
        "{} > {bound}",
        report.index_bytes
    );
    // Cell and layer tables: the cell records plus a few bytes per (cell, layer).
    assert!(report.tables_bytes <= report.source_bytes + 160 * u64::from(report.cells));
    // The counts survive the compact encoding.
    let leaf = idx.cell_by_name("LEAF17").unwrap();
    let counts = idx.layer_counts(leaf).unwrap();
    assert_eq!(counts.len(), 40);
    assert!(
        counts
            .iter()
            .all(|c| !c.text && c.records == 1 && c.expanded == 1)
    );
}

/// A staircase polygon of `steps` rises, `2 * steps + 2` vertices, closed by a vertical edge.
fn staircase(rng: &mut Rng, x: i64, y: i64, steps: usize) -> Vec<Point> {
    let mut points = vec![Point::new(x, y)];
    let (mut cx, mut cy) = (x, y);
    for _ in 0..steps {
        cx += 1 + (rng.next() % 90) as i64;
        points.push(Point::new(cx, cy));
        cy += 1 + (rng.next() % 90) as i64;
        points.push(Point::new(cx, cy));
    }
    points.push(Point::new(x, cy));
    points
}

#[test]
fn fragmented_manhattan_tiles_are_no_bigger_than_the_source() {
    let dir = scratch();
    let src = dir.path().join("fragmented.oas");
    let mut w = writer(&src);
    w.begin_cell("FRAG", &[]).unwrap();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for _ in 0..40_000 {
        let layer = rng.next() % 40;
        let (x, y) = (
            (rng.next() % 2_000_000) as i64,
            (rng.next() % 2_000_000) as i64,
        );
        w.element(&Element::Polygon(Polygon {
            layer,
            datatype: 0,
            points: staircase(&mut rng, x, y, 5),
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    w.end_cell().unwrap();
    finish(w);
    let opts = IndexOptions {
        tile_all: true,
        ..IndexOptions::default()
    };
    let (_idx, report) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    eprintln!(
        "fragmented: source {} tile data {} ({:.3}) tiles {} tables {}",
        report.source_bytes,
        report.tile_bytes,
        report.tile_ratio,
        report.tiles,
        report.tables_bytes
    );
    assert!(
        report.tile_bytes + report.tables_bytes <= report.source_bytes,
        "tiles {} + tables {} over source {}",
        report.tile_bytes,
        report.tables_bytes,
        report.source_bytes
    );
    // The point-list tag and the larger leaves are worth several percent on this shape of data
    // (0.952 of the source with a pair per vertex and 4,096-shape leaves, 0.903 without).
    assert!(
        report.tile_bytes * 100 <= report.source_bytes * 93,
        "tile data {} is over 93% of source {}",
        report.tile_bytes,
        report.source_bytes
    );
}

/// A cell of `n` small shapes spread over a square: rectangles, or staircases of `steps` rises.
fn write_spread(path: &Path, n: usize, steps: Option<usize>) {
    let mut w = writer(path);
    w.begin_cell("SPREAD", &[]).unwrap();
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    for _ in 0..n {
        let (x, y) = (
            (rng.next() % 1_000_000) as i64,
            (rng.next() % 1_000_000) as i64,
        );
        let element = match steps {
            None => Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new(x, y),
                width: 1 + rng.next() % 90,
                height: 1 + rng.next() % 90,
                repetition: None,
                properties: vec![],
            }),
            Some(steps) => Element::Polygon(Polygon {
                layer: 1,
                datatype: 0,
                points: staircase(&mut rng, x, y, steps),
                repetition: None,
                properties: vec![],
            }),
        };
        w.element(&element).unwrap();
    }
    w.end_cell().unwrap();
    finish(w);
}

fn deepest_tile_level(path: &Path, opts: &IndexOptions) -> (u8, usize) {
    let opts = IndexOptions {
        force: true,
        ..opts.clone()
    };
    let (idx, _) = open_or_build(path, None, &opts, &mut |_| {}).unwrap();
    let id = idx.cell_by_name("SPREAD").unwrap();
    let tiles = idx.tiles(id).unwrap();
    (tiles.iter().map(|t| t.level).max().unwrap(), tiles.len())
}

#[test]
fn leaves_are_sized_by_raw_bytes_not_shape_count() {
    let dir = scratch();
    let opts = IndexOptions {
        tile_all: true,
        leaf_target_raw_bytes: 16 << 10,
        ..IndexOptions::default()
    };
    // The same number of shapes, far fewer than any shape cap, in very different amounts of data.
    let thin = dir.path().join("thin.oas");
    write_spread(&thin, 2_000, None);
    let fat = dir.path().join("fat.oas");
    write_spread(&fat, 2_000, Some(50));
    let (thin_level, thin_tiles) = deepest_tile_level(&thin, &opts);
    let (fat_level, fat_tiles) = deepest_tile_level(&fat, &opts);
    eprintln!(
        "thin: level {thin_level}, {thin_tiles} tiles; fat: level {fat_level}, {fat_tiles} tiles"
    );
    assert!(fat_level > thin_level, "{fat_level} <= {thin_level}");
    assert!(fat_tiles > thin_tiles);
    // A bigger target gives fewer, larger leaves.
    let big = IndexOptions {
        leaf_target_raw_bytes: 1 << 30,
        ..opts.clone()
    };
    let (big_level, _) = deepest_tile_level(&fat, &big);
    assert!(big_level < fat_level, "{big_level} >= {fat_level}");
}

#[test]
fn the_tile_layout_does_not_depend_on_threads_or_budget() {
    let dir = scratch();
    let src = dir.path().join("fat.oas");
    write_spread(&src, 2_000, Some(50));
    let build = |threads, budget| {
        let opts = IndexOptions {
            tile_all: true,
            leaf_target_raw_bytes: 16 << 10,
            threads,
            memory_budget: budget,
            force: true,
            ..IndexOptions::default()
        };
        let (idx, _) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
        let id = idx.cell_by_name("SPREAD").unwrap();
        idx.tiles(id)
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t.level,
                    t.tx.get(),
                    t.ty.get(),
                    t.part.get(),
                    t.shape_count.get(),
                )
            })
            .collect::<Vec<_>>()
    };
    let reference = build(1, 2 << 30);
    assert_eq!(build(4, 2 << 30), reference);
    assert_eq!(build(2, 256 << 20), reference);
}
