// SPDX-License-Identifier: MIT OR Apache-2.0
//! A query's native stack is bounded by `MAX_WALK_DEPTH` whatever the query mode: a hierarchy
//! deeper than the walk limit is `DepthExceeded` on a 2 MiB thread (the default of
//! `std::thread::spawn` and the test harness), never a stack overflow. The chain has big cells
//! at the top, which a query descends into, and a raster-sized bottom, which a query of the
//! level of detail builds a raster of with a query of its own (from depth 0 under the level the
//! outer walk has reached).
use std::fs;

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CancelFlag, CellId, Control, Placement};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{MAX_WALK_DEPTH, Query, QueryContext, QueryEvent, QueryOptions};
use rectilis_index::skeleton::{
    PreviewContext, Skeleton, SkeletonBuilder, SkeletonOptions, SkeletonSnapshot,
};
use rectilis_index::{Index, IndexError, open_or_build};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Validation, WriteOptions,
    write_oasis,
};

fn rect(layer: u64, size: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(0, 0),
        width: size,
        height: size,
        repetition: None,
        properties: vec![],
    })
}

/// Cells `C0` (the top) to `C{n - 1}`, each holding the next; the first `big` have rectangles a
/// million units across, the rest twenty. Every cell has eight rectangles, enough for a raster.
fn chain(n: usize, big: usize) -> Vec<u8> {
    let cells = (0..n)
        .map(|i| {
            let size = if i < big { 1_000_000 } else { 20 };
            let mut elements: Vec<Element> = (0..8).map(|k| rect(1 + k % 3, size)).collect();
            if i + 1 < n {
                elements.push(Element::Placement(rectilis_oasis::Placement {
                    cell: NameRef::Name(format!("C{}", i + 1)),
                    at: Point::new(0, 0),
                    flip: false,
                    magnification: 1.0,
                    angle_deg: 0.0,
                    repetition: None,
                    properties: vec![],
                }));
            }
            Cell {
                name: format!("C{i}"),
                elements,
                properties: vec![],
                name_properties: vec![],
            }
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

fn build(bytes: &[u8]) -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    (dir, idx)
}

/// Runs the query on a thread with a stack of `stack` bytes; an overflow aborts the process.
fn run(idx: &Index, opts: &QueryOptions, min_feature: u64, stack: usize) -> Result<(), IndexError> {
    let q = Query {
        min_feature,
        texts: false,
        ..Query::flat(idx.cell_by_name("C0").unwrap())
    };
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(s, || {
                idx.query(&q, opts, &mut |_: QueryEvent| Control::Continue)
                    .map(|_| ())
            })
            .unwrap()
            .join()
            .expect("the query must not overflow its stack")
    })
}

/// As `run`, with a shared cache and a cancel flag (never cancelled) in the query's context.
fn run_shared(
    idx: &Index,
    opts: &QueryOptions,
    min_feature: u64,
    stack: usize,
) -> Result<(), IndexError> {
    let q = Query {
        min_feature,
        texts: false,
        ..Query::flat(idx.cell_by_name("C0").unwrap())
    };
    let cache = QueryCache::new(8 << 20);
    let flag = CancelFlag::new();
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(s, || {
                let ctx = QueryContext {
                    cache: Some(&cache),
                    cancel: Some(&flag),
                    hidden: None,
                    context: None,
                };
                idx.query_with(&q, opts, ctx, &mut |_: QueryEvent| Control::Continue)
                    .map(|_| ())
            })
            .unwrap()
            .join()
            .expect("the query must not overflow its stack")
    })
}

fn too_deep(r: Result<(), IndexError>) {
    assert!(
        matches!(r, Err(IndexError::DepthExceeded { limit }) if limit == MAX_WALK_DEPTH),
        "{r:?}"
    );
}

const TWO_MIB: usize = 2 << 20;

fn unlimited(lod: bool, rasters: bool) -> QueryOptions {
    let base = if lod {
        QueryOptions::with_lod()
    } else {
        QueryOptions::default()
    };
    QueryOptions {
        max_depth: u32::MAX,
        lod_raster_px: if rasters { base.lod_raster_px } else { 0 },
        ..base
    }
}

#[test]
fn lod_off_on_a_small_stack() {
    let n = MAX_WALK_DEPTH as usize + 300;
    let (_d, idx) = build(&chain(n, n));
    too_deep(run(&idx, &unlimited(false, false), 0, TWO_MIB));
}

#[test]
fn lod_on_without_rasters_on_a_small_stack() {
    let n = MAX_WALK_DEPTH as usize + 300;
    let (_d, idx) = build(&chain(n, n));
    too_deep(run(&idx, &unlimited(true, false), 1, TWO_MIB));
}

#[test]
fn lod_on_with_a_raster_sized_bottom_on_a_small_stack() {
    // Seven tenths of the limit of big cells, then as many raster-sized ones again: the raster's
    // query starts from depth 0 under the level the outer walk has reached.
    let half = MAX_WALK_DEPTH as usize * 7 / 10;
    let (_d, idx) = build(&chain(2 * half, half));
    too_deep(run(&idx, &unlimited(true, true), 1, TWO_MIB));
}

#[test]
fn shared_cache_walk_fits_2_mib() {
    // The raster-sized bottom again, now with the shared cache looked in and published to and
    // the flag looked at on the way down, twice so that the second walk runs over a warm cache.
    let half = MAX_WALK_DEPTH as usize * 7 / 10;
    let (_d, idx) = build(&chain(2 * half, half));
    too_deep(run_shared(&idx, &unlimited(true, true), 1, TWO_MIB));
    let n = MAX_WALK_DEPTH as usize + 300;
    let (_d, idx) = build(&chain(n, n));
    too_deep(run_shared(&idx, &unlimited(true, false), 1, TWO_MIB));
    too_deep(run_shared(&idx, &unlimited(false, false), 0, TWO_MIB));
}

/// A chain of `n` decoded cells, each placing the next. With `boxes` the file gives each its box;
/// without, the boxes are worked out from the bottom cell's own shapes up the whole chain.
fn preview_chain(n: usize, boxes: bool) -> SkeletonSnapshot {
    let unit = Rect {
        min: Point::new(0, 0),
        max: Point::new(10, 10),
    };
    let mut b = SkeletonBuilder::new(1e-9);
    let ids: Vec<CellId> = (0..n)
        .map(|i| b.cell(&format!("C{i}"), boxes.then_some(unit)))
        .collect();
    let at = Placement {
        at: Point::new(1, 0),
        mirror_x: false,
        angle_deg: 0.0,
        magnification: 1.0,
    };
    for w in ids.windows(2) {
        b.place(w[0], w[1], at, None);
    }
    for &id in &ids {
        b.decoded(id);
    }
    if let Some(&last) = ids.last() {
        b.own_bbox(last, unit);
    }
    b.build()
}

fn preview_walk(snap: &SkeletonSnapshot, stack: usize) -> Result<u64, IndexError> {
    let opts = QueryOptions {
        max_depth: u32::MAX,
        ..QueryOptions::default()
    };
    let q = Query::flat(CellId(0));
    let flag = CancelFlag::new();
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(s, || {
                let ctx = PreviewContext {
                    cache: None,
                    cancel: Some(&flag),
                };
                snap.query(&q, &opts, ctx, &mut |_: QueryEvent| Control::Continue)
                    .map(|s| s.stats.instances_visited)
            })
            .unwrap()
            .join()
            .expect("the preview walk must not overflow its stack")
    })
}

#[test]
fn preview_walk_fits_2_mib() {
    // A chain exactly as deep as the walk allows is walked to its bottom; one a little deeper is
    // refused as the index's walk refuses it.
    let n = MAX_WALK_DEPTH as usize;
    let visited = preview_walk(&preview_chain(n + 1, true), TWO_MIB).expect("at the limit");
    assert_eq!(visited, u64::from(MAX_WALK_DEPTH));
    too_deep(preview_walk(&preview_chain(n + 300, true), TWO_MIB).map(|_| ()));
}

#[test]
fn preview_box_computation_fits_2_mib() {
    // Boxes worked out bottom-up through a chain many times the walk's depth, as the snapshot is
    // built and again as it is edited, all on 2 MiB.
    let n = MAX_WALK_DEPTH as usize * 150;
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(TWO_MIB)
            .spawn_scoped(s, || {
                let snap = preview_chain(n, false);
                let top = snap.cell(CellId(0)).unwrap();
                assert_eq!(
                    top.bbox.map(|b| (b.min.x, b.max.x)),
                    Some((n as i64 - 1, n as i64 + 9))
                );
                let mut e = snap.edit();
                e.set_own_bbox(
                    CellId(n as u32 - 1),
                    Some(Rect {
                        min: Point::new(0, 0),
                        max: Point::new(20, 10),
                    }),
                );
                let next = e.finish();
                assert_eq!(
                    next.cell(CellId(0)).unwrap().bbox.map(|b| b.max.x),
                    Some(n as i64 + 19)
                );
            })
            .unwrap()
            .join()
            .expect("the box computation must not overflow its stack")
    });
}

/// Every frame of the walk carries a `Result` of an `IndexError`, so a bigger error is a deeper
/// stack at every level (a `&'static str` added to one variant once overflowed this file's walk).
#[test]
fn the_error_type_stays_small() {
    let size = std::mem::size_of::<rectilis_index::IndexError>();
    assert!(size <= 64, "IndexError is {size} bytes");
}

/// A GDSII library of `n` structures `L0` to `L{n - 1}`, each with a rectangle and a reference to
/// the next, as bytes.
fn gds_chain(n: usize) -> Vec<u8> {
    use rectilis_gds::{Boundary, Element as G, Library, Sref, Strans, Structure};
    let structures = (0..n)
        .map(|i| {
            let mut elements = vec![G::Boundary(Boundary {
                layer: 1,
                datatype: 0,
                points: [(0, 0), (20, 0), (20, 10), (0, 10)]
                    .iter()
                    .map(|&(x, y)| Point::new(x, y))
                    .collect(),
                properties: vec![],
            })];
            if i + 1 < n {
                elements.push(G::Sref(Sref {
                    sname: format!("L{}", i + 1),
                    strans: Strans::default(),
                    origin: Point::new(1, 0),
                    properties: vec![],
                }));
            }
            Structure {
                name: format!("L{i}"),
                elements,
            }
        })
        .collect();
    let lib = Library {
        name: "CHAIN".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures,
    };
    rectilis_fixtures::library_bytes(&lib).expect("serialise")
}

/// Decoded content on a 2 MiB thread: a skeleton of a GDSII chain as deep as the walk allows,
/// opened, given its cells by a prepass that decodes nothing, and then decoded on demand one level
/// to a query (the cells have no boxes until their children are decoded, so a query asks for the
/// cells nothing is known of), until the walk draws every level. The decode, the discovery of the
/// cells to ask for and the walk that emits shapes are all iterative.
#[test]
fn preview_content_walk_fits_2_mib() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let n = MAX_WALK_DEPTH as usize + 1;
    for (levels, deep) in [(n, false), (n + 300, true)] {
        let path = dir.path().join(format!("chain-{levels}.gds"));
        fs::write(&path, gds_chain(levels)).unwrap();
        let result: Result<(u64, u64), IndexError> = std::thread::scope(|s| {
            std::thread::Builder::new()
                .stack_size(TWO_MIB)
                .spawn_scoped(s, || {
                    let sk = Skeleton::open(
                        &path,
                        &SkeletonOptions {
                            threads: 2,
                            total_bytes: 0,
                            ..SkeletonOptions::default()
                        },
                    )?;
                    sk.prepass(&CancelFlag::new(), &mut |_| {})?;
                    let opts = QueryOptions {
                        max_depth: u32::MAX,
                        ..QueryOptions::default()
                    };
                    let top = sk.snapshot().cell_by_name("L0").expect("the top");
                    let mut rounds = 0;
                    loop {
                        let before = sk.generation();
                        let mut shapes = 0u64;
                        sk.query(&Query::flat(top), &opts, None, &mut |e: QueryEvent| {
                            if let QueryEvent::Shapes(b) = e {
                                shapes += (b.starts.len() - 1) as u64;
                            }
                            Control::Continue
                        })?;
                        rounds += 1;
                        if sk.generation() == before || rounds > levels + 5 {
                            return Ok((shapes, sk.read_counts().cells_read));
                        }
                    }
                })
                .unwrap()
                .join()
                .expect("decoding and walking content must not overflow the stack")
        });
        if deep {
            too_deep(result.map(|_| ()));
        } else {
            let (shapes, reads) = result.expect("a chain at the limit");
            // A rectangle in every level, drawn, and each cell read once.
            assert_eq!(shapes, n as u64);
            assert_eq!(reads, n as u64);
        }
    }
}

/// A non-strict file the observer test has a skeleton of: it has no cells to read.
fn sequential_file(dir: &std::path::Path) -> std::path::PathBuf {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "ONLY".into(),
            elements: vec![rect(1, 10)],
            properties: vec![],
            name_properties: vec![],
        }],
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
    let path = dir.join("only.oas");
    fs::write(&path, bytes).unwrap();
    path
}

/// A chain many times the walk's depth reported by a build's scan to a skeleton: the boxes are
/// worked out bottom-up as the cells arrive in batches and as `names` ends the scan, all on 2 MiB.
#[test]
fn observed_chain_fits_2_mib() {
    use rectilis_index::observe::{BuildObserver, ScannedCell};
    use rectilis_index::source::{CellName, InstanceRaw};

    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = sequential_file(dir.path());
    let n = MAX_WALK_DEPTH as usize * 150;
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(TWO_MIB)
            .spawn_scoped(s, || {
                let sk = Skeleton::open(&path, &SkeletonOptions::default()).unwrap();
                let at = Placement {
                    at: Point::new(1, 0),
                    mirror_x: false,
                    angle_deg: 0.0,
                    magnification: 1.0,
                };
                let unit = Rect {
                    min: Point::new(0, 0),
                    max: Point::new(10, 10),
                };
                // The bottom cell first, as a file may list them in any order; every cell
                // names the next one down, which is a ghost until it arrives.
                for i in (0..n).rev() {
                    let name = CellName::Name(format!("C{i}"));
                    let child: Vec<InstanceRaw> = (i > 0)
                        .then(|| InstanceRaw {
                            properties: None,
                            child: CellName::Name(format!("C{}", i - 1)),
                            placement: at,
                            rep: None,
                        })
                        .into_iter()
                        .collect();
                    sk.cell(&ScannedCell {
                        name: &name,
                        source_range: 0..0,
                        own_bbox: (i == 0).then_some(unit),
                        shape_records: u64::from(i == 0),
                        layers: &[],
                        instances: &child,
                        instances_truncated: false,
                    });
                }
                sk.names(&[]);
                let snap = sk.snapshot();
                assert_eq!(snap.cell_count(), n);
                let top = snap.cell_by_name(&format!("C{}", n - 1)).unwrap();
                assert_eq!(
                    snap.cell(top).unwrap().bbox.map(|b| (b.min.x, b.max.x)),
                    Some((n as i64 - 1, n as i64 + 9))
                );
                assert_eq!(snap.top_cells(), &[top]);
                assert!(snap.complete());
            })
            .unwrap()
            .join()
            .expect("the observer's edits must not overflow the stack")
    });
}

/// Geometry from the running build on a 2 MiB thread: a non-strict chain as deep as the walk
/// allows is built there with an observing skeleton, and read twice by a query that descends the
/// whole chain: from the tiles the build has written, just before it publishes, and, once the
/// tiles are gone, from the coverage its scan gathered. The scan, the observer's edits, the walk
/// that reads parts out of a section file and the walk that draws grids are all iterative.
#[test]
fn progressive_walk_fits_2_mib() {
    use rectilis_index::model::LayerKey;
    use rectilis_index::observe::{BuildObserver, ScannedCell, WrittenTiles};
    use rectilis_index::source::CellName;
    use std::sync::Mutex;

    struct Both<'a> {
        sk: &'a Skeleton,
        top: &'a str,
        at_publish: Mutex<Option<(u64, u64)>>,
    }

    fn query(sk: &Skeleton, top: CellId, min_feature: u64) -> (u64, u64) {
        let opts = QueryOptions {
            max_depth: u32::MAX,
            ..rectilis_index::query::QueryOptions::with_lod()
        };
        let (mut shapes, mut grids) = (0u64, 0u64);
        sk.query(
            &Query {
                min_feature,
                texts: false,
                ..Query::flat(top)
            },
            &opts,
            None,
            &mut |e: QueryEvent| {
                match e {
                    QueryEvent::Shapes(b) => shapes += (b.starts.len() - 1) as u64,
                    QueryEvent::Coverage(g) => grids += g.len() as u64,
                    _ => {}
                }
                Control::Continue
            },
        )
        .expect("the walk of a chain at the limit");
        (shapes, grids)
    }

    impl BuildObserver for Both<'_> {
        fn cell(&self, cell: &ScannedCell<'_>) {
            self.sk.cell(cell);
        }
        fn names(&self, cells: &[(String, u64)]) {
            self.sk.names(cells);
        }
        fn wants_progressive(&self) -> bool {
            true
        }
        fn shape_boxes(&self, cell: &CellName, reached: u64, boxes: &[(LayerKey, Rect)]) {
            self.sk.shape_boxes(cell, reached, boxes);
        }
        fn tiles_written(&self, cell: &str, tiles: &WrittenTiles<'_>) {
            self.sk.tiles_written(cell, tiles);
        }
        fn publishing(&self) {
            self.sk.flush_progress();
            let snap = self.sk.snapshot();
            if let Some(top) = snap.cell_by_name(self.top) {
                *self.at_publish.lock().unwrap() = Some(query(self.sk, top, 0));
            }
            self.sk.publishing();
        }
    }

    let n = MAX_WALK_DEPTH as usize + 1;
    let shapes = 1_100u64;
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let cells: Vec<Cell> = (0..n)
        .map(|i| {
            let mut elements: Vec<Element> = (0..shapes)
                .map(|k| {
                    Element::Rectangle(Rectangle {
                        layer: 1 + k % 3,
                        datatype: 0,
                        at: Point::new((k * 37 % 500) as i64, (k * 91 % 300) as i64),
                        width: 5 + k % 7,
                        height: 6,
                        repetition: None,
                        properties: vec![],
                    })
                })
                .collect();
            if i > 0 {
                elements.push(Element::Placement(rectilis_oasis::Placement {
                    cell: NameRef::Name(format!("C{}", i - 1)),
                    at: Point::new(700, 0),
                    flip: false,
                    magnification: 1.0,
                    angle_deg: 0.0,
                    repetition: None,
                    properties: vec![],
                }));
            }
            Cell {
                name: format!("C{i}"),
                elements,
                properties: vec![],
                name_properties: vec![],
            }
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
    let mut bytes = Vec::new();
    write_oasis(
        &lib,
        &WriteOptions {
            names: NameMode::Inline,
            strict: false,
            cblocks: false,
            validation: Validation::Crc32,
            table_offsets_in_end: false,
            use_modal: false,
        },
        &mut bytes,
    )
    .unwrap();
    let path = dir.path().join("chain.oas");
    fs::write(&path, bytes).unwrap();
    let top_name = format!("C{}", n - 1);
    let (published, after) = std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(TWO_MIB)
            .spawn_scoped(s, || {
                let sk = Skeleton::open(&path, &SkeletonOptions::default()).unwrap();
                let both = Both {
                    sk: &sk,
                    top: &top_name,
                    at_publish: Mutex::new(None),
                };
                let opts = IndexOptions {
                    threads: 2,
                    tile_all: true,
                    ..IndexOptions::default()
                };
                rectilis_index::open_or_build_observed(&path, None, &opts, &mut |_| {}, &both)
                    .unwrap();
                let top = sk.snapshot().cell_by_name(&top_name).unwrap();
                let published = both.at_publish.lock().unwrap().take();
                // Once the tiles are gone the cells are drawn from their coverage.
                (published, query(&sk, top, 50))
            })
            .unwrap()
            .join()
            .expect("the progressive walks must not overflow the stack")
    });
    let (drawn, grids) = published.expect("queried at publishing");
    // Every level's shapes (each cell's own and its placement's rectangle), read from tiles.
    assert_eq!(
        drawn,
        n as u64 * shapes,
        "a rectangle for each shape of each level"
    );
    assert_eq!(grids, 0, "tiles are exact: no grid stands in for them");
    assert_eq!(after.0, 0, "after publishing no shape is read");
    assert_eq!(after.1, n as u64, "a grid for each level");
}
