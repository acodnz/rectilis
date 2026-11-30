// SPDX-License-Identifier: MIT OR Apache-2.0
//! A build that can be watched and stopped: an observer sees each cell as its scan ends, a
//! preview fills in from it without the source being read in pieces, and a cancel ends a build
//! quickly wherever it is (inside one huge cell, waiting for budget, publishing, waiting for the
//! lock) and leaves no work file behind.
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_gds::{Boundary, Element as GdsElement, Library, Sref, Strans, Structure};
use rectilis_geom::{Point, Rect};
use rectilis_index::build::{IndexOptions, Phase, Progress};
use rectilis_index::format::{Header, SectionEntry, section};
use rectilis_index::model::{CancelFlag, Control, LayerKey};
use rectilis_index::observe::{BuildObserver, OBSERVED_INSTANCES, OBSERVED_OFFSETS, ScannedCell};
use rectilis_index::query::{Query, QueryEvent, QueryOptions};
use rectilis_index::skeleton::{Skeleton, SkeletonKind, SkeletonOptions};
use rectilis_index::source::{CellName, InstanceRaw};
use rectilis_index::store::IndexLock;
use rectilis_index::{IndexError, open_or_build, open_or_build_observed};
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Rectangle, Repetition, Validation,
    WriteOptions, write_oasis,
};
use zerocopy::FromBytes;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// A scratch directory for a test that times a cancel, in the system's temporary directory
/// rather than under the target directory. Between the cancel and the return, the build reads
/// its spill files back and deletes its work directory, so a target directory on a network
/// volume puts that volume's latency into the measurement: with the target on a busy NAS disk
/// image, the same binary under the same CPU load took 186 to 1,563 ms from cancel to return,
/// all of the excess spent waiting on reads and deletes, and 2 to 122 ms with the files on the
/// local disk.
fn timed_scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

// ---------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------

fn oasis_rect(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn oasis_place(child: &str, at: Point, repetition: Option<Repetition>) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(child.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition,
        properties: vec![],
    })
}

fn oasis_bytes(cells: Vec<(String, Vec<Element>)>, names: NameMode, strict: bool) -> Vec<u8> {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: cells
            .into_iter()
            .map(|(name, elements)| Cell {
                name,
                elements,
                properties: vec![],
                name_properties: vec![],
            })
            .collect(),
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names,
        strict,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    bytes
}

/// 120 cells, each placing a few earlier ones, some with enough shapes to be tiled.
fn cell_specs() -> Vec<(String, Vec<Element>)> {
    (0..120i64)
        .map(|c| {
            let mut elements: Vec<Element> = (0..(c % 30))
                .map(|k| {
                    oasis_rect(
                        1 + (k as u64 % 3),
                        (k * 37 + c) % 500,
                        (k * 91) % 300,
                        5 + k as u64,
                        6,
                    )
                })
                .collect();
            elements.push(oasis_rect(7, 0, 0, 10 + c as u64, 20));
            for back in [1, 3, 11] {
                if c >= back {
                    elements.push(oasis_place(
                        &format!("C{}", c - back),
                        Point::new(back * 600, c),
                        None,
                    ));
                }
            }
            (format!("C{c}"), elements)
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Strict,
    NonStrict,
    NonStrictNumbered,
    Gds,
}

const KINDS: [Kind; 4] = [
    Kind::Strict,
    Kind::NonStrict,
    Kind::NonStrictNumbered,
    Kind::Gds,
];

fn gds_bytes() -> Vec<u8> {
    let structures = (0..120i64)
        .map(|c| {
            let mut elements: Vec<GdsElement> = (0..(c % 30))
                .map(|k| {
                    gds_rect(
                        1 + (k as u16 % 3),
                        (k * 37 + c) % 500,
                        (k * 91) % 300,
                        5 + k,
                        6,
                    )
                })
                .collect();
            elements.push(gds_rect(7, 0, 0, 10 + c, 20));
            for back in [1, 3, 11] {
                if c >= back {
                    elements.push(GdsElement::Sref(Sref {
                        sname: format!("C{}", c - back),
                        strans: Strans::default(),
                        origin: Point::new(back * 600, c),
                        properties: vec![],
                    }));
                }
            }
            Structure {
                name: format!("C{c}"),
                elements,
            }
        })
        .collect();
    let lib = Library {
        name: "T".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures,
    };
    library_bytes(&lib).unwrap()
}

fn gds_rect(layer: u16, x: i64, y: i64, w: i64, h: i64) -> GdsElement {
    GdsElement::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![
            Point::new(x, y),
            Point::new(x + w, y),
            Point::new(x + w, y + h),
            Point::new(x, y + h),
        ],
        properties: vec![],
    })
}

fn file_of(kind: Kind) -> Vec<u8> {
    match kind {
        Kind::Strict => oasis_bytes(cell_specs(), NameMode::ExplicitNumbers, true),
        Kind::NonStrict => oasis_bytes(cell_specs(), NameMode::Inline, false),
        Kind::NonStrictNumbered => oasis_bytes(cell_specs(), NameMode::ExplicitNumbers, false),
        Kind::Gds => gds_bytes(),
    }
}

fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn tiling_opts(threads: usize) -> IndexOptions {
    IndexOptions {
        threads,
        tile_threshold_shapes: 12,
        leaf_target_shapes: 4,
        ..IndexOptions::default()
    }
}

// ---------------------------------------------------------------------------------------
// A recording observer.
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Seen {
    name: CellName,
    range: std::ops::Range<u64>,
    own_bbox: Option<Rect>,
    shape_records: u64,
    layers: Vec<LayerKey>,
    instances: Vec<InstanceRaw>,
    truncated: bool,
}

#[derive(Default)]
struct Recorder {
    cells: Mutex<Vec<Seen>>,
    names: Mutex<Vec<Vec<(String, u64)>>>,
    waiting: Mutex<Vec<bool>>,
}

impl Recorder {
    fn calls(&self) -> usize {
        self.cells.lock().unwrap().len()
            + self.names.lock().unwrap().len()
            + self.waiting.lock().unwrap().len()
    }
}

impl BuildObserver for Recorder {
    fn waiting_for_lock(&self, waiting: bool) {
        self.waiting.lock().unwrap().push(waiting);
    }

    fn cell(&self, c: &ScannedCell<'_>) {
        self.cells.lock().unwrap().push(Seen {
            name: c.name.clone(),
            range: c.source_range.clone(),
            own_bbox: c.own_bbox,
            shape_records: c.shape_records,
            layers: c.layers.to_vec(),
            instances: c.instances.to_vec(),
            truncated: c.instances_truncated,
        });
    }

    fn names(&self, cells: &[(String, u64)]) {
        self.names.lock().unwrap().push(cells.to_vec());
    }
}

// ---------------------------------------------------------------------------------------
// What the observer sees.
// ---------------------------------------------------------------------------------------

#[test]
fn observer_sees_every_cell_once() {
    for kind in KINDS {
        for threads in [1, 8] {
            let dir = scratch();
            let src = write_source(dir.path(), "a.bin", &file_of(kind));
            let rec = Recorder::default();
            let out = dir.path().join("a.idx");
            let (idx, report) =
                open_or_build_observed(&src, Some(&out), &tiling_opts(threads), &mut |_| {}, &rec)
                    .unwrap();
            let label = format!("{kind:?} at {threads} threads");
            assert!(report.built, "{label}");
            let names = rec.names.lock().unwrap();
            assert_eq!(names.len(), 1, "{label}: names is told once");
            let table: HashMap<u64, String> =
                names[0].iter().map(|(n, k)| (*k, n.clone())).collect();
            let name_of = |n: &CellName| match n {
                CellName::Name(s) => s.clone(),
                CellName::Number(k) => table
                    .get(k)
                    .unwrap_or_else(|| panic!("{label}: no name for number {k}"))
                    .clone(),
            };
            let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
            for c in rec.cells.lock().unwrap().iter() {
                let name = name_of(&c.name);
                assert!(
                    seen.insert(name.clone(), c.clone()).is_none(),
                    "{label}: {name} twice"
                );
            }
            let mut defined = 0;
            for id in idx.cells() {
                let cell = idx.cell(id).unwrap();
                if cell.ghost {
                    continue;
                }
                defined += 1;
                let s = seen
                    .get(cell.name)
                    .unwrap_or_else(|| panic!("{label}: {} was not observed", cell.name));
                assert_eq!(
                    s.shape_records, cell.shape_records,
                    "{label}: {}",
                    cell.name
                );
                assert_eq!(s.instances.len() as u64, cell.instance_count, "{label}");
                assert!(!s.truncated, "{label}");
                assert!(s.own_bbox.is_some(), "{label}: {}", cell.name);
                assert!(!s.layers.is_empty(), "{label}");
                assert!(s.layers.windows(2).all(|w| w[0] < w[1]), "{label}");
                if !matches!(kind, Kind::NonStrict | Kind::NonStrictNumbered) {
                    assert_eq!(s.range, cell.source_range, "{label}: {}", cell.name);
                }
            }
            assert_eq!(seen.len(), defined, "{label}");
        }
    }
}

#[test]
fn observer_does_not_change_index() {
    fn sections(path: &Path) -> BTreeMap<u32, Vec<u8>> {
        let bytes = fs::read(path).unwrap();
        let (h, _) = Header::read_from_prefix(&bytes).unwrap();
        let at = h.section_table_offset.get() as usize;
        let n = h.section_count.get() as usize;
        let table = &bytes[at..at + n * std::mem::size_of::<SectionEntry>()];
        <[SectionEntry]>::ref_from_bytes(table)
            .unwrap()
            .iter()
            .filter(|e| e.kind.get() != section::META)
            .map(|e| {
                let (o, l) = (e.offset.get() as usize, e.len.get() as usize);
                (e.kind.get(), bytes[o..o + l].to_vec())
            })
            .collect()
    }
    for kind in KINDS {
        for threads in [1, 8] {
            let dir = scratch();
            let src = write_source(dir.path(), "a.bin", &file_of(kind));
            let (plain, watched) = (dir.path().join("plain.idx"), dir.path().join("watched.idx"));
            open_or_build(&src, Some(&plain), &tiling_opts(threads), &mut |_| {}).unwrap();
            let rec = Recorder::default();
            open_or_build_observed(
                &src,
                Some(&watched),
                &tiling_opts(threads),
                &mut |_| {},
                &rec,
            )
            .unwrap();
            assert!(!rec.cells.lock().unwrap().is_empty());
            let (a, b) = (sections(&plain), sections(&watched));
            assert_eq!(a.len(), b.len());
            for (k, bytes) in &a {
                assert!(
                    bytes == &b[k],
                    "{kind:?} at {threads} threads: section {k} differs"
                );
            }
        }
    }
}

#[test]
fn instances_are_capped_per_cell() {
    let many: Vec<Element> = (0..(OBSERVED_INSTANCES as i64 + 904))
        .map(|k| oasis_place("LEAF", Point::new(k * 10, 0), None))
        .collect();
    let offsets = |n: usize| Repetition::Explicit {
        offsets: (0..n).map(|k| Point::new(k as i64 * 10, 0)).collect(),
    };
    let big = OBSERVED_OFFSETS / 2 + 1_000;
    let specs = vec![
        ("LEAF".to_string(), vec![oasis_rect(1, 0, 0, 5, 5)]),
        ("MANY".to_string(), many),
        (
            "REPS".to_string(),
            vec![
                oasis_place("LEAF", Point::new(0, 0), Some(offsets(big))),
                oasis_place("LEAF", Point::new(0, 100), Some(offsets(big))),
                oasis_place("LEAF", Point::new(0, 200), None),
            ],
        ),
        (
            "FEW".to_string(),
            vec![oasis_place("LEAF", Point::new(0, 0), None)],
        ),
    ];
    for names in [NameMode::ExplicitNumbers, NameMode::Inline] {
        let dir = scratch();
        let src = write_source(
            dir.path(),
            "c.oas",
            &oasis_bytes(specs.clone(), names, false),
        );
        let rec = Recorder::default();
        open_or_build_observed(&src, None, &IndexOptions::default(), &mut |_| {}, &rec).unwrap();
        let table: HashMap<u64, String> = rec.names.lock().unwrap()[0]
            .iter()
            .map(|(n, k)| (*k, n.clone()))
            .collect();
        let by_name: HashMap<String, Seen> = rec
            .cells
            .lock()
            .unwrap()
            .iter()
            .map(|c| {
                let n = match &c.name {
                    CellName::Name(s) => s.clone(),
                    CellName::Number(k) => table[k].clone(),
                };
                (n, c.clone())
            })
            .collect();
        let many = &by_name["MANY"];
        assert_eq!(many.instances.len(), OBSERVED_INSTANCES);
        assert!(many.truncated);
        // The first ones, in file order.
        assert_eq!(many.instances[0].placement.at, Point::new(0, 0));
        assert_eq!(many.instances[10].placement.at, Point::new(100, 0));
        // Two repetitions of 33,768 offsets fit 65,536 once; the second would pass it.
        let reps = &by_name["REPS"];
        assert_eq!(
            reps.instances.len(),
            1,
            "the second repetition passes the offset cap"
        );
        assert!(reps.truncated);
        for small in ["LEAF", "FEW"] {
            assert!(!by_name[small].truncated, "{small}");
        }
        assert_eq!(by_name["FEW"].instances.len(), 1);
    }
}

#[test]
fn fresh_index_calls_no_observer() {
    let dir = scratch();
    let src = write_source(dir.path(), "a.bin", &file_of(Kind::Strict));
    let opts = tiling_opts(2);
    open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    let rec = Recorder::default();
    let (_, report) =
        open_or_build_observed(&src, None, &opts, &mut |_| panic!("no build"), &rec).unwrap();
    assert!(!report.built);
    assert_eq!(report.source_scans, 0);
    assert_eq!(rec.calls(), 0);
}

// ---------------------------------------------------------------------------------------
// The preview fills from the build.
// ---------------------------------------------------------------------------------------

/// Forwards to a skeleton and looks at what it holds before the names arrive.
struct Spy<'a> {
    skeleton: &'a Skeleton,
    hashed_before_names: Mutex<Option<bool>>,
}

impl BuildObserver for Spy<'_> {
    fn cell(&self, cell: &ScannedCell<'_>) {
        self.skeleton.cell(cell);
    }

    fn names(&self, cells: &[(String, u64)]) {
        let snap = self.skeleton.snapshot();
        let numbered = (0..snap.cell_count() as u32)
            .filter_map(|i| snap.cell(rectilis_index::model::CellId(i)))
            .any(|c| c.name.starts_with('#'));
        *self.hashed_before_names.lock().unwrap() = Some(numbered);
        self.skeleton.names(cells);
    }
}

#[test]
fn non_strict_preview_fills_from_the_build() {
    for (label, names) in [
        ("numbered", NameMode::ExplicitNumbers),
        ("inline", NameMode::Inline),
    ] {
        let dir = scratch();
        // A chain of 40 cells, each placing the one before it (the walk of the file in
        // `cell_specs` is exponential), and a top over it.
        let mut specs: Vec<(String, Vec<Element>)> = (0..40i64)
            .map(|c| {
                let mut elements = vec![oasis_rect(1 + (c as u64 % 3), c, 0, 10 + c as u64, 20)];
                if c > 0 {
                    elements.push(oasis_place(&format!("C{}", c - 1), Point::new(50, 0), None));
                }
                (format!("C{c}"), elements)
            })
            .collect();
        specs.push((
            "TOP".to_string(),
            vec![oasis_place("C39", Point::new(0, 0), None)],
        ));
        let src = write_source(dir.path(), "n.oas", &oasis_bytes(specs, names, false));
        let skeleton = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
        assert_eq!(skeleton.kind(), SkeletonKind::Sequential);
        assert_eq!(
            skeleton.snapshot().cell_count(),
            0,
            "{label}: nothing before the build"
        );
        let spy = Spy {
            skeleton: &skeleton,
            hashed_before_names: Mutex::new(None),
        };
        let (idx, report) =
            open_or_build_observed(&src, None, &tiling_opts(4), &mut |_| {}, &spy).unwrap();
        assert_eq!(report.source_scans, 1, "{label}");
        let counts = skeleton.read_counts();
        assert_eq!(counts.non_strict_cell_reads, 0, "{label}");
        assert_eq!(counts.sequential_scans, 0, "{label}");
        assert_eq!(counts.cells_read, 0, "{label}");
        if label == "numbered" {
            assert_eq!(
                *spy.hashed_before_names.lock().unwrap(),
                Some(true),
                "numbered cells show as #n until names arrives"
            );
        }
        let snap = skeleton.snapshot();
        assert!(
            (0..snap.cell_count() as u32)
                .filter_map(|i| snap.cell(rectilis_index::model::CellId(i)))
                .all(|c| !c.name.starts_with('#')),
            "{label}: every number has a name"
        );
        // Every cell the file defines is there, decoded, with the index's box.
        for id in idx.cells() {
            let want = idx.cell(id).unwrap();
            let got = snap
                .cell_by_name(want.name)
                .and_then(|c| snap.cell(c))
                .unwrap_or_else(|| panic!("{label}: {} is missing", want.name));
            assert!(got.decoded && !got.ghost, "{label}: {}", want.name);
            assert_eq!(got.bbox, want.bbox, "{label}: box of {}", want.name);
        }
        let top = snap.cell_by_name("TOP").unwrap();
        assert_eq!(snap.top_cells().first(), Some(&top), "{label}");
        // The preview can be drawn.
        let mut boxes = 0;
        skeleton
            .query(
                &Query::flat(top),
                &QueryOptions {
                    max_depth: u32::MAX,
                    ..QueryOptions::default()
                },
                None,
                &mut |e: QueryEvent| {
                    if matches!(e, QueryEvent::CellBoxes(_)) {
                        boxes += 1;
                    }
                    Control::Continue
                },
            )
            .unwrap();
        assert!(boxes > 0, "{label}: the preview draws the cell");
    }
}

#[test]
fn strict_and_gds_skeletons_are_not_changed_by_a_build() {
    for kind in [Kind::Strict, Kind::Gds] {
        let dir = scratch();
        let src = write_source(dir.path(), "s.bin", &file_of(kind));
        let skeleton = Skeleton::open(&src, &SkeletonOptions::default()).unwrap();
        let before = skeleton.snapshot();
        open_or_build_observed(&src, None, &tiling_opts(2), &mut |_| {}, &skeleton).unwrap();
        // What a build tells a strict or GDSII skeleton is progressive geometry only (the tiles
        // it has written, the coverage of its big cells: see `tests/progressive.rs`): the cells,
        // their boxes and what is decoded are the skeleton's own business.
        let after = skeleton.snapshot();
        assert_eq!(after.cell_count(), before.cell_count(), "{kind:?}");
        assert_eq!(after.decoded(), before.decoded(), "{kind:?}");
        for i in 0..before.cell_count() as u32 {
            let id = rectilis_index::model::CellId(i);
            assert_eq!(after.cell(id), before.cell(id), "{kind:?}: cell {i}");
        }
        let counts = skeleton.read_counts();
        assert_eq!(counts.sequential_scans, 0, "{kind:?}");
        assert_eq!(counts.non_strict_cell_reads, 0, "{kind:?}");
    }
}

// ---------------------------------------------------------------------------------------
// Cancelling.
// ---------------------------------------------------------------------------------------

/// Files in `dir` that a cancelled build must not leave: its temporary index, its work
/// directory, and an index.
fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp.") || n.ends_with(".work") || n.ends_with(".rctidx"))
        .collect()
}

fn phase_code(p: Phase) -> u8 {
    match p {
        Phase::Probe => 1,
        Phase::Scan => 2,
        Phase::Hierarchy => 3,
        Phase::Instances => 4,
        Phase::Tiles => 5,
        Phase::Publish => 6,
    }
}

#[test]
fn cancel_leaves_no_temp_files() {
    for kind in KINDS {
        for phase in [Phase::Scan, Phase::Instances, Phase::Tiles] {
            let dir = scratch();
            let src = write_source(dir.path(), "a.bin", &file_of(kind));
            let flag = CancelFlag::new();
            let opts = IndexOptions {
                cancel: Some(flag.clone()),
                ..tiling_opts(4)
            };
            let mut seen = false;
            let result = open_or_build(&src, None, &opts, &mut |p: Progress| {
                if p.phase == phase && !seen {
                    seen = true;
                    flag.cancel();
                }
            });
            assert!(seen, "{kind:?} {phase:?}: the phase was reached");
            assert!(
                matches!(result, Err(IndexError::Cancelled)),
                "{kind:?} {phase:?}: {:?}",
                result.map(|_| ())
            );
            assert_eq!(
                leftovers(dir.path()),
                Vec::<String>::new(),
                "{kind:?} {phase:?}"
            );
            // The lock was released, and a build without the flag goes through.
            open_or_build(&src, None, &tiling_opts(2), &mut |_| {}).unwrap();
        }
    }
}

/// A strict file with one cell of a great many shapes, `bytes` long.
fn huge_cell_file(dir: &Path, bytes: u64) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("deep_hierarchy case");
    let seed = write_source(dir, "seed.gds", &library_bytes(&case.library).unwrap());
    let out = dir.join("huge.oas");
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Flat,
            seed: 3,
            fill: false,
        },
    )
    .unwrap();
    out
}

#[test]
fn cancel_inside_one_huge_cell_is_quick() {
    let dir = timed_scratch();
    let src = huge_cell_file(dir.path(), 64 << 20);
    for phase in [Phase::Scan, Phase::Tiles] {
        let flag = CancelFlag::new();
        let opts = IndexOptions {
            cancel: Some(flag.clone()),
            threads: 4,
            ..IndexOptions::default()
        };
        let reached = AtomicU8::new(0);
        let cancelled_at: Mutex<Option<Instant>> = Mutex::new(None);
        let (result, ended) = std::thread::scope(|s| {
            s.spawn(|| {
                // Let the phase get going, then cancel from outside the build.
                while reached.load(Ordering::Acquire) != phase_code(phase) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(60));
                *cancelled_at.lock().unwrap() = Some(Instant::now());
                flag.cancel();
            });
            let result = open_or_build(&src, None, &opts, &mut |p: Progress| {
                reached.store(phase_code(p.phase), Ordering::Release);
            });
            (result.map(|_| ()), Instant::now())
        });
        if !matches!(result, Err(IndexError::Cancelled)) {
            // The watcher is still waiting if the phase never came; let it go.
            reached.store(phase_code(phase), Ordering::Release);
        }
        assert!(
            matches!(result, Err(IndexError::Cancelled)),
            "{phase:?}: {result:?}"
        );
        let at = cancelled_at.lock().unwrap().expect("cancelled");
        let took = ended.duration_since(at);
        assert!(
            took < Duration::from_millis(500),
            "{phase:?}: took {took:?}"
        );
        assert_eq!(leftovers(dir.path()), Vec::<String>::new(), "{phase:?}");
    }
}

#[test]
fn cancel_during_publish_is_quick() {
    let dir = timed_scratch();
    let src = write_source(dir.path(), "a.bin", &file_of(Kind::Strict));
    let flag = CancelFlag::new();
    let opts = IndexOptions {
        cancel: Some(flag.clone()),
        ..tiling_opts(4)
    };
    let mut at = None;
    let result = open_or_build(&src, None, &opts, &mut |p: Progress| {
        if p.phase == Phase::Publish && p.done == 0 {
            at = Some(Instant::now());
            flag.cancel();
        }
    });
    let ended = Instant::now();
    assert!(
        matches!(result, Err(IndexError::Cancelled)),
        "{:?}",
        result.map(|_| ())
    );
    assert!(ended.duration_since(at.expect("publish started")) < Duration::from_millis(500));
    assert_eq!(leftovers(dir.path()), Vec::<String>::new());
}

#[test]
fn cancel_while_waiting_for_lock() {
    let dir = timed_scratch();
    let src = write_source(dir.path(), "a.bin", &file_of(Kind::Strict));
    let index = dir.path().join("a.idx");
    let holder = IndexLock::acquire(&index, || {}).unwrap();
    let flag = CancelFlag::new();
    let opts = IndexOptions {
        cancel: Some(flag.clone()),
        ..tiling_opts(2)
    };
    let rec = Arc::new(Recorder::default());
    let (result, took) = std::thread::scope(|s| {
        let build = s.spawn(|| {
            open_or_build_observed(&src, Some(&index), &opts, &mut |_| {}, &*rec).map(|_| ())
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while rec
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
        {
            assert!(
                Instant::now() < deadline,
                "the build never reported waiting"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let at = Instant::now();
        flag.cancel();
        let result = build.join().unwrap();
        (result, at.elapsed())
    });
    assert!(matches!(result, Err(IndexError::Cancelled)), "{result:?}");
    assert!(took < Duration::from_millis(300), "took {took:?}");
    assert_eq!(
        *rec.waiting.lock().unwrap(),
        vec![true, false],
        "a wait that ends by cancel is reported as over"
    );
    assert!(!index.exists(), "no index was built");
    drop(holder);
    // Once the holder lets go, a build goes through and is not reported as waiting.
    let later = Recorder::default();
    open_or_build_observed(&src, Some(&index), &tiling_opts(2), &mut |_| {}, &later).unwrap();
    assert!(later.waiting.lock().unwrap().is_empty());
}

#[test]
fn a_wait_that_ends_is_reported_both_ways() {
    let dir = scratch();
    let src = write_source(dir.path(), "a.bin", &file_of(Kind::Strict));
    let index = dir.path().join("a.idx");
    let holder = IndexLock::acquire(&index, || {}).unwrap();
    let rec = Recorder::default();
    let report = std::thread::scope(|s| {
        let build = s.spawn(|| {
            open_or_build_observed(&src, Some(&index), &tiling_opts(2), &mut |_| {}, &rec)
                .map(|(_, r)| r)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while rec.waiting.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the build never reported waiting"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(holder);
        build.join().unwrap().unwrap()
    });
    assert_eq!(*rec.waiting.lock().unwrap(), vec![true, false]);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("waited for another process"))
    );
}

/// The longest a cancel takes to end a build of the 1 GB single-cell fixture, which is the
/// longest gap between looks at the flag: the cancel is made at several points of the scan and of
/// tiling. Needs `RECTILIS_FIXTURES_DIR`; run with `--ignored --nocapture`.
#[test]
#[ignore = "needs the 1 GB fixture and takes minutes"]
fn cancel_latency_on_flat_1g() {
    let Some(dir) = std::env::var_os("RECTILIS_FIXTURES_DIR") else {
        println!("skipped: no RECTILIS_FIXTURES_DIR");
        return;
    };
    let src = PathBuf::from(dir).join("large-m3/flat-1g.oas");
    if !src.exists() {
        println!("skipped: {} is missing", src.display());
        return;
    }
    let work = scratch();
    let mut worst = Duration::ZERO;
    for (phase, after_ms) in [
        (Phase::Scan, 200u64),
        (Phase::Scan, 3_000),
        (Phase::Scan, 20_000),
        (Phase::Tiles, 200),
        (Phase::Tiles, 3_000),
        (Phase::Tiles, 40_000),
    ] {
        let flag = CancelFlag::new();
        let opts = IndexOptions {
            cancel: Some(flag.clone()),
            ..IndexOptions::default()
        };
        let index = work.path().join("flat.rctidx");
        let reached = AtomicU8::new(0);
        let cancelled_at: Mutex<Option<Instant>> = Mutex::new(None);
        let (result, ended) = std::thread::scope(|s| {
            s.spawn(|| {
                while reached.load(Ordering::Acquire) != phase_code(phase) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(after_ms));
                *cancelled_at.lock().unwrap() = Some(Instant::now());
                flag.cancel();
            });
            let result = open_or_build(&src, Some(&index), &opts, &mut |p: Progress| {
                reached.store(phase_code(p.phase), Ordering::Release);
            });
            let ended = Instant::now();
            // Release the watcher if the build ended before its time.
            reached.store(phase_code(phase), Ordering::Release);
            (result.map(|_| ()), ended)
        });
        let at = cancelled_at.lock().unwrap().expect("cancel was made");
        let took = ended.saturating_duration_since(at);
        println!("{phase:?} +{after_ms} ms: {result:?} after {took:?}");
        assert!(
            matches!(result, Err(IndexError::Cancelled)),
            "{phase:?}: {result:?}"
        );
        worst = worst.max(took);
        assert_eq!(leftovers(work.path()), Vec::<String>::new());
    }
    println!("longest cancel: {worst:?}");
    assert!(worst < Duration::from_secs(1), "{worst:?}");
}

/// A strict file of one top that places a small cell `instances` times: very many instances and
/// `tiled_shapes` shapes.
fn instance_heavy_file(dir: &Path, instances: usize, tiled_shapes: u64) -> PathBuf {
    let mut top: Vec<Element> = (0..instances)
        .map(|k| {
            oasis_place(
                "LEAF",
                Point::new((k % 1000) as i64 * 10, (k / 1000) as i64 * 10),
                None,
            )
        })
        .collect();
    for k in 0..tiled_shapes {
        top.push(oasis_rect(1, (k % 1000) as i64, (k / 1000) as i64, 1, 1));
    }
    let specs = vec![
        ("LEAF".to_string(), vec![oasis_rect(1, 0, 0, 5, 5)]),
        ("TOP".to_string(), top),
    ];
    write_source(
        dir,
        "heavy.oas",
        &oasis_bytes(specs, NameMode::ExplicitNumbers, true),
    )
}

/// Cancelling in the Hierarchy phase and while a tiled cell with few shapes and very many
/// instances is read back for tiling ends the build at once and leaves nothing.
#[test]
fn cancel_in_hierarchy_and_in_a_read_back_is_quick() {
    let dir = timed_scratch();
    let src = instance_heavy_file(dir.path(), 7_000_000, 70_000);
    for phase in [Phase::Hierarchy, Phase::Tiles] {
        let flag = CancelFlag::new();
        let opts = IndexOptions {
            cancel: Some(flag.clone()),
            tile_threshold_shapes: 65_536,
            threads: 4,
            ..IndexOptions::default()
        };
        let reached = AtomicU8::new(0);
        let cancelled_at: Mutex<Option<Instant>> = Mutex::new(None);
        let (result, ended) = std::thread::scope(|s| {
            s.spawn(|| {
                while reached.load(Ordering::Acquire) != phase_code(phase) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                // Hierarchy resolves the instances of a 7 million instance cell; give it a
                // moment to be inside.
                std::thread::sleep(Duration::from_millis(30));
                *cancelled_at.lock().unwrap() = Some(Instant::now());
                flag.cancel();
            });
            let result = open_or_build(&src, None, &opts, &mut |p: Progress| {
                reached.store(phase_code(p.phase), Ordering::Release);
            });
            let ended = Instant::now();
            reached.store(phase_code(phase), Ordering::Release);
            (result.map(|_| ()), ended)
        });
        let at = cancelled_at.lock().unwrap().expect("cancelled");
        let took = ended.saturating_duration_since(at);
        println!("{phase:?}: {result:?} after {took:?}");
        assert!(
            matches!(result, Err(IndexError::Cancelled)),
            "{phase:?}: {result:?}"
        );
        assert!(
            took < Duration::from_millis(250),
            "{phase:?}: took {took:?}"
        );
        assert_eq!(leftovers(dir.path()), Vec::<String>::new(), "{phase:?}");
    }
}
