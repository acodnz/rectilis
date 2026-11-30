// SPDX-License-Identifier: MIT OR Apache-2.0
//! The skeleton: a preview from the name tables alone, built without a file, shared by chunks,
//! walked for outlines, and never reading a cell of a file it must not read in pieces.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_geom::{Point, Rect};
use rectilis_index::IndexError;
use rectilis_index::model::{CancelFlag, CellId, Control, LayerKey, Placement, Rep};
use rectilis_index::query::{CellBox, Cut, Query, QueryEvent, QueryOptions, ResultForm};
use rectilis_index::skeleton::{
    BoxSource, PreviewCache, PreviewContext, Skeleton, SkeletonBuilder, SkeletonKind,
    SkeletonOptions, SkeletonSnapshot, cell_cost, placement_cost,
};
use rectilis_index::source::{ReadCounters, Source};
use rectilis_oasis::{
    Cell, Element, NameMode, OasisLibrary, ReadOptions, Rectangle, SBoundingBox, Validation,
    WriteOptions, probe, read_strict_tables, write_oasis,
};

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
}

fn at(x: i64, y: i64) -> Placement {
    Placement {
        at: Point::new(x, y),
        mirror_x: false,
        angle_deg: 0.0,
        magnification: 1.0,
    }
}

fn grid(cols: u64, rows: u64, cx: i64, ry: i64) -> Rep {
    Rep::Grid {
        cols,
        rows,
        col_step: Point::new(cx, 0),
        row_step: Point::new(0, ry),
    }
}

/// The boxes a query reports, in order.
fn boxes_of(
    snap: &SkeletonSnapshot,
    q: &Query,
    opts: &QueryOptions,
) -> (Vec<CellBox>, rectilis_index::skeleton::PreviewStats) {
    let mut out = Vec::new();
    let stats = snap
        .query(q, opts, PreviewContext::default(), &mut |e: QueryEvent| {
            if let QueryEvent::CellBoxes(v) = e {
                out.extend(v);
            }
            Control::Continue
        })
        .expect("preview query");
    (out, stats)
}

fn default_opts() -> QueryOptions {
    QueryOptions {
        max_depth: u32::MAX,
        ..QueryOptions::default()
    }
}

// ---------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------

fn seed_file(dir: &Path) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("deep_hierarchy case");
    let path = dir.join("deep_hierarchy.gds");
    fs::write(&path, library_bytes(&case.library).expect("serialise")).expect("write seed");
    path
}

/// A strict OASIS file of at least 8 MiB with a box on every cell.
fn strict_file(dir: &Path) -> (PathBuf, u64) {
    let seed = seed_file(dir);
    let out = dir.join("large.oas");
    let report = generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: 8 << 20,
            mode: LargeMode::Hierarchical,
            seed: 1,
            fill: false,
        },
    )
    .expect("generate");
    (out, report.cells)
}

fn oasis_cells(n: usize) -> Vec<u8> {
    let cells = (0..n)
        .map(|i| Cell {
            name: format!("C{i}"),
            elements: vec![Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new(0, 0),
                width: 100,
                height: 100,
                repetition: None,
                properties: vec![],
            })],
            properties: vec![],
            name_properties: vec![],
        })
        .collect();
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

fn opts() -> SkeletonOptions {
    SkeletonOptions::default()
}

// ---------------------------------------------------------------------------------------
// Opening.
// ---------------------------------------------------------------------------------------

#[test]
fn strict_open_reads_names_and_boxes_only() {
    let dir = tempfile::tempdir().unwrap();
    let (path, cells) = strict_file(dir.path());
    let sk = Skeleton::open(&path, &opts()).expect("open");
    assert_eq!(sk.kind(), SkeletonKind::Strict);
    let snap = sk.snapshot();
    assert_eq!(snap.cell_count() as u64, cells);
    assert_eq!(snap.decoded(), 0);
    assert!(!snap.complete() && !snap.truncated());
    // Nothing read a cell or scanned the file.
    let counts = sk.read_counts();
    assert_eq!(counts.cells_read, 0);
    assert_eq!(counts.sequential_scans, 0);
    assert_eq!(counts.non_strict_cell_reads, 0);

    // The boxes are the property's, checked against the tables read directly.
    let bytes = fs::read(&path).unwrap();
    let read = ReadOptions::default();
    let features = probe(&bytes, &read).unwrap();
    let tables = read_strict_tables(&bytes, &features, &read).unwrap();
    let offsets = tables.cell_offsets().unwrap();
    let mut with_box = 0;
    for (i, (name, found)) in tables.cell_bounding_boxes().into_iter().enumerate() {
        let id = snap.cell_by_name(&name).expect("every name is a cell");
        let c = snap.cell(id).unwrap();
        assert_eq!(c.name, name);
        assert!(!c.decoded && !c.placements_complete && !c.ghost);
        match found {
            Some(SBoundingBox::Known(r)) => {
                with_box += 1;
                assert_eq!(c.bbox, Some(r), "{name}");
                assert_eq!(c.bbox_from, BoxSource::Property);
            }
            _ => {
                assert_eq!(c.bbox, None, "{name}");
                assert_eq!(c.bbox_from, BoxSource::None);
            }
        }
        // The cell's bytes begin at its S_CELL_OFFSET and stop at the next cell's.
        let range = c.source_range.clone().expect("a range");
        assert_eq!(Some(range.start), offsets[i].1);
        assert!(range.end > range.start, "{name}: {range:?}");
    }
    assert!(with_box > 0);
    assert_eq!(snap.meters_per_dbu(), 1e-6 / features.unit);
    // The list of tops puts the biggest box first.
    let tops = snap.top_cells();
    assert_eq!(tops.len(), snap.cell_count());
    let area = |id: CellId| snap.cell(id).unwrap().bbox.map_or(0, |b| b.area());
    assert!(tops.windows(2).all(|w| area(w[0]) >= area(w[1])));
}

#[test]
fn strict_open_takes_under_a_second() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = strict_file(dir.path());
    let started = Instant::now();
    let sk = Skeleton::open(&path, &opts()).expect("open");
    let took = started.elapsed();
    // An unoptimised build reads the 222,000 names of this file about 20 times slower than a
    // release build does, which is what the second is for.
    let limit = if cfg!(debug_assertions) { 10.0 } else { 1.0 };
    assert!(took.as_secs_f64() < limit, "{took:?}");
    assert!(sk.snapshot().cell_count() > 0);
}

#[test]
fn gds_and_sequential_open_with_no_cells() {
    let dir = tempfile::tempdir().unwrap();
    let gds = seed_file(dir.path());
    let sk = Skeleton::open(&gds, &opts()).expect("open gds");
    assert_eq!(sk.kind(), SkeletonKind::Gds);
    let snap = sk.snapshot();
    assert_eq!(snap.cell_count(), 0);
    let bytes = fs::read(&gds).unwrap();
    let (header, _) = rectilis_gds::scan_structures(&bytes).unwrap();
    assert_eq!(snap.meters_per_dbu(), header.meters_per_dbu);
    assert_eq!(sk.read_counts(), Default::default());

    // Non-strict OASIS: the START record only.
    let oas = dir.path().join("plain.oas");
    fs::write(&oas, oasis_cells(20)).unwrap();
    let sk = Skeleton::open(&oas, &opts()).expect("open sequential");
    assert_eq!(sk.kind(), SkeletonKind::Sequential);
    assert_eq!(sk.snapshot().cell_count(), 0);
    assert_eq!(sk.snapshot().meters_per_dbu(), 1e-6 / 1000.0);
    assert_eq!(sk.read_counts(), Default::default());

    // The same file gzip-wrapped is sequential too.
    let gz = dir.path().join("plain.oas.gz");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut enc, &oasis_cells(20)).unwrap();
    fs::write(&gz, enc.finish().unwrap()).unwrap();
    let sk = Skeleton::open(&gz, &opts()).expect("open gzip");
    assert_eq!(sk.kind(), SkeletonKind::Sequential);
    assert_eq!(sk.snapshot().cell_count(), 0);
    assert_eq!(sk.read_counts(), Default::default());

    // A gzip-wrapped GDSII stream is sequential, with the units of the stream inside.
    let gds_gz = dir.path().join("chip.gds.gz");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut enc, &bytes).unwrap();
    fs::write(&gds_gz, enc.finish().unwrap()).unwrap();
    let sk = Skeleton::open(&gds_gz, &opts()).expect("open gzip gds");
    assert_eq!(sk.kind(), SkeletonKind::Sequential);
    assert_eq!(sk.snapshot().cell_count(), 0);
    assert_eq!(sk.snapshot().meters_per_dbu(), header.meters_per_dbu);
    assert_eq!(sk.read_counts(), Default::default());

    // Neither is a layout.
    let junk = dir.path().join("junk.bin");
    fs::write(&junk, b"not a layout at all").unwrap();
    assert!(matches!(
        Skeleton::open(&junk, &opts()),
        Err(IndexError::Unsupported(_))
    ));
    fs::write(&junk, b"").unwrap();
    assert!(Skeleton::open(&junk, &opts()).is_err());
}

#[test]
fn skeleton_is_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<Skeleton>();
    check::<SkeletonSnapshot>();
    check::<PreviewCache>();
}

// ---------------------------------------------------------------------------------------
// Counters on the source.
// ---------------------------------------------------------------------------------------

#[test]
fn read_counters_count_cells_and_scans_across_sources() {
    let bytes = oasis_cells(4);
    let counters = Arc::new(ReadCounters::default());
    let read = ReadOptions::default();
    let a = Source::open_counted(&bytes, &read, counters.clone()).unwrap();
    let b = Source::open_counted(&bytes, &read, counters.clone()).unwrap();
    assert_eq!(a.read_counts(), Default::default());
    let mut starts = Vec::new();
    a.scan(&mut |e| {
        if let rectilis_index::source::SourceEvent::CellStart { name, offset } = e {
            starts.push((name, offset));
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(b.read_counts().sequential_scans, 1);
    // A cell of a file that is not strict is a non-strict read, from either source.
    let (name, offset) = starts[1].clone();
    let rectilis_index::source::CellName::Name(name) = name else {
        panic!("inline names");
    };
    b.read_cell(&name, offset..offset + 1, &mut |_| Ok(()))
        .unwrap();
    a.read_cell_untabled(&name, offset..offset + 1, &mut |_| Ok(()))
        .unwrap();
    let counts = counters.counts();
    assert_eq!(counts.cells_read, 2);
    assert_eq!(counts.non_strict_cell_reads, 2);
    assert_eq!(counts.sequential_scans, 1);
    // A fresh source starts again.
    let c = Source::open(&bytes, &read).unwrap();
    assert_eq!(c.read_counts(), Default::default());
}

#[test]
fn strict_cell_reads_are_not_non_strict_reads() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = strict_file(dir.path());
    let sk = Skeleton::open(&path, &opts()).unwrap();
    let snap = sk.snapshot();
    let id = snap
        .top_cells()
        .iter()
        .copied()
        .find(|&id| snap.cell(id).unwrap().source_range.is_some())
        .expect("a defined cell");
    let c = snap.cell(id).unwrap();
    sk.source()
        .unwrap()
        .read_cell_untabled(&c.name, c.source_range.clone().unwrap(), &mut |_| Ok(()))
        .unwrap();
    let counts = sk.read_counts();
    assert_eq!(counts.cells_read, 1);
    assert_eq!(counts.non_strict_cell_reads, 0);
}

// ---------------------------------------------------------------------------------------
// The walk.
// ---------------------------------------------------------------------------------------

#[test]
fn outline_query_emits_top_box() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = strict_file(dir.path());
    let sk = Skeleton::open(&path, &opts()).unwrap();
    let snap = sk.snapshot();
    let top = snap.top_cells()[0];
    let want = snap
        .cell(top)
        .unwrap()
        .bbox
        .expect("the biggest cell has a box");
    let (boxes, stats) = boxes_of(&snap, &Query::flat(top), &default_opts());
    assert_eq!(
        boxes,
        vec![CellBox {
            cell: top,
            bbox: want,
            count: 1,
            area: None,
            child_area: want.area(),
            // Nothing is decoded yet, so the box stands for a cell the preview has not read.
            cut: Cut::Preview,
        }]
    );
    assert_eq!(stats.stats.cell_boxes, 1);
    assert_eq!(stats.deps, Some(vec![(top, 0)]));
    // Moved, and cut to a region.
    let q = Query {
        transform: rectilis_geom::Transform {
            dx: 1000.0,
            dy: -500.0,
            ..rectilis_geom::Transform::IDENTITY
        },
        region: Some(rect(
            want.min.x + 1000,
            want.min.y - 500,
            want.min.x + 1010,
            want.min.y - 490,
        )),
        ..Query::flat(top)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 1);
    assert_eq!(boxes[0].bbox, q.region.unwrap());
    // A region that misses it, and a cell with no box, report nothing.
    let q = Query {
        region: Some(rect(
            want.max.x + 10,
            want.max.y + 10,
            want.max.x + 20,
            want.max.y + 20,
        )),
        ..Query::flat(top)
    };
    assert!(boxes_of(&snap, &q, &default_opts()).0.is_empty());
    let mut b = SkeletonBuilder::new(1e-9);
    let blank = b.cell("BLANK", None);
    let snap = b.build();
    assert!(
        boxes_of(&snap, &Query::flat(blank), &default_opts())
            .0
            .is_empty()
    );
}

/// TOP (decoded) places A (not decoded) in a grid, and C (decoded, no box of the file's) turned a
/// quarter, which places B (not decoded).
fn tree() -> (SkeletonSnapshot, [CellId; 4]) {
    let mut b = SkeletonBuilder::new(1e-9);
    let top = b.cell("TOP", Some(rect(0, 0, 2000, 2000)));
    let a = b.cell("A", Some(rect(0, 0, 100, 100)));
    let c = b.cell("C", None);
    let leaf = b.cell("B", Some(rect(0, 0, 50, 50)));
    b.place(top, a, at(0, 0), Some(grid(3, 2, 200, 300)));
    b.place(
        top,
        c,
        Placement {
            angle_deg: 90.0,
            ..at(1000, 0)
        },
        None,
    );
    b.place(c, leaf, at(10, 10), None);
    b.decoded(top);
    b.decoded(c);
    (b.build(), [top, a, c, leaf])
}

#[test]
fn builder_placements_are_walked() {
    let (snap, [top, a, c, leaf]) = tree();
    assert_eq!(snap.cell_count(), 4);
    assert_eq!(snap.decoded(), 2);
    assert!(!snap.complete());
    assert_eq!(snap.children(top), &[(a, 6), (c, 1)]);
    assert_eq!(snap.children(c), &[(leaf, 1)]);
    assert_eq!(snap.top_cells(), &[top]);
    // C's box comes from what it places.
    let cc = snap.cell(c).unwrap();
    assert_eq!(cc.bbox, Some(rect(10, 10, 60, 60)));
    assert_eq!(cc.bbox_from, BoxSource::Decoded);

    let (boxes, stats) = boxes_of(&snap, &Query::flat(top), &default_opts());
    // A: six copies as one box; B inside C: turned a quarter about the origin and moved.
    assert_eq!(
        boxes,
        vec![
            CellBox {
                cell: a,
                bbox: rect(0, 0, 500, 400),
                count: 6,
                area: None,
                child_area: snap.cell(a).unwrap().bbox.map_or(0, |r| r.area()),
                cut: Cut::Preview,
            },
            CellBox {
                cell: leaf,
                bbox: rect(940, 10, 990, 60),
                count: 1,
                area: None,
                child_area: snap.cell(leaf).unwrap().bbox.map_or(0, |r| r.area()),
                cut: Cut::Preview,
            },
        ]
    );
    assert_eq!(stats.stats.instances_visited, 1);
    let deps = stats.deps.expect("deps");
    let mut ids: Vec<u32> = deps.iter().map(|d| d.0.0).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![0, 1, 2, 3]);

    // A region takes the copies of A it meets.
    let q = Query {
        region: Some(rect(0, 0, 150, 150)),
        ..Query::flat(top)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 1);
    assert_eq!((boxes[0].cell, boxes[0].count), (a, 1));
    assert!(boxes[0].bbox.min == Point::new(0, 0) && boxes[0].bbox.max.x <= 150);

    // Depth 0: the children of TOP are the boundary, C reported as a box of its own.
    let q = Query {
        depth: 0,
        ..Query::flat(top)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    let cells: Vec<CellId> = boxes.iter().map(|b| b.cell).collect();
    assert_eq!(cells, vec![a, c]);
    assert_eq!(boxes[1].bbox, rect(940, 10, 990, 60));

    // A feature size over the whole layout makes it one box.
    let q = Query {
        min_feature: 10_000,
        ..Query::flat(top)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 1);
    assert_eq!(boxes[0].cell, top);
    // And one that makes only A's copies small makes boxes of them and enters C.
    let q = Query {
        min_feature: 100,
        ..Query::flat(top)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 2, "{boxes:?}");
}

#[test]
fn a_preview_box_of_a_cell_it_has_not_read_says_so() {
    // B is placed but never decoded, so the preview cannot say what is inside it yet. That is
    // not the depth and not the level of detail: the box opens by itself once the cell is read,
    // and calling it a summary would tell the reader to zoom, which would not help.
    let mut b = SkeletonBuilder::new(1e-9);
    let a = b.cell("A", Some(rect(0, 0, 100, 100)));
    let c = b.cell("B", Some(rect(0, 0, 100, 100)));
    b.place(a, c, at(10, 0), None);
    b.decoded(a);
    let snap = b.build();
    let (boxes, _) = boxes_of(&snap, &Query::flat(a), &default_opts());
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].cell, c);
    assert_eq!(boxes[0].cut, Cut::Preview);
}

#[test]
fn a_preview_box_held_back_by_the_depth_says_the_depth_cut_it() {
    // Both cells read, at depth 0, and B's 100-wide box below a feature size of 200: the depth
    // and the level of detail both apply to that placement at once, and the depth is the one the
    // user can act on, so it is the one reported. A is 1000 across so that the top itself is not
    // below the feature size, which would end the walk before the placement is reached.
    let mut b = SkeletonBuilder::new(1e-9);
    let a = b.cell("A", Some(rect(0, 0, 1000, 1000)));
    let c = b.cell("B", Some(rect(0, 0, 100, 100)));
    b.place(a, c, at(10, 0), None);
    b.decoded(a);
    b.decoded(c);
    let snap = b.build();
    let q = Query {
        depth: 0,
        min_feature: 200,
        ..Query::flat(a)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].cut, Cut::Depth);
}

#[test]
fn a_preview_top_too_small_to_draw_says_the_detail_cut_it() {
    // The top itself below the feature size ends the walk before any placement: one box, for the
    // top, and the reason is the level of detail. This branch had no test of its own until a
    // mutation survived - an earlier test reached it by accident, with geometry that was wrong
    // for what that test was about, and fixing the geometry took the only cover with it.
    let mut b = SkeletonBuilder::new(1e-9);
    let a = b.cell("A", Some(rect(0, 0, 100, 100)));
    let c = b.cell("B", Some(rect(0, 0, 50, 50)));
    b.place(a, c, at(10, 0), None);
    b.decoded(a);
    b.decoded(c);
    let snap = b.build();
    let q = Query {
        min_feature: 200,
        ..Query::flat(a)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].cell, a);
    assert_eq!(boxes[0].cut, Cut::Detail, "{boxes:?}");
}

#[test]
fn a_preview_box_both_small_and_unread_says_the_detail_cut_it() {
    // B is below the feature size and has not been read either. A zoom opens it and waiting does
    // not, because the preview will not read a cell this small, so the detail is the live reason.
    // A is 1000 across for the reason given in the test above.
    let mut b = SkeletonBuilder::new(1e-9);
    let a = b.cell("A", Some(rect(0, 0, 1000, 1000)));
    let c = b.cell("B", Some(rect(0, 0, 100, 100)));
    b.place(a, c, at(10, 0), None);
    b.decoded(a);
    let snap = b.build();
    let q = Query {
        min_feature: 200,
        ..Query::flat(a)
    };
    let (boxes, _) = boxes_of(&snap, &q, &default_opts());
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].cut, Cut::Detail);
}

#[test]
fn cycle_in_preview_stops() {
    let mut b = SkeletonBuilder::new(1e-9);
    let a = b.cell("A", Some(rect(0, 0, 100, 100)));
    let c = b.cell("B", Some(rect(0, 0, 100, 100)));
    b.place(a, c, at(10, 0), None);
    b.place(c, a, at(20, 0), None);
    b.decoded(a);
    b.decoded(c);
    let snap = b.build();
    let (boxes, stats) = boxes_of(&snap, &Query::flat(a), &default_opts());
    // A enters B, which places A again: that is a box, not another descent. No zoom and no key
    // press opens it, so the box says the cycle and not one of the other three reasons.
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    assert_eq!(boxes[0].cut, Cut::Cycle);
    assert_eq!(boxes[0].cell, a);
    assert_eq!(boxes[0].bbox, rect(30, 0, 130, 100));
    assert_eq!(stats.stats.instances_visited, 1);

    // Boxes computed through a cycle are unknown, whatever is above them.
    let mut b = SkeletonBuilder::new(1e-9);
    let x = b.cell("X", None);
    let y = b.cell("Y", None);
    let z = b.cell("Z", None);
    b.place(x, y, at(0, 0), None);
    b.place(y, x, at(0, 0), None);
    b.place(z, x, at(0, 0), None);
    for id in [x, y, z] {
        b.decoded(id);
    }
    let snap = b.build();
    for id in [x, y, z] {
        let c = snap.cell(id).unwrap();
        assert_eq!((c.bbox, c.bbox_from), (None, BoxSource::None), "{}", c.name);
    }
    assert!(
        boxes_of(&snap, &Query::flat(z), &default_opts())
            .0
            .is_empty()
    );
}

#[test]
fn bottom_up_boxes_follow_what_is_known() {
    let mut b = SkeletonBuilder::new(1e-9);
    let leaf = b.cell("LEAF", None);
    let empty = b.cell("EMPTY", None);
    let unknown = b.cell("UNKNOWN", None);
    let mid = b.cell("MID", None);
    let blind = b.cell("BLIND", None);
    b.own_bbox(leaf, rect(0, 0, 10, 10));
    b.place(mid, leaf, at(100, 100), Some(grid(2, 1, 50, 0)));
    b.place(mid, empty, at(5, 5), None);
    b.place(blind, unknown, at(0, 0), None);
    b.place(blind, leaf, at(0, 0), None);
    for id in [leaf, empty, mid, blind] {
        b.decoded(id);
    }
    let snap = b.build();
    let boxed = |id: CellId| snap.cell(id).unwrap().bbox;
    assert_eq!(boxed(leaf), Some(rect(0, 0, 10, 10)));
    assert_eq!(boxed(empty), None);
    assert_eq!(boxed(mid), Some(rect(100, 100, 160, 110)));
    // One child not decoded and without a box: the parent's box is not known.
    assert_eq!(boxed(blind), None);
    assert_eq!(snap.cell(mid).unwrap().bbox_from, BoxSource::Decoded);
}

#[test]
fn budget_truncates_placements() {
    // Four cells of a one-letter name and room for two placements.
    let cells = 4 * cell_cost("T");
    let two = 2 * placement_cost();
    let mut b = SkeletonBuilder::with_budget(1e-9, cells + two);
    let t = b.cell("T", Some(rect(0, 0, 100, 100)));
    let kids: Vec<CellId> = ["A", "B", "C"]
        .iter()
        .map(|n| b.cell(n, Some(rect(0, 0, 10, 10))))
        .collect();
    for (i, &k) in kids.iter().enumerate() {
        b.place(t, k, at(i as i64 * 20, 0), None);
    }
    b.decoded(t);
    let snap = b.build();
    assert!(snap.truncated());
    assert!(!snap.complete());
    assert_eq!(snap.used_bytes(), cells + two);
    assert_eq!(snap.children(t), &[(kids[0], 1), (kids[1], 1)]);
    let c = snap.cell(t).unwrap();
    assert!(c.decoded && !c.placements_complete);
    // A cell with a dropped placement is a box, not walked.
    let (boxes, _) = boxes_of(&snap, &Query::flat(t), &default_opts());
    assert_eq!(boxes.len(), 1);
    assert_eq!(boxes[0].cell, t);

    // A repetition of explicit offsets is charged for them.
    let point = std::mem::size_of::<Point>() as u64;
    let mut b =
        SkeletonBuilder::with_budget(1e-9, 2 * cell_cost("T") + placement_cost() + point * 3);
    let t = b.cell("T", None);
    let k = b.cell("K", None);
    let offsets: Vec<Point> = (0..4).map(|i| Point::new(i, 0)).collect();
    b.place(t, k, at(0, 0), Some(Rep::Explicit(offsets)));
    assert!(b.build().truncated());
}

#[test]
fn snapshot_shares_unchanged_chunks() {
    let mut b = SkeletonBuilder::new(1e-9);
    for i in 0..10_000 {
        b.cell(&format!("c{i}"), Some(rect(0, 0, 10, 10)));
    }
    let before = b.build();
    assert_eq!(before.cell_chunks().len(), 10);
    let mut edit = before.edit();
    edit.set_placements(CellId(5_000), vec![]);
    let after = edit.finish();
    let shared = before
        .cell_chunks()
        .iter()
        .zip(after.cell_chunks())
        .filter(|(a, b)| Arc::ptr_eq(a, b))
        .count();
    assert_eq!(shared, 9);
    assert_eq!(before.shared_link_chunks(&after), 9);
    // The snapshot taken before is as it was; the new one has the change.
    assert_eq!(before.version(CellId(5_000)), 0);
    assert!(!before.cell(CellId(5_000)).unwrap().decoded);
    assert_eq!(before.decoded(), 0);
    assert_eq!(after.version(CellId(5_000)), 1);
    assert!(after.cell(CellId(5_000)).unwrap().decoded);
    assert_eq!(after.decoded(), 1);
    assert_eq!(after.version(CellId(4_999)), 0);
    assert_eq!(after.identity(), before.identity());
}

#[test]
fn deps_detect_changed_cells() {
    let mut b = SkeletonBuilder::new(1e-9);
    let top = b.cell("TOP", Some(rect(0, 0, 1000, 1000)));
    let kid = b.cell("KID", Some(rect(0, 0, 100, 100)));
    let other = b.cell("OTHER", Some(rect(0, 0, 100, 100)));
    b.place(top, kid, at(0, 0), None);
    b.decoded(top);
    let snap = b.build();
    let (boxes, stats) = boxes_of(&snap, &Query::flat(top), &default_opts());
    assert_eq!(boxes.len(), 1);
    let deps = stats.deps.expect("deps");
    assert!(deps.contains(&(top, 0)) && deps.contains(&(kid, 0)));
    assert!(!deps.iter().any(|d| d.0 == other));
    assert!(snap.unchanged(&deps));

    // A change to a cell the walk never met leaves the answer alone.
    let mut e = snap.edit();
    e.set_placements(other, vec![]);
    let next = e.finish();
    assert!(next.unchanged(&deps));
    // One to a cell it did meet does not.
    let mut e = next.edit();
    e.set_placements(kid, vec![(other, at(0, 0), None)]);
    let later = e.finish();
    assert!(!later.unchanged(&deps));
    assert!(snap.unchanged(&deps));
    // Nor does a dependency on a cell that is not there.
    assert!(!snap.unchanged(&[(CellId(99), 0)]));
}

#[test]
fn a_changed_child_moves_the_boxes_above_it() {
    let mut b = SkeletonBuilder::new(1e-9);
    let top = b.cell("TOP", None);
    let kid = b.cell("KID", None);
    b.place(top, kid, at(1000, 0), None);
    b.decoded(top);
    let snap = b.build();
    assert_eq!(snap.cell(top).unwrap().bbox, None);
    let v = snap.version(top);
    let mut e = snap.edit();
    e.set_placements(kid, vec![]);
    e.set_own_bbox(kid, Some(rect(0, 0, 10, 10)));
    let next = e.finish();
    assert_eq!(next.cell(top).unwrap().bbox, Some(rect(1000, 0, 1010, 10)));
    assert_eq!(next.cell(top).unwrap().bbox_from, BoxSource::Decoded);
    assert!(next.version(top) > v);
    assert!(!next.unchanged(&[(top, v)]));
}

#[test]
fn hierarchical_query_is_unsupported() {
    let (snap, [top, ..]) = tree();
    let q = Query {
        form: ResultForm::Hierarchical,
        ..Query::flat(top)
    };
    let r = snap.query(
        &q,
        &default_opts(),
        PreviewContext::default(),
        &mut |_: QueryEvent| Control::Continue,
    );
    assert!(matches!(r, Err(IndexError::Unsupported(_))), "{r:?}");
}

#[test]
fn unknown_top_is_an_error_not_a_panic() {
    let (snap, _) = tree();
    let r = snap.query(
        &Query::flat(CellId(77)),
        &default_opts(),
        PreviewContext::default(),
        &mut |_: QueryEvent| Control::Continue,
    );
    assert!(matches!(r, Err(IndexError::UnknownCell(_))), "{r:?}");
}

#[test]
fn query_limits_are_errors() {
    // A deep decoded chain past max_depth.
    let mut b = SkeletonBuilder::new(1e-9);
    let ids: Vec<CellId> = (0..10)
        .map(|i| b.cell(&format!("L{i}"), Some(rect(0, 0, 10, 10))))
        .collect();
    for w in ids.windows(2) {
        b.place(w[0], w[1], at(0, 0), None);
    }
    for &id in &ids {
        b.decoded(id);
    }
    let snap = b.build();
    let q = Query::flat(ids[0]);
    let few = QueryOptions {
        max_depth: 3,
        ..QueryOptions::default()
    };
    let r = snap.query(&q, &few, PreviewContext::default(), &mut |_: QueryEvent| {
        Control::Continue
    });
    assert!(
        matches!(r, Err(IndexError::DepthExceeded { limit: 3 })),
        "{r:?}"
    );

    // A decoded child repeated more often than the budget of instances.
    let mut b = SkeletonBuilder::new(1e-9);
    let t = b.cell("T", Some(rect(0, 0, 1_000_000, 10)));
    let k = b.cell("K", Some(rect(0, 0, 1, 1)));
    b.place(t, k, at(0, 0), Some(grid(100_000, 1, 10, 0)));
    b.decoded(t);
    b.decoded(k);
    let snap = b.build();
    let tight = QueryOptions {
        max_instances: 1_000,
        ..default_opts()
    };
    let r = snap.query(
        &Query::flat(t),
        &tight,
        PreviewContext::default(),
        &mut |_: QueryEvent| Control::Continue,
    );
    assert!(matches!(r, Err(IndexError::BudgetExceeded { .. })), "{r:?}");
}

#[test]
fn cancel_and_stop_end_a_walk_with_no_deps() {
    let mut b = SkeletonBuilder::new(1e-9);
    let t = b.cell("T", Some(rect(0, 0, 1_000_000, 10)));
    let k = b.cell("K", Some(rect(0, 0, 1, 1)));
    b.place(t, k, at(0, 0), Some(grid(5_000, 1, 10, 0)));
    b.decoded(t);
    b.decoded(k);
    let snap = b.build();

    let flag = CancelFlag::new();
    flag.cancel();
    let ctx = PreviewContext {
        cancel: Some(&flag),
        ..PreviewContext::default()
    };
    let stats = snap
        .query(
            &Query::flat(t),
            &default_opts(),
            ctx,
            &mut |_: QueryEvent| Control::Continue,
        )
        .unwrap();
    assert!(stats.stats.cancelled && stats.stats.stopped);
    assert_eq!(stats.deps, None);

    // A sink that stops after its first batch.
    let mut b = SkeletonBuilder::new(1e-9);
    let t = b.cell("T", Some(rect(0, 0, 1_000, 1_000)));
    let kids: Vec<CellId> = (0..10)
        .map(|i| b.cell(&format!("K{i}"), Some(rect(0, 0, 1, 1))))
        .collect();
    for (i, &k) in kids.iter().enumerate() {
        b.place(t, k, at(i as i64 * 10, 0), None);
    }
    b.decoded(t);
    let snap = b.build();
    let small_batches = QueryOptions {
        batch_shapes: 4,
        ..default_opts()
    };
    let mut events = 0;
    let stats = snap
        .query(
            &Query::flat(t),
            &small_batches,
            PreviewContext::default(),
            &mut |_: QueryEvent| {
                events += 1;
                Control::Stop
            },
        )
        .unwrap();
    assert_eq!(events, 1);
    assert!(stats.stats.stopped && !stats.stats.cancelled);
    assert_eq!(stats.deps, None);
    // Without stopping, ten boxes come in batches of four.
    let mut sizes = Vec::new();
    snap.query(
        &Query::flat(t),
        &small_batches,
        PreviewContext::default(),
        &mut |e: QueryEvent| {
            if let QueryEvent::CellBoxes(v) = e {
                sizes.push(v.len());
            }
            Control::Continue
        },
    )
    .unwrap();
    assert_eq!(sizes, vec![4, 4, 2]);
}

#[test]
fn deps_over_the_limit_mean_always_rebuild() {
    let mut b = SkeletonBuilder::new(1e-9);
    let t = b.cell("T", Some(rect(0, 0, 1_000_000, 1_000)));
    for i in 0..5_000 {
        let k = b.cell(&format!("K{i}"), Some(rect(0, 0, 1, 1)));
        b.place(t, k, at(i * 10, 0), None);
    }
    b.decoded(t);
    let snap = b.build();
    let (boxes, stats) = boxes_of(&snap, &Query::flat(t), &default_opts());
    assert_eq!(boxes.len(), 5_000);
    assert_eq!(stats.deps, None);
}

#[test]
fn skeleton_edit_moves_generation_and_keeps_old_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = strict_file(dir.path());
    let sk = Skeleton::open(&path, &opts()).unwrap();
    let before = sk.snapshot();
    assert_eq!(sk.generation(), 0);
    sk.edit(|_| {});
    assert_eq!(sk.generation(), 0);
    let id = before.top_cells()[0];
    sk.edit(|e| {
        e.set_placements(id, vec![]);
        e.add_layers(&[LayerKey {
            layer: 3,
            datatype: 0,
        }]);
    });
    assert_eq!(sk.generation(), 1);
    let after = sk.snapshot();
    assert_eq!(before.decoded(), 0);
    assert_eq!(after.decoded(), 1);
    assert_eq!(after.layers().len(), 1);
    assert_eq!(after.identity(), before.identity());
    assert_eq!(sk.read_counts().cells_read, 0);
}

// ---------------------------------------------------------------------------------------
// The preview cache.
// ---------------------------------------------------------------------------------------

#[test]
fn preview_cache_is_bounded_and_keyed_by_version() {
    let cache = PreviewCache::new(100);
    assert!(cache.insert(1, CellId(0), 0, Arc::new("a".to_string()), 40));
    assert!(cache.insert(1, CellId(1), 0, Arc::new("b".to_string()), 40));
    // Touch the first so the second is the one to go.
    assert_eq!(
        cache
            .get::<String>(1, CellId(0), 0)
            .as_deref()
            .map(String::as_str),
        Some("a")
    );
    assert!(cache.insert(1, CellId(2), 0, Arc::new("c".to_string()), 40));
    assert!(cache.get::<String>(1, CellId(1), 0).is_none());
    assert!(cache.get::<String>(1, CellId(0), 0).is_some());
    assert!(cache.used_bytes() <= cache.capacity());
    // Another version, another skeleton and another type are other keys.
    assert!(cache.get::<String>(1, CellId(0), 1).is_none());
    assert!(cache.get::<String>(2, CellId(0), 0).is_none());
    assert!(cache.get::<u32>(1, CellId(0), 0).is_none());
    // Too big for the whole cache: refused, and nothing is lost for it.
    assert!(!cache.insert(1, CellId(9), 0, Arc::new("x".to_string()), 101));
    assert_eq!(cache.len(), 2);
    // Replacing an entry does not double-count it.
    assert!(cache.insert(1, CellId(0), 0, Arc::new("a2".to_string()), 50));
    assert_eq!(cache.used_bytes(), 90);
}

#[test]
fn names_over_the_memory_budget_are_refused_before_they_are_built() {
    let dir = tempfile::tempdir().unwrap();
    let (path, cells) = strict_file(dir.path());
    assert!(cells > 100_000);
    // The names of 222,719 cells cannot fit in 4 MiB: the table read is stopped by the budget
    // and the error says so, instead of the names being read in full and counted afterwards.
    for budget in [1 << 20, 4 << 20, 16 << 20] {
        let small = SkeletonOptions {
            memory_budget: budget,
            ..opts()
        };
        let r = Skeleton::open(&path, &small);
        assert!(
            matches!(
                r,
                Err(IndexError::TablesOverBudget {
                    what: "skeleton name tables",
                    more_than: true,
                    ..
                })
            ),
            "{budget}: {:?}",
            r.err()
        );
    }
    // Enough for the names: opens, and the snapshot is charged within the budget.
    let ok = SkeletonOptions {
        memory_budget: 128 << 20,
        ..opts()
    };
    let sk = Skeleton::open(&path, &ok).expect("fits the default share");
    assert!(sk.snapshot().used_bytes() <= ok.memory_budget);
    // The per-cell figure, for the report.
    eprintln!("per cell (name of 10): {}", cell_cost("0123456789"));
}
