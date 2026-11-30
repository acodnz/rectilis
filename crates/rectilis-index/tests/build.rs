// SPDX-License-Identifier: MIT OR Apache-2.0
//! The build pipeline against real files: every fixture indexes and agrees with the flattener,
//! hierarchy defects are named, big and repeated inputs stay within their budgets, and the output
//! does not depend on the number of threads.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use rectilis_fixtures::{
    Exactness, cases, library_bytes, oasis_cases, oasis_raw_cases, random_library, random_top,
};
use rectilis_gds::{
    Boundary, Element as GdsElement, FlattenOptions, Library, Sref, Strans, Structure,
    Text as GdsText, flatten, top_structures,
};
use rectilis_geom::{Point, Rect};
use rectilis_index::blocks::MAX_REP_OFFSETS;
use rectilis_index::build::{BuildReason, IndexOptions, IndexReport, Phase, Progress};
use rectilis_index::format::{Header, SectionEntry, section};
use rectilis_index::model::{CellId, Control, Instance, LayerKey, Placement, Rep};
use rectilis_index::query::{Query, QueryEvent, QueryOptions};
use rectilis_index::rtree::LEAF;
use rectilis_index::source::{Source, SourceEvent};
use rectilis_index::tiles::{TileEntry, decode_tile};
use rectilis_index::{Index, IndexError, build_index, open_or_build};
use rectilis_oasis::{
    Cell, ConvertOptions, Element, NameMode, NameRef, OasisLibrary, OasisStreamWriter, Polygon,
    ReadOptions, Rectangle, Repetition, StreamWriteOptions, Text as OasisText, Validation,
    WriteOptions, parse_oasis, to_gds_library, write_oasis,
};
use zerocopy::FromBytes;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

struct Built {
    dir: tempfile::TempDir,
    idx: Index,
    report: IndexReport,
}

fn build_bytes(bytes: &[u8], opts: &IndexOptions) -> Result<Built, IndexError> {
    let dir = scratch();
    let src = dir.path().join("layout.bin");
    fs::write(&src, bytes).unwrap();
    let (idx, report) = open_or_build(&src, None, opts, &mut |_| {})?;
    Ok(Built { dir, idx, report })
}

fn opts_tile_all(tile_all: bool) -> IndexOptions {
    IndexOptions {
        tile_all,
        ..IndexOptions::default()
    }
}

fn names(idx: &Index, ids: &[CellId]) -> Vec<String> {
    ids.iter()
        .map(|&id| idx.cell(id).unwrap().name.to_string())
        .collect()
}

// ---------------------------------------------------------------------------------------
// Comparison with the flattener.
// ---------------------------------------------------------------------------------------

fn orthogonal_below(lib: &Library, name: &str, seen: &mut HashSet<String>) -> bool {
    if !seen.insert(name.to_string()) {
        return true;
    }
    let Some(s) = lib.structures.iter().find(|s| s.name == name) else {
        return true;
    };
    let ortho = |st: &Strans| {
        Placement {
            at: Point::new(0, 0),
            mirror_x: st.reflect_x,
            angle_deg: st.angle_deg,
            magnification: st.mag,
        }
        .transform(Point::new(0, 0))
        .is_orthogonal()
    };
    s.elements.iter().all(|e| match e {
        GdsElement::Sref(r) => ortho(&r.strans) && orthogonal_below(lib, &r.sname, seen),
        GdsElement::Aref(a) => ortho(&a.strans) && orthogonal_below(lib, &a.sname, seen),
        _ => true,
    })
}

fn flat_bbox(lib: &Library, name: &str) -> Option<Option<Rect>> {
    let flat = flatten(lib, name, &FlattenOptions::default()).ok()?;
    let points = flat
        .shapes
        .values()
        .flatten()
        .flat_map(|p| p.points.iter().copied())
        .chain(flat.texts.iter().map(|t| t.origin));
    Some(Rect::bounding(points))
}

fn within(inner: &Rect, outer: &Rect, slack: i64) -> bool {
    outer.min.x - slack <= inner.min.x
        && outer.min.y - slack <= inner.min.y
        && inner.max.x <= outer.max.x + slack
        && inner.max.y <= outer.max.y + slack
}

fn close(a: &Rect, b: &Rect, slack: u64) -> bool {
    a.min.x.abs_diff(b.min.x) <= slack
        && a.min.y.abs_diff(b.min.y) <= slack
        && a.max.x.abs_diff(b.max.x) <= slack
        && a.max.y.abs_diff(b.max.y) <= slack
}

/// What the source says each layer holds, summed over cells.
type Counts = BTreeMap<(LayerKey, bool), (u64, u64)>;

fn event_counts(bytes: &[u8]) -> (usize, Counts) {
    let source = Source::open(bytes, &ReadOptions::default()).unwrap();
    let mut cells = 0;
    let mut counts = Counts::new();
    source
        .scan(&mut |e| {
            match e {
                SourceEvent::CellStart { .. } => cells += 1,
                SourceEvent::Shape(s) => {
                    let c = counts.entry((s.key, false)).or_default();
                    c.0 += 1;
                    c.1 += s.rep.as_ref().map_or(1, Rep::count);
                }
                SourceEvent::Text(t) => {
                    let c = counts.entry((t.key, true)).or_default();
                    c.0 += 1;
                    c.1 += t.rep.as_ref().map_or(1, Rep::count);
                }
                _ => {}
            }
            Ok(())
        })
        .unwrap();
    (cells, counts)
}

/// Everything the brief asks of a built index of `bytes`, whose flattening is `lib`.
fn check_index(label: &str, bytes: &[u8], lib: &Library, exactness: Exactness) {
    let (event_cells, expected_counts) = event_counts(bytes);
    let mut previous: Option<Vec<String>> = None;
    for tile_all in [false, true] {
        let b = build_bytes(bytes, &opts_tile_all(tile_all))
            .unwrap_or_else(|e| panic!("{label} tile_all={tile_all}: {e}"));
        let idx = &b.idx;
        let defined: Vec<CellId> = idx
            .cells()
            .filter(|&id| !idx.cell(id).unwrap().ghost)
            .collect();
        assert_eq!(defined.len(), event_cells, "{label}: defined cells");
        assert_eq!(b.report.cells, idx.cell_count(), "{label}");
        assert_eq!(
            names(idx, &idx.top_cells()),
            top_structures(lib),
            "{label}: tops"
        );

        let mut counts = Counts::new();
        let mut summary = Vec::new();
        for &id in &defined {
            let cell = idx.cell(id).unwrap();
            for lc in idx.layer_counts(id).unwrap() {
                let c = counts.entry((lc.key, lc.text)).or_default();
                c.0 += lc.records;
                c.1 += lc.expanded;
            }
            // The flattener's box over the cell.
            if let Some(flat) = flat_bbox(lib, cell.name) {
                let mut seen = HashSet::new();
                let ortho = orthogonal_below(lib, cell.name, &mut seen);
                match (cell.bbox, flat) {
                    (None, None) => {}
                    (Some(got), Some(want)) if ortho => {
                        let slack = if exactness == Exactness::Exact { 0 } else { 2 };
                        assert!(
                            close(&got, &want, slack),
                            "{label} {}: {got:?} vs {want:?}",
                            cell.name
                        );
                    }
                    (Some(got), Some(want)) => assert!(
                        within(&want, &got, 2),
                        "{label} {}: {got:?} does not contain {want:?}",
                        cell.name
                    ),
                    (got, want) => panic!("{label} {}: {got:?} vs {want:?}", cell.name),
                }
            }
            summary.push(format!(
                "{}|{:?}|{}|{}|{}|{}",
                cell.name,
                cell.bbox,
                cell.shape_records,
                cell.text_records,
                cell.instance_count,
                cell.depth_below
            ));
            // The instances read back are the ones counted.
            let mut n = 0u64;
            idx.instances(id, &mut |_| {
                n += 1;
                Control::Continue
            })
            .unwrap();
            assert_eq!(n, cell.instance_count, "{label} {}", cell.name);
            if tile_all {
                assert!(cell.tiled, "{label} {}", cell.name);
                check_tiles(label, idx, id);
            }
        }
        assert_eq!(counts, expected_counts, "{label}: layer counts");
        if let Some(p) = &previous {
            assert_eq!(p, &summary, "{label}: tiled and untiled disagree");
        }
        previous = Some(summary);
        // The size rule for a small source.
        assert!(
            b.report.index_bytes <= b.report.source_bytes + (64 << 10),
            "{label}: index {} for source {}",
            b.report.index_bytes,
            b.report.source_bytes
        );
    }
}

/// Every tile of a cell decodes, and together they hold the cell's shapes and texts.
fn check_tiles(label: &str, idx: &Index, id: CellId) {
    let cell = idx.cell(id).unwrap();
    let strings = |s: u32| idx.string(s).map(str::to_string);
    let (mut shapes, mut texts) = (0u64, 0u64);
    let mut summed = 0u64;
    for t in idx.tiles(id).unwrap() {
        let data = idx.tile_data(t).unwrap();
        let (mut s, mut x) = (0u32, 0u32);
        decode_tile(data, t.raw_len.get(), t.crc32.get(), &strings, &mut |e| {
            match e {
                TileEntry::Shape(_) => s += 1,
                TileEntry::Text(_) => x += 1,
            }
            Control::Continue
        })
        .unwrap();
        assert_eq!((s, x), (t.shape_count.get(), t.text_count.get()), "{label}");
        shapes += u64::from(s);
        texts += u64::from(x);
        summed += idx
            .tile_summaries(t)
            .unwrap()
            .iter()
            .map(|r| r.count.get())
            .sum::<u64>();
    }
    assert_eq!(shapes, cell.shape_records, "{label} {}", cell.name);
    assert_eq!(texts, cell.text_records, "{label} {}", cell.name);
    let expanded: u64 = idx
        .layer_counts(id)
        .unwrap()
        .iter()
        .filter(|l| !l.text)
        .map(|l| l.expanded)
        .sum();
    assert_eq!(summed, expanded, "{label} {}: tile summaries", cell.name);
}

fn write_options(names: NameMode, strict: bool, cblocks: bool) -> WriteOptions {
    WriteOptions {
        names,
        strict,
        cblocks,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    }
}

#[test]
fn every_fixture_indexes() {
    for case in cases() {
        if case.name == "duplicate_structure_names" {
            continue;
        }
        let bytes = library_bytes(&case.library).unwrap();
        check_index(case.name, &bytes, &case.library, case.exactness);
    }
    for seed in 0..20 {
        let lib = random_library(seed);
        let _ = random_top(&lib);
        let bytes = library_bytes(&lib).unwrap();
        check_index(&format!("random_{seed}"), &bytes, &lib, Exactness::Exact);
    }
    let mut checked = 0;
    for case in oasis_cases() {
        for names in [
            NameMode::Inline,
            NameMode::ImplicitNumbers,
            NameMode::ExplicitNumbers,
        ] {
            for strict in [false, true] {
                for cblocks in [false, true] {
                    let mut bytes = Vec::new();
                    if write_oasis(
                        &case.library,
                        &write_options(names, strict, cblocks),
                        &mut bytes,
                    )
                    .is_err()
                    {
                        continue;
                    }
                    let parsed = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
                    let lib = to_gds_library(&parsed, &ConvertOptions::default()).unwrap();
                    let label =
                        format!("{} {names:?} strict={strict} cblocks={cblocks}", case.name);
                    check_index(&label, &bytes, &lib, case.exactness);
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 100, "only {checked} combinations ran");
    for case in oasis_raw_cases() {
        let parsed = parse_oasis(&case.bytes, &ReadOptions::default()).unwrap();
        let lib = to_gds_library(&parsed, &ConvertOptions::default()).unwrap();
        check_index(case.name, &case.bytes, &lib, case.exactness);
    }
}

// ---------------------------------------------------------------------------------------
// Hierarchy defects.
// ---------------------------------------------------------------------------------------

fn gds_rect(layer: u16, x0: i64, y0: i64, x1: i64, y1: i64) -> GdsElement {
    GdsElement::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ],
        properties: vec![],
    })
}

fn gds_sref(name: &str, x: i64, y: i64) -> GdsElement {
    GdsElement::Sref(Sref {
        sname: name.into(),
        strans: Strans::default(),
        origin: Point::new(x, y),
        properties: vec![],
    })
}

fn gds_lib(structures: Vec<(&str, Vec<GdsElement>)>) -> Library {
    Library {
        name: "T".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: structures
            .into_iter()
            .map(|(name, elements)| Structure {
                name: name.into(),
                elements,
            })
            .collect(),
    }
}

#[test]
fn ghost_cell_is_reported_not_fatal() {
    let lib = gds_lib(vec![(
        "TOP",
        vec![gds_rect(1, 0, 0, 100, 100), gds_sref("MISSING", 5000, 5000)],
    )]);
    let b = build_bytes(&library_bytes(&lib).unwrap(), &IndexOptions::default()).unwrap();
    assert_eq!(b.report.ghost_cells, ["MISSING"]);
    assert_eq!(b.report.ghost_count, 1);
    let top = b.idx.cell_by_name("TOP").unwrap();
    let ghost = b.idx.cell_by_name("MISSING").unwrap();
    assert!(b.idx.cell(ghost).unwrap().ghost);
    assert_eq!(b.idx.cell(ghost).unwrap().bbox, None);
    let info = b.idx.cell(top).unwrap();
    assert_eq!(
        info.bbox,
        Some(Rect {
            min: Point::new(0, 0),
            max: Point::new(100, 100)
        })
    );
    assert_eq!(info.instance_count, 1);
    assert_eq!(b.idx.top_cells(), vec![top]);
    let mut seen = Vec::new();
    b.idx
        .instances(top, &mut |i| {
            seen.push(i.child);
            Control::Continue
        })
        .unwrap();
    assert_eq!(seen, vec![ghost]);
}

#[test]
fn duplicate_cell_is_error() {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "duplicate_structure_names")
        .unwrap();
    let bytes = library_bytes(&case.library).unwrap();
    match build_bytes(&bytes, &IndexOptions::default()) {
        Err(IndexError::DuplicateCell(name)) => assert_eq!(name, "DUP"),
        other => panic!("{:?}", other.map(|b| b.report)),
    }
}

#[test]
fn cycle_is_error() {
    for lib in [
        gds_lib(vec![
            ("A", vec![gds_rect(1, 0, 0, 10, 10), gds_sref("B", 0, 0)]),
            ("B", vec![gds_sref("A", 5, 5)]),
        ]),
        gds_lib(vec![("A", vec![gds_sref("A", 5, 5)])]),
        // A cell above a cycle is not itself on it.
        gds_lib(vec![
            ("TOP", vec![gds_sref("A", 0, 0)]),
            ("A", vec![gds_sref("B", 0, 0)]),
            ("B", vec![gds_sref("A", 5, 5)]),
        ]),
    ] {
        match build_bytes(&library_bytes(&lib).unwrap(), &IndexOptions::default()) {
            Err(IndexError::CycleDetected(name)) => {
                assert!(name == "A" || name == "B", "{name}");
            }
            other => panic!("{:?}", other.map(|b| b.report)),
        }
    }
}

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

fn oasis_rect(x: i64, y: i64, w: u64, h: u64, repetition: Option<Repetition>) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition,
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

fn oasis_bytes_of(lib: &OasisLibrary, strict: bool, cblocks: bool) -> Vec<u8> {
    let names = if strict {
        NameMode::ExplicitNumbers
    } else {
        NameMode::Inline
    };
    let mut bytes = Vec::new();
    write_oasis(lib, &write_options(names, strict, cblocks), &mut bytes).unwrap();
    bytes
}

#[test]
fn huge_repetition_bbox_overflow_is_error() {
    let grid = Repetition::Grid {
        cols: 1 << 40,
        rows: 1 << 40,
        col_step: Point::new(1 << 30, 0),
        row_step: Point::new(0, 1 << 30),
    };
    let lib = oasis_library(vec![oasis_cell(
        "TOP",
        vec![oasis_rect(0, 0, 10, 10, Some(grid))],
    )]);
    for strict in [false, true] {
        let bytes = oasis_bytes_of(&lib, strict, false);
        match build_bytes(&bytes, &IndexOptions::default()) {
            Err(IndexError::CoordinateOverflow { cell }) => assert_eq!(cell, "TOP"),
            other => panic!("strict={strict}: {:?}", other.map(|b| b.report)),
        }
    }
    // The same repetition on a placement overflows the parent.
    let lib = oasis_library(vec![
        oasis_cell(
            "TOP",
            vec![oasis_place(
                "SUB",
                Point::new(0, 0),
                Some(Repetition::Grid {
                    cols: 1 << 40,
                    rows: 1 << 40,
                    col_step: Point::new(1 << 30, 0),
                    row_step: Point::new(0, 1 << 30),
                }),
            )],
        ),
        oasis_cell("SUB", vec![oasis_rect(0, 0, 10, 10, None)]),
    ]);
    match build_bytes(&oasis_bytes_of(&lib, true, false), &IndexOptions::default()) {
        Err(IndexError::CoordinateOverflow { cell }) => assert_eq!(cell, "TOP"),
        other => panic!("{:?}", other.map(|b| b.report)),
    }
}

#[test]
fn ghosts_and_early_block_close() {
    // 197 plain placements, 2 of a cell the file never defines and 1 with a repetition of ten
    // million explicit offsets (about 80 MB raw), which the build writes as pieces.
    let offsets: Vec<Point> = (0..10_000_000i64).map(|i| Point::new(i << 20, 0)).collect();
    let mut elements = Vec::new();
    for i in 0..197i64 {
        elements.push(oasis_place("A", Point::new(i * 100, (i % 7) * 100), None));
    }
    elements.push(oasis_place("GHOST", Point::new(-500, 0), None));
    elements.push(oasis_place(
        "A",
        Point::new(0, -1000),
        Some(Repetition::Explicit { offsets }),
    ));
    elements.push(oasis_place("GHOST", Point::new(-900, 0), None));
    let lib = oasis_library(vec![
        oasis_cell("TOP", elements),
        oasis_cell("A", vec![oasis_rect(0, 0, 10, 10, None)]),
    ]);
    let bytes = oasis_bytes_of(&lib, false, false);
    drop(lib);
    let b = build_bytes(&bytes, &IndexOptions::default()).unwrap();
    assert_eq!(b.report.ghost_cells, ["GHOST"]);
    let idx = &b.idx;
    let top = idx.cell_by_name("TOP").unwrap();
    let ghost = idx.cell_by_name("GHOST").unwrap();
    assert_eq!(idx.cell(top).unwrap().instance_count, 200);

    // A depth-0 query decodes the ghost blocks once and reports both ghost placements; the ten
    // million explicit offsets are only counted.
    let mut boxed = 0u64;
    let stats = idx
        .query(
            &Query {
                depth: 0,
                ..Query::flat(top)
            },
            &QueryOptions::default(),
            &mut |e: QueryEvent| {
                if let QueryEvent::CellBoxes(v) = e {
                    boxed += v.iter().map(|b| b.count).sum::<u64>();
                }
                Control::Continue
            },
        )
        .unwrap();
    assert_eq!(stats.ghost_instances, 2);
    assert_eq!(boxed, 197 + 10_000_000);

    // The ten million offsets are written as pieces of `MAX_REP_OFFSETS`.
    let pieces = 10_000_000usize.div_ceil(MAX_REP_OFFSETS);

    // Decode block by block, as the index lays them out.
    let mut blocks: Vec<Vec<Instance>> = Vec::new();
    for k in 0.. {
        let mut block = Vec::new();
        match idx.instance_block(top, k, &mut |i| {
            block.push(i);
            Control::Continue
        }) {
            Ok(()) => blocks.push(block),
            Err(IndexError::Corrupt { .. }) => break,
            Err(e) => panic!("{e}"),
        }
    }
    let ghost_blocks = blocks
        .iter()
        .rev()
        .take_while(|b| b.iter().all(|i| i.child == ghost))
        .count();
    assert_eq!(ghost_blocks, 1);
    let leaves = blocks.len() - ghost_blocks;
    assert!(blocks[leaves..].iter().all(|b| b.len() == 2));
    let tree = idx.instance_tree(top).unwrap();
    let leaf_nodes: Vec<_> = tree.iter().filter(|n| n.count.get() & LEAF != 0).collect();
    assert_eq!(leaf_nodes.len(), leaves);
    for (k, leaf) in leaf_nodes.iter().enumerate() {
        assert_eq!(leaf.count.get() & !LEAF, blocks[k].len() as u32);
    }
    assert_eq!(idx.instance_item_count(top).unwrap() as usize, 197 + pieces);
    // The ten million offsets were cut into pieces of `MAX_REP_OFFSETS`, in order, and no block
    // takes more than `MAX_RECORD_DECODED` once decoded.
    let mut offsets_seen = Vec::new();
    for b in &blocks {
        let decoded: u64 = b.iter().map(rectilis_index::iblocks::decoded_size).sum();
        assert!(
            decoded <= rectilis_index::blocks::MAX_RECORD_DECODED,
            "{decoded}"
        );
        for i in b {
            if let Some(Rep::Explicit(o)) = &i.rep {
                assert!(o.len() <= MAX_REP_OFFSETS);
                offsets_seen.extend_from_slice(o);
            }
        }
    }
    assert_eq!(offsets_seen.len(), 10_000_000);
    assert!(offsets_seen.windows(2).all(|w| w[0].x < w[1].x));
    let explicit_blocks = blocks
        .iter()
        .filter(|b| b.iter().any(|i| matches!(i.rep, Some(Rep::Explicit(_)))))
        .count();
    assert!(explicit_blocks >= pieces / 4, "{explicit_blocks} blocks");
    // More than one block was needed before the 64 instances of a full block were reached.
    assert!(blocks[..leaves].iter().any(|b| b.len() < 64));
    let mut all = 0;
    idx.instances(top, &mut |_| {
        all += 1;
        Control::Continue
    })
    .unwrap();
    assert_eq!(all, 199 + pieces);
}

// ---------------------------------------------------------------------------------------
// Sizes.
// ---------------------------------------------------------------------------------------

fn sections(index: &[u8]) -> HashMap<u32, (usize, usize)> {
    let (h, _) = Header::read_from_prefix(index).unwrap();
    let at = h.section_table_offset.get() as usize;
    let n = h.section_count.get() as usize;
    let table = &index[at..at + n * std::mem::size_of::<SectionEntry>()];
    <[SectionEntry]>::ref_from_bytes(table)
        .unwrap()
        .iter()
        .map(|e| {
            (
                e.kind.get(),
                (e.offset.get() as usize, e.len.get() as usize),
            )
        })
        .collect()
}

#[test]
fn index_size_within_budget() {
    let mut checked = 0;
    // A cell of mostly labels, in strict OASIS: the labels name a few hundred distinct strings,
    // as pins and nets do. The cell is tiled, its tiles name the strings by id, and the index
    // holds each string once.
    let labels = strict_labels(100_000, 400, 3);
    let b = build_bytes(&labels, &IndexOptions::default()).unwrap();
    assert!(b.report.strict == Some(true) && b.report.tiled_cells == 1);
    assert!(
        b.report.index_bytes
            <= b.report.source_bytes
                + 16 * b.report.instances
                + 160 * u64::from(b.report.cells)
                + (64 << 10),
        "{} > {}",
        b.report.index_bytes,
        b.report.source_bytes
    );
    checked += 1;
    for case in cases() {
        if case.name == "duplicate_structure_names" {
            continue;
        }
        let bytes = library_bytes(&case.library).unwrap();
        let b = build_bytes(&bytes, &IndexOptions::default()).unwrap();
        assert!(
            b.report.index_bytes <= b.report.source_bytes + (64 << 10),
            "{}",
            case.name
        );
        let len = fs::metadata(b.dir.path().join("layout.bin.rctidx"))
            .unwrap()
            .len();
        assert_eq!(len, b.report.index_bytes, "{}", case.name);
        checked += 1;
    }
    for seed in 0..20 {
        let bytes = library_bytes(&random_library(seed)).unwrap();
        let b = build_bytes(&bytes, &IndexOptions::default()).unwrap();
        assert!(b.report.index_bytes <= b.report.source_bytes + (64 << 10));
        checked += 1;
    }
    assert!(checked > 20);
}

fn caravel() -> Option<PathBuf> {
    let p = rectilis_fixtures::external_dir::external_fixtures_dir()
        .join("caravel_user_project/gds/user_proj_example.gds");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipping: Caravel is not in the external fixtures directory");
        None
    }
}

/// Index of an external source into a temporary directory; nothing is written beside it.
fn build_external(
    src: &Path,
    opts: &IndexOptions,
) -> (tempfile::TempDir, Index, IndexReport, Duration) {
    let dir = scratch();
    let out = dir.path().join("x.rctidx");
    let started = Instant::now();
    let (idx, report) = open_or_build(src, Some(&out), opts, &mut |_| {}).unwrap();
    (dir, idx, report, started.elapsed())
}

#[test]
fn tiled_and_untiled_agree() {
    let Some(src) = caravel() else { return };
    let (_d1, plain, r1, t1) = build_external(&src, &IndexOptions::default());
    let (_d2, tiled, r2, t2) = build_external(&src, &opts_tile_all(true));
    assert_eq!(plain.cell_count(), tiled.cell_count());
    for id in plain.cells() {
        let (a, b) = (plain.cell(id).unwrap(), tiled.cell(id).unwrap());
        assert_eq!(
            (
                a.name,
                a.bbox,
                a.shape_records,
                a.text_records,
                a.instance_count
            ),
            (
                b.name,
                b.bbox,
                b.shape_records,
                b.text_records,
                b.instance_count
            )
        );
        assert_eq!(
            plain.layer_counts(id).unwrap(),
            tiled.layer_counts(id).unwrap()
        );
        if b.tiled {
            check_tiles("caravel", &tiled, id);
        }
    }
    let tables = |idx_path: &Path| {
        let bytes = fs::read(idx_path).unwrap();
        let s = sections(&bytes);
        s[&section::CELLS].1 + s[&section::LAYER_COUNTS].1 + s[&section::LAYERS].1
    };
    let tables_default = tables(&r1.index_path);
    assert!(
        r1.tile_bytes + tables_default as u64 <= r1.source_bytes,
        "tiles {} + tables {} over source {}",
        r1.tile_bytes,
        tables_default,
        r1.source_bytes
    );
    let per_instance = |r: &IndexReport| {
        if r.instances == 0 {
            0.0
        } else {
            r.instance_bytes as f64 / r.instances as f64
        }
    };
    eprintln!(
        "caravel default: {:?}, index {} bytes for source {} ({} cells, {} instances, {} tiled \
         cells, {} tiles, tile bytes {}, instance bytes {} = {:.2} per record)",
        t1,
        r1.index_bytes,
        r1.source_bytes,
        r1.cells,
        r1.instances,
        r1.tiled_cells,
        r1.tiles,
        r1.tile_bytes,
        r1.instance_bytes,
        per_instance(&r1)
    );
    eprintln!(
        "caravel tile_all: {:?}, index {} bytes ({} tiled cells, {} tiles, tile bytes {})",
        t2, r2.index_bytes, r2.tiled_cells, r2.tiles, r2.tile_bytes
    );
    assert!(r1.index_bytes <= r1.source_bytes + 16 * r1.instances + (64 << 10));
}

/// A strict OASIS file with `n` placements of 50 small cells, written element by element.
fn placement_file(path: &Path, n: u64) {
    let out = BufWriter::new(fs::File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    for c in 0..50 {
        w.begin_cell(&format!("C{c}"), &[]).unwrap();
        w.element(&oasis_rect(0, 0, 10 + c, 10, None)).unwrap();
        w.end_cell().unwrap();
    }
    w.begin_cell("TOP", &[]).unwrap();
    for i in 0..n {
        let at = Point::new((i % 1000) as i64 * 40, (i / 1000) as i64 * 40);
        w.element(&oasis_place(&format!("C{}", i % 50), at, None))
            .unwrap();
    }
    w.end_cell().unwrap();
    w.finish().unwrap().flush().unwrap();
}

/// `placement_file` with the placements scattered over the die, so that neither the source nor
/// the instance spill compresses by the regularity of a grid.
fn scattered_placement_file(path: &Path, n: u64) {
    let out = BufWriter::new(fs::File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    for c in 0..50 {
        w.begin_cell(&format!("C{c}"), &[]).unwrap();
        w.element(&oasis_rect(0, 0, 10 + c, 10, None)).unwrap();
        w.end_cell().unwrap();
    }
    w.begin_cell("TOP", &[]).unwrap();
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..n {
        let at = Point::new((next() % 4_000_000) as i64, (next() % 4_000_000) as i64);
        w.element(&oasis_place(&format!("C{}", next() % 50), at, None))
            .unwrap();
    }
    w.end_cell().unwrap();
    w.finish().unwrap().flush().unwrap();
}

#[test]
fn placement_heavy_file_stays_within_budget() {
    let dir = scratch();
    let src = dir.path().join("heavy.oas");
    placement_file(&src, 1_000_000);
    let (idx, report) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(report.instances, 1_000_000);
    assert_eq!(report.strict, Some(true));
    assert!(
        report.index_bytes <= report.source_bytes + 16 * 1_000_000 + (64 << 10),
        "index {} for source {}",
        report.index_bytes,
        report.source_bytes
    );
    let top = idx.cell_by_name("TOP").unwrap();
    assert_eq!(idx.cell(top).unwrap().instance_count, 1_000_000);
    assert_eq!(idx.instance_item_count(top).unwrap(), 1_000_000);
}

// ---------------------------------------------------------------------------------------
// Freshness and failures.
// ---------------------------------------------------------------------------------------

fn touch(path: &Path, secs_ahead: u64) {
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() + Duration::from_secs(secs_ahead))
        .unwrap();
}

#[test]
fn rebuild_decisions() {
    let dir = scratch();
    let src = dir.path().join("chip.gds");
    let index = dir.path().join("chip.idx");
    let lib = gds_lib(vec![("TOP", vec![gds_rect(1, 0, 0, 100, 100)])]);
    fs::write(&src, library_bytes(&lib).unwrap()).unwrap();
    let opts = IndexOptions::default();
    let run = |opts: &IndexOptions| open_or_build(&src, Some(&index), opts, &mut |_| {}).unwrap();

    let (_, r) = run(&opts);
    assert!(r.built);
    assert_eq!(r.reason, BuildReason::Missing);
    let (_, r) = run(&opts);
    assert!(!r.built);
    assert_eq!(r.reason, BuildReason::Fresh);

    // One polygon moved: the same length, different bytes, and a newer mtime.
    let moved = gds_lib(vec![("TOP", vec![gds_rect(1, 1, 0, 101, 100)])]);
    let edited = library_bytes(&moved).unwrap();
    assert_eq!(edited.len(), fs::metadata(&src).unwrap().len() as usize);
    fs::write(&src, edited).unwrap();
    touch(&src, 10);
    let (idx, r) = run(&opts);
    assert!(r.built);
    assert_eq!(r.reason, BuildReason::Stale);
    let top = idx.cell_by_name("TOP").unwrap();
    assert_eq!(idx.cell(top).unwrap().bbox.unwrap().min, Point::new(1, 0));

    // Touched only: reused after a hash check.
    touch(&src, 20);
    let (_, r) = run(&opts);
    assert!(!r.built);

    let forced = IndexOptions {
        force: true,
        ..IndexOptions::default()
    };
    let (_, r) = run(&forced);
    assert!(r.built);
    assert_eq!(r.reason, BuildReason::Forced);

    // A damaged index is rebuilt with a warning.
    let mut bytes = fs::read(&index).unwrap();
    let last = bytes.len() / 2;
    bytes[last] ^= 0xFF;
    fs::write(&index, bytes).unwrap();
    let (_, r) = run(&opts);
    assert!(r.built);
    assert!(matches!(
        r.reason,
        BuildReason::Corrupt | BuildReason::Stale
    ));
    let (_, r) = run(&opts);
    assert!(!r.built);
}

fn gzip(bytes: &[u8], level: flate2::Compression) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), level);
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

fn small_oasis_lib() -> OasisLibrary {
    oasis_library(vec![
        oasis_cell(
            "TOP",
            vec![
                oasis_rect(0, 0, 100, 100, None),
                oasis_place("SUB", Point::new(500, 500), None),
            ],
        ),
        oasis_cell("SUB", vec![oasis_rect(0, 0, 20, 30, None)]),
    ])
}

#[test]
fn gzip_source_is_tile_all_and_warns() {
    let plain = oasis_bytes_of(&small_oasis_lib(), false, false);
    let reference = build_bytes(&plain, &IndexOptions::default()).unwrap();
    let gz = gzip(&plain, flate2::Compression::default());
    let b = build_bytes(&gz, &IndexOptions::default()).unwrap();
    assert!(b.report.gzip);
    assert!(
        b.report.warnings.iter().any(|w| w.contains("gzip")),
        "{:?}",
        b.report.warnings
    );
    let h = b.idx.header();
    assert!(h.gzip && h.tile_all);
    assert_eq!(b.idx.cell_count(), reference.idx.cell_count());
    for id in b.idx.cells() {
        let (a, r) = (b.idx.cell(id).unwrap(), reference.idx.cell(id).unwrap());
        assert!(a.tiled, "{}", a.name);
        assert_eq!(
            (a.name, a.bbox, a.shape_records),
            (r.name, r.bbox, r.shape_records)
        );
        check_tiles("gzip", &b.idx, id);
    }
}

#[test]
fn gzip_gds_builds_the_index_of_the_stream_it_wraps() {
    let lib = gds_lib(vec![
        (
            "TOP",
            vec![gds_rect(1, 0, 0, 100, 100), gds_sref("SUB", 500, 500)],
        ),
        ("SUB", vec![gds_rect(2, 0, 0, 20, 30)]),
    ]);
    let plain = library_bytes(&lib).unwrap();
    let reference = build_bytes(&plain, &IndexOptions::default()).unwrap();
    let b = build_bytes(
        &gzip(&plain, flate2::Compression::default()),
        &IndexOptions::default(),
    )
    .unwrap();
    assert!(b.report.gzip);
    assert!(
        b.report.warnings.iter().any(|w| w.contains("gzip")),
        "{:?}",
        b.report.warnings
    );
    let h = b.idx.header();
    assert!(h.gzip && h.tile_all);
    assert_eq!(h.kind, reference.idx.header().kind);
    assert_eq!(b.idx.cell_count(), reference.idx.cell_count());
    for id in b.idx.cells() {
        let (a, r) = (b.idx.cell(id).unwrap(), reference.idx.cell(id).unwrap());
        assert!(a.tiled, "{}", a.name);
        assert_eq!(
            (a.name, a.bbox, a.shape_records),
            (r.name, r.bbox, r.shape_records)
        );
        check_tiles("gzip gds", &b.idx, id);
    }
}

#[test]
fn oversized_gzip_is_unsupported() {
    // Many rectangles at scattered places, stored (not compressed) so the file is over 1 MiB.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let elements = (0..150_000)
        .map(|_| {
            oasis_rect(
                (next() % 1_000_000) as i64,
                (next() % 1_000_000) as i64,
                1 + next() % 500,
                1 + next() % 500,
                None,
            )
        })
        .collect();
    let bytes = oasis_bytes_of(
        &oasis_library(vec![oasis_cell("TOP", elements)]),
        false,
        false,
    );
    let gz = gzip(&bytes, flate2::Compression::none());
    assert!(gz.len() > 1 << 20, "{}", gz.len());
    let opts = IndexOptions {
        memory_budget: 4 << 20,
        ..IndexOptions::default()
    };
    match build_bytes(&gz, &opts) {
        Err(IndexError::Unsupported(m)) => assert!(m.contains("gunzip"), "{m}"),
        other => panic!("{:?}", other.map(|b| b.report)),
    }
}

#[test]
fn source_changed_during_build_is_stale() {
    let dir = scratch();
    let src = dir.path().join("chip.gds");
    let lib = gds_lib(vec![("TOP", vec![gds_rect(1, 0, 0, 100, 100)])]);
    fs::write(&src, library_bytes(&lib).unwrap()).unwrap();
    let mut appended = false;
    let result = open_or_build(&src, None, &IndexOptions::default(), &mut |p: Progress| {
        if p.phase == Phase::Scan && !appended {
            appended = true;
            let mut f = fs::File::options().append(true).open(&src).unwrap();
            f.write_all(&[0u8; 16]).unwrap();
        }
    });
    assert!(appended);
    match result {
        Err(IndexError::Stale { reason }) => assert!(reason.contains("during"), "{reason}"),
        other => panic!("{:?}", other.map(|(_, r)| r)),
    }
    // Nothing is left behind but the source and the lock.
    let mut left: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["chip.gds", "chip.gds.rctidx.lock"]);
}

#[test]
fn build_index_builds_whatever_is_there() {
    let dir = scratch();
    let src = dir.path().join("chip.gds");
    let index = dir.path().join("chip.idx");
    let lib = gds_lib(vec![("TOP", vec![gds_rect(1, 0, 0, 100, 100)])]);
    fs::write(&src, library_bytes(&lib).unwrap()).unwrap();
    let mut phases = Vec::new();
    let opts = IndexOptions::default();
    let first = build_index(&src, &index, &opts, &mut |p| phases.push(p.phase)).unwrap();
    assert!(first.built);
    for phase in [
        Phase::Probe,
        Phase::Scan,
        Phase::Hierarchy,
        Phase::Instances,
        Phase::Tiles,
        Phase::Publish,
    ] {
        assert!(phases.contains(&phase), "{phase:?}");
    }
    assert_eq!(first.phase_ms.len(), 6);
    let second = build_index(&src, &index, &opts, &mut |_| {}).unwrap();
    assert!(second.built);
    assert!(Index::open(&index, &src).is_ok());
}

#[test]
fn not_a_layout_is_unsupported() {
    match build_bytes(b"this is not a layout file", &IndexOptions::default()) {
        Err(IndexError::Unsupported(_)) => {}
        other => panic!("{:?}", other.map(|b| b.report)),
    }
}

// ---------------------------------------------------------------------------------------
// Tiles of a big cell, and threads.
// ---------------------------------------------------------------------------------------

#[test]
fn big_cell_tiles_split_into_parts_and_decode() {
    let dir = scratch();
    let src = dir.path().join("big.oas");
    {
        let out = BufWriter::new(fs::File::create(&src).unwrap());
        let mut w =
            OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
        w.begin_cell("BIG", &[]).unwrap();
        // Many shapes in one place, so one tile holds more than a part's worth (8 MiB).
        for i in 0..1_600_000u64 {
            w.element(&oasis_rect(7, 7, 100 + i % 50, 100 + i % 40, None))
                .unwrap();
        }
        w.end_cell().unwrap();
        w.finish().unwrap().flush().unwrap();
    }
    let (idx, report) = open_or_build(
        &src,
        None,
        &IndexOptions {
            memory_budget: 64 << 20,
            max_tile_levels: 0,
            ..IndexOptions::default()
        },
        &mut |_| {},
    )
    .unwrap();
    let id = idx.cell_by_name("BIG").unwrap();
    assert!(idx.cell(id).unwrap().tiled);
    assert_eq!(report.tiled_cells, 1);
    let tiles = idx.tiles(id).unwrap();
    assert!(tiles.len() > 1);
    assert!(
        tiles.iter().any(|t| t.part.get() > 0),
        "one tile should have needed more than one part"
    );
    check_tiles("big", &idx, id);
    assert_eq!(idx.cell(id).unwrap().shape_records, 1_600_000);
}

fn threads_file(strict: bool) -> (Vec<u8>, Vec<u8>) {
    // 300 cells, each placing a few earlier ones, with enough shapes in some to be tiled.
    let mut cells = Vec::new();
    let mut gds = Vec::new();
    for c in 0..300i64 {
        let mut elements = Vec::new();
        let mut g = vec![gds_rect(1, 0, 0, 10 + c, 20)];
        for k in 0..(c % 40) {
            let x = (k * 37 + c) % 500;
            let y = (k * 91) % 300;
            elements.push(oasis_rect(x, y, 5 + k as u64, 6, None));
            g.push(gds_rect(2, x, y, x + 5 + k, y + 6));
        }
        elements.push(oasis_rect(0, 0, 10 + c as u64, 20, None));
        g.push(GdsElement::Text(GdsText {
            layer: 3,
            texttype: 0,
            strans: Strans::default(),
            origin: Point::new(c, c),
            string: format!("label{}", c % 7),
            presentation: 0,
            properties: vec![],
        }));
        if c > 0 {
            for back in [1, 3, 11] {
                if c >= back {
                    let child = format!("C{}", c - back);
                    elements.push(oasis_place(&child, Point::new(back * 600, c), None));
                    g.push(gds_sref(&child, back * 600, c));
                }
            }
        }
        cells.push(oasis_cell(&format!("C{c}"), elements));
        gds.push((format!("C{c}"), g));
    }
    let lib = gds_lib(gds.iter().map(|(n, g)| (n.as_str(), g.clone())).collect());
    (
        oasis_bytes_of(&oasis_library(cells), strict, true),
        library_bytes(&lib).unwrap(),
    )
}

fn index_sections(path: &Path) -> BTreeMap<u32, Vec<u8>> {
    let bytes = fs::read(path).unwrap();
    sections(&bytes)
        .into_iter()
        .map(|(k, (off, len))| (k, bytes[off..off + len].to_vec()))
        .collect()
}

#[test]
fn strict_parallel_equals_sequential() {
    let (strict, gds) = threads_file(true);
    let (loose, _) = threads_file(false);
    for (label, bytes) in [("strict", strict), ("gds", gds), ("non-strict", loose)] {
        let dir = scratch();
        let src = dir.path().join("t.bin");
        fs::write(&src, &bytes).unwrap();
        let mut built = Vec::new();
        for (n, threads) in [1usize, 4].into_iter().enumerate() {
            let out = dir.path().join(format!("t{n}.idx"));
            let opts = IndexOptions {
                threads,
                tile_threshold_shapes: 8,
                leaf_target_shapes: 2,
                ..IndexOptions::default()
            };
            let (idx, report) = open_or_build(&src, Some(&out), &opts, &mut |_| {}).unwrap();
            assert_eq!(report.threads, threads);
            assert!(
                report.tiled_cells > 0 && report.tiled_cells < report.cells,
                "{label}"
            );
            drop(idx);
            built.push(index_sections(&out));
        }
        assert_eq!(built[0].len(), built[1].len());
        for (kind, bytes) in &built[0] {
            if *kind == section::META {
                assert_ne!(bytes, &built[1][kind], "{label}: meta records the threads");
                continue;
            }
            assert!(bytes == &built[1][kind], "{label}: section {kind} differs");
        }
    }
}

#[test]
fn effective_read_caps_records_by_budget_and_threads() {
    let o = IndexOptions {
        memory_budget: 1 << 30,
        threads: 4,
        ..IndexOptions::default()
    };
    assert_eq!(o.effective_read().max_record_bytes, (1 << 30) / 16);
    let o = IndexOptions {
        memory_budget: 1 << 40,
        threads: 1,
        ..IndexOptions::default()
    };
    assert_eq!(o.effective_read().max_record_bytes, 256 << 20);
    let d = IndexOptions::default();
    assert_eq!(d.read.max_inflation_ratio, 64);
    assert_eq!(d.read.inflate_base, 64 << 20);
    assert_eq!(d.read.max_inflated_bytes, u64::MAX);
}

#[test]
fn a_missing_source_is_an_io_error() {
    let dir = scratch();
    let r = open_or_build(
        &dir.path().join("nothing.gds"),
        None,
        &IndexOptions::default(),
        &mut |_| {},
    );
    assert!(r.is_err());
}

#[test]
fn too_many_instances_is_error() {
    let lib = gds_lib(vec![
        ("TOP", (0..5).map(|i| gds_sref("SUB", i * 10, 0)).collect()),
        ("SUB", vec![gds_rect(1, 0, 0, 5, 5)]),
    ]);
    let bytes = library_bytes(&lib).unwrap();
    // A budget of 1024 bytes allows only a few instance records to a cell.
    let tight = IndexOptions {
        memory_budget: 1024,
        ..IndexOptions::default()
    };
    match build_bytes(&bytes, &tight) {
        Err(IndexError::TooManyInstances { cell, limit, .. }) => {
            assert_eq!(cell, "TOP");
            assert!((1..5).contains(&limit), "{limit}");
        }
        other => panic!("{:?}", other.map(|b| b.report)),
    }
    assert!(build_bytes(&bytes, &IndexOptions::default()).is_ok());
}

/// One flat cell of `n` random rectangles on four layers, written element by element.
fn flat_file(path: &Path, n: u64) {
    let out = BufWriter::new(fs::File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("FLAT", &[]).unwrap();
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..n {
        let r = next();
        w.element(&Element::Rectangle(Rectangle {
            layer: r % 4,
            datatype: 0,
            at: Point::new((next() % 4_000_000) as i64, (next() % 4_000_000) as i64),
            width: 1 + next() % 200,
            height: 1 + next() % 200,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    w.end_cell().unwrap();
    w.finish().unwrap().flush().unwrap();
}

/// Tile bytes plus the cell and layer tables, and whether the part count is sane.
fn check_flat(idx: &Index, report: &IndexReport, label: &str) -> (usize, usize) {
    let id = idx.cell_by_name("FLAT").unwrap();
    let tiles = idx.tiles(id).unwrap();
    let distinct: HashSet<_> = tiles
        .iter()
        .map(|t| (t.level, t.ty.get(), t.tx.get()))
        .collect();
    let tables = {
        let bytes = fs::read(&report.index_path).unwrap();
        let s = sections(&bytes);
        s[&section::CELLS].1 + s[&section::LAYER_COUNTS].1 + s[&section::LAYERS].1
    };
    assert!(
        report.tile_bytes + tables as u64 <= report.source_bytes,
        "{label}: tiles {} + tables {tables} over source {}",
        report.tile_bytes,
        report.source_bytes
    );
    assert!(
        report.index_bytes <= report.source_bytes + (64 << 10),
        "{label}: index {} for source {}",
        report.index_bytes,
        report.source_bytes
    );
    (tiles.len(), distinct.len())
}

#[test]
fn tight_budget_does_not_fragment_tiles() {
    let dir = scratch();
    let src = dir.path().join("flat.oas");
    flat_file(&src, 400_000);
    // A budget this small gives each cell the 1 MiB minimum of tile buffers, which is spilled
    // many times over; the tiles must still come out as large parts.
    let opts = IndexOptions {
        memory_budget: 64 << 20,
        ..IndexOptions::default()
    };
    let (idx, report) = open_or_build(&src, None, &opts, &mut |_| {}).unwrap();
    let (parts, distinct) = check_flat(&idx, &report, "tight");
    assert!(parts <= 2 * distinct, "{parts} parts for {distinct} tiles");
    check_tiles("tight", &idx, idx.cell_by_name("FLAT").unwrap());
    // And it is the same index as with room to spare, apart from how parts are cut.
    let roomy = open_or_build(
        &src,
        Some(&dir.path().join("roomy.idx")),
        &IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    let id = roomy.0.cell_by_name("FLAT").unwrap();
    assert_eq!(
        roomy.0.cell(id).unwrap().shape_records,
        idx.cell(idx.cell_by_name("FLAT").unwrap())
            .unwrap()
            .shape_records
    );
}

/// Manual: `RECTILIS_FLAT_SHAPES=20000000 RECTILIS_FLAT_BUDGET=134217728 cargo test --release
/// -p rectilis-index --test build -- --ignored --nocapture large_flat_cell`.
#[test]
#[ignore]
fn large_flat_cell() {
    let n: u64 = std::env::var("RECTILIS_FLAT_SHAPES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000_000);
    let budget: u64 = std::env::var("RECTILIS_FLAT_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(128 << 20);
    let dir = scratch();
    // `RECTILIS_FLAT_SRC` names a file to reuse, or to generate (with `RECTILIS_FLAT_ONLY_GEN`) so that
    // the build can be measured in a process of its own.
    let src = std::env::var_os("RECTILIS_FLAT_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.path().join("flat.oas"));
    if !src.exists() {
        flat_file(&src, n);
    }
    if std::env::var_os("RECTILIS_FLAT_ONLY_GEN").is_some() {
        return;
    }
    let opts = IndexOptions {
        memory_budget: budget,
        ..IndexOptions::default()
    };
    let started = Instant::now();
    let out = dir.path().join("flat.idx");
    let (idx, report) = open_or_build(&src, Some(&out), &opts, &mut |_| {}).unwrap();
    let (parts, distinct) = check_flat(&idx, &report, "large");
    eprintln!(
        "{n} shapes, budget {budget}: source {} index {} parts {parts} tiles {distinct} peak queue {} in {:?}",
        report.source_bytes,
        report.index_bytes,
        report.tiling_peak_bytes,
        started.elapsed()
    );
}

/// The disk a build holds at once (work files plus the index written so far) stays within the
/// source's size beyond the finished index. `past` is the most of the source that may be held
/// beyond the index: each fixture pins it near what it measures (the loose global bound is `1.0`),
/// so that losing one mechanism fails it.
fn assert_disk_bound(label: &str, report: &IndexReport, past: f64) {
    let past_index = report.work_peak_bytes as f64 - report.index_bytes as f64;
    eprintln!(
        "{label}: source {} index {} work peak {} ({:.3} of source past the index), publish extra {}",
        report.source_bytes,
        report.index_bytes,
        report.work_peak_bytes,
        past_index / report.source_bytes as f64,
        report.publish_extra_bytes
    );
    assert!(
        report.work_peak_bytes > 0,
        "{label}: the work peak is not counted"
    );
    assert!(
        report.work_peak_bytes <= report.index_bytes + report.source_bytes,
        "{label}: peak {} over index {} plus source {}",
        report.work_peak_bytes,
        report.index_bytes,
        report.source_bytes
    );
    assert!(
        past_index <= past * report.source_bytes as f64,
        "{label}: peak {} is {:.3} of the source past the index {}, over {past}",
        report.work_peak_bytes,
        past_index / report.source_bytes as f64,
        report.index_bytes
    );
    // Publish moves each section file in a chunk at a time (4 MiB) and writes the small tables
    // from memory (under a MiB here), so it never holds a section twice.
    assert!(
        report.publish_extra_bytes <= (4 << 20) + (1 << 20),
        "{label}: publish went {} past what it began with",
        report.publish_extra_bytes
    );
}

/// `n` rectangles of one size on a grid, in one cell: records that compress very well.
fn grid_file(path: &Path, n: u64) {
    let out = BufWriter::new(fs::File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("GRID", &[]).unwrap();
    for i in 0..n {
        w.element(&oasis_rect(
            (i % 1000) as i64 * 40,
            (i / 1000) as i64 * 40,
            10 + i % 3,
            10,
            None,
        ))
        .unwrap();
    }
    w.end_cell().unwrap();
    w.finish().unwrap().flush().unwrap();
}

/// One flat cell of `n` blobs of `vertices` vertices each, scattered over a square of side
/// 4 million: the tile records are big enough that a small budget spills well over 64 runs of
/// them, which are merged in passes.
fn blob_file(path: &Path, n: u64, vertices: usize) {
    let out = BufWriter::new(fs::File::create(path).unwrap());
    let mut w = OasisStreamWriter::new(out, "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("BLOBS", &[]).unwrap();
    let mut state = 0x1F83_D9AB_FB41_BD6Bu64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..n {
        let (bx, by) = ((next() % 4_000_000) as f64, (next() % 4_000_000) as f64);
        let points = (0..vertices)
            .map(|k| {
                let angle = std::f64::consts::TAU * k as f64 / vertices as f64;
                let r = 200.0 + (next() % 100) as f64;
                Point::new((bx + r * angle.cos()) as i64, (by + r * angle.sin()) as i64)
            })
            .collect();
        w.element(&Element::Polygon(Polygon {
            layer: next() % 4,
            datatype: 0,
            points,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    w.end_cell().unwrap();
    w.finish().unwrap().flush().unwrap();
}

#[test]
fn temporary_disk_is_bounded() {
    let dir = scratch();
    // Flat: the tile records spill to sorted runs (a small budget makes many) and are merged.
    let flat = dir.path().join("flat.oas");
    blob_file(&flat, 300_000, 64);
    let opts = IndexOptions {
        memory_budget: 16 << 20,
        leaf_target_shapes: 8,
        ..IndexOptions::default()
    };
    let (_, report) = open_or_build(
        &flat,
        Some(&dir.path().join("flat.idx")),
        &opts,
        &mut |_| {},
    )
    .unwrap();
    assert_disk_bound("flat", &report, 0.5);
    // Placements: the instances spill and are read back for the blocks.
    let heavy = dir.path().join("heavy.oas");
    scattered_placement_file(&heavy, 1_000_000);
    let (_, report) = open_or_build(
        &heavy,
        Some(&dir.path().join("heavy.idx")),
        &IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    assert_disk_bound("placements", &report, 0.6);
    // Placements on a grid: the spill compresses, and the source is tiny next to the index, so
    // the bound is on the index (the spill is 9 MB uncompressed, the index 3 MB).
    let regular = dir.path().join("regular.oas");
    placement_file(&regular, 1_000_000);
    let (_, report) = open_or_build(
        &regular,
        Some(&dir.path().join("regular.idx")),
        &IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    eprintln!(
        "regular: source {} index {} work peak {}",
        report.source_bytes, report.index_bytes, report.work_peak_bytes
    );
    assert!(
        report.work_peak_bytes <= 2 * report.index_bytes,
        "regular: peak {} over twice the index {}",
        report.work_peak_bytes,
        report.index_bytes
    );
    // Records that compress: the runs must compress with them.
    let grid = dir.path().join("grid.oas");
    grid_file(&grid, 3_000_000);
    let (_, report) = open_or_build(
        &grid,
        Some(&dir.path().join("grid.idx")),
        &opts,
        &mut |_| {},
    )
    .unwrap();
    // The source of such a file is tiny next to its index, so the bound is on the index: the runs
    // (36 MB of records uncompressed, a few MB compressed) must stay well under that.
    eprintln!(
        "grid: source {} index {} work peak {}",
        report.source_bytes, report.index_bytes, report.work_peak_bytes
    );
    assert!(
        report.work_peak_bytes <= 3 * report.index_bytes,
        "grid: peak {} over three times the index {}",
        report.work_peak_bytes,
        report.index_bytes
    );
    assert!(report.publish_extra_bytes <= (5 << 20));
    // Nothing is left in the work directory.
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().ends_with(".work"))
        .collect();
    assert!(left.is_empty(), "work directories left: {left:?}");
}

#[test]
fn explicit_offsets_are_charged_to_the_budget() {
    let offsets: Vec<Point> = (0..1_000_000i64).map(|i| Point::new(i << 20, 0)).collect();
    let lib = oasis_library(vec![
        oasis_cell(
            "TOP",
            vec![oasis_place(
                "A",
                Point::new(0, 0),
                Some(Repetition::Explicit { offsets }),
            )],
        ),
        oasis_cell("A", vec![oasis_rect(0, 0, 10, 10, None)]),
    ]);
    let bytes = oasis_bytes_of(&lib, false, false);
    // About 124 bytes are held per offset: 1M offsets (128 MB) do not fit a 64 MiB budget and do fit 256 MiB.
    let small = IndexOptions {
        memory_budget: 64 << 20,
        ..IndexOptions::default()
    };
    assert!(matches!(
        build_bytes(&bytes, &small),
        Err(IndexError::TooManyInstances { .. })
    ));
    let roomy = IndexOptions {
        memory_budget: 256 << 20,
        ..IndexOptions::default()
    };
    assert!(build_bytes(&bytes, &roomy).is_ok());
}

#[test]
fn stale_work_directories_are_swept() {
    let dir = scratch();
    let src = dir.path().join("chip.gds");
    let index = dir.path().join("chip.idx");
    let lib = gds_lib(vec![("TOP", vec![gds_rect(1, 0, 0, 100, 100)])]);
    fs::write(&src, library_bytes(&lib).unwrap()).unwrap();
    let old = dir.path().join("chip.idx.tmp.host.1.2.work");
    let young = dir.path().join("chip.idx.tmp.host.3.4.work");
    let unrelated = dir.path().join("other.tmp.host.5.6.work");
    for d in [&old, &young, &unrelated] {
        fs::create_dir(d).unwrap();
        fs::write(d.join("inst.0"), b"spill").unwrap();
    }
    let aged = SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60);
    for d in [&old, &unrelated] {
        fs::File::open(d).unwrap().set_modified(aged).unwrap();
    }
    build_index(&src, &index, &IndexOptions::default(), &mut |_| {}).unwrap();
    assert!(!old.exists(), "an old work directory is removed");
    assert!(young.exists(), "a recent one may belong to a live build");
    assert!(unrelated.exists(), "another index's is left alone");
}

#[test]
fn tiling_memory_is_bounded_and_does_not_change_the_index() {
    let dir = scratch();
    let src = dir.path().join("flat.oas");
    flat_file(&src, 300_000);
    let mut built = Vec::new();
    // Both budgets cut parts at 1 MiB; they differ in how often records are spilled (the
    // cell's share is 1 MiB and 2 MiB). Thousands of tiles are open at once.
    for (n, budget) in [16u64 << 20, 256 << 20].into_iter().enumerate() {
        let out = dir.path().join(format!("b{n}.idx"));
        let opts = IndexOptions {
            memory_budget: budget,
            leaf_target_shapes: 8,
            ..IndexOptions::default()
        };
        let (idx, report) = open_or_build(&src, Some(&out), &opts, &mut |_| {}).unwrap();
        let share = (budget / 2 / 64).max(1 << 20);
        assert!(
            report.tiling_peak_bytes > 0 && report.tiling_peak_bytes <= share,
            "peak {} over share {share}",
            report.tiling_peak_bytes
        );
        let id = idx.cell_by_name("FLAT").unwrap();
        let distinct: HashSet<_> = idx
            .tiles(id)
            .unwrap()
            .iter()
            .map(|t| (t.level, t.ty.get(), t.tx.get()))
            .collect();
        assert!(distinct.len() > 1000, "{} tiles", distinct.len());
        check_tiles("bounded", &idx, id);
        drop(idx);
        built.push(index_sections(&out));
    }
    for (kind, bytes) in &built[0] {
        if *kind != section::META {
            assert!(bytes == &built[1][kind], "section {kind} differs");
        }
    }
}

/// Manual: the 10M-offset fixture of `ghosts_and_early_block_close` alone, for measuring the
/// builder's peak memory under `RECTILIS_OFFSETS_BUDGET` in a process of its own.
/// `RECTILIS_OFFSETS_SRC` names the file to reuse or generate (`RECTILIS_OFFSETS_ONLY_GEN` stops after
/// generating).
#[test]
#[ignore]
fn huge_explicit_repetition() {
    let src =
        PathBuf::from(std::env::var_os("RECTILIS_OFFSETS_SRC").expect("RECTILIS_OFFSETS_SRC"));
    if !src.exists() {
        let offsets: Vec<Point> = (0..10_000_000i64).map(|i| Point::new(i << 20, 0)).collect();
        let lib = oasis_library(vec![
            oasis_cell(
                "TOP",
                vec![oasis_place(
                    "A",
                    Point::new(0, -1000),
                    Some(Repetition::Explicit { offsets }),
                )],
            ),
            oasis_cell("A", vec![oasis_rect(0, 0, 10, 10, None)]),
        ]);
        fs::write(&src, oasis_bytes_of(&lib, false, false)).unwrap();
    }
    if std::env::var_os("RECTILIS_OFFSETS_ONLY_GEN").is_some() {
        return;
    }
    let budget: u64 = std::env::var("RECTILIS_OFFSETS_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2 << 30);
    let dir = scratch();
    let opts = IndexOptions {
        memory_budget: budget,
        ..IndexOptions::default()
    };
    match open_or_build(&src, Some(&dir.path().join("o.idx")), &opts, &mut |_| {}) {
        Ok((_, r)) => eprintln!("budget {budget}: built, index {} bytes", r.index_bytes),
        Err(e) => eprintln!("budget {budget}: refused: {e}"),
    }
}

/// One cell of `labels` labels and `boxes` boxes, written as GDSII.
fn label_heavy_gds(labels: i64, boxes: i64) -> Vec<u8> {
    let mut elements: Vec<GdsElement> = (0..boxes)
        .map(|i| gds_rect(1, i * 1000, 0, i * 1000 + 500, 500))
        .collect();
    elements.extend((0..labels).map(|i| {
        GdsElement::Text(GdsText {
            layer: 2,
            texttype: 0,
            strans: Strans::default(),
            origin: Point::new(i % 300 * 3, i / 300 * 3),
            string: format!("N{i}"),
            presentation: 0,
            properties: vec![],
        })
    }));
    library_bytes(&gds_lib(vec![("TOP", elements)])).unwrap()
}

#[test]
fn a_cell_of_mostly_labels_is_tiled() {
    let bytes = label_heavy_gds(3_000, 10);
    let opts = IndexOptions {
        tile_threshold_shapes: 1_000,
        ..IndexOptions::default()
    };
    let b = build_bytes(&bytes, &opts).unwrap();
    // Ten shape records are under the threshold; the labels take the cell over it.
    assert_eq!(b.report.tiled_cells, 1);
    // A cell of a few labels is not.
    let few = build_bytes(&label_heavy_gds(30, 10), &opts).unwrap();
    assert_eq!(few.report.tiled_cells, 0);
    // The tiled and the untiled index draw the same labels.
    let whole = IndexOptions {
        tile_threshold_shapes: u64::MAX,
        ..IndexOptions::default()
    };
    let untiled = build_bytes(&bytes, &whole).unwrap();
    assert_eq!(untiled.report.tiled_cells, 0);
    let count = |b: &Built| {
        let top = b.idx.cell_by_name("TOP").unwrap();
        b.idx
            .query(
                &Query::flat(top),
                &QueryOptions::default(),
                &mut |_: QueryEvent| Control::Continue,
            )
            .unwrap()
            .texts
    };
    assert_eq!(count(&b), 3_000);
    assert_eq!(count(&untiled), 3_000);
}

/// A staircase boundary of `points` vertices, so a cell can hold few records and a great deal of
/// geometry. `pitch` keeps the cells apart.
fn fat_boundary(layer: u16, x: i64, y: i64, points: i64) -> GdsElement {
    let mut pts = Vec::new();
    for i in 0..points / 2 {
        pts.push(Point::new(x + i * 2, y + i * 2));
        pts.push(Point::new(x + i * 2 + 1, y + i * 2));
    }
    for i in (0..points / 2).rev() {
        pts.push(Point::new(x + i * 2 + 1, y + i * 2 + 40));
    }
    GdsElement::Boundary(Boundary {
        layer,
        datatype: 0,
        points: pts,
        properties: vec![],
    })
}

fn fat_gds(shapes: i64, points: i64) -> Vec<u8> {
    let elements = (0..shapes)
        .map(|i| fat_boundary(1, 4_000 * (i % 20), 4_000 * (i / 20), points))
        .collect();
    library_bytes(&gds_lib(vec![("TOP", elements)])).unwrap()
}

/// A cell is tiled for what it **holds** and not only for how many things it holds.
///
/// This is the sibling of `a_cell_of_mostly_labels_is_tiled` and its reasoning is the one that
/// test's own comment gives: a cell no query can read a part of is read whole by every query. The
/// quantity that makes that expensive is bytes, and a record count sees it only for records of a
/// fixed size. Two hundred staircase polygons of two thousand points each are two hundred records - under any
/// record threshold there is - and more than a megabyte of tile bytes, so a query wanting one
/// corner of the cell read all of it.
#[test]
fn a_cell_of_few_but_enormous_polygons_is_tiled() {
    let opts = IndexOptions {
        // Above the record threshold's reach on purpose: these cells have forty records.
        tile_threshold_bytes: 1 << 19,
        ..IndexOptions::default()
    };
    let fat = build_bytes(&fat_gds(200, 2_000), &opts).unwrap();
    assert_eq!(
        fat.report.tiled_cells, 1,
        "two hundred records holding more than the byte threshold must be tiled"
    );
    // The same two hundred records holding little are not: the threshold is what it holds, so a cell
    // that is cheap to read whole keeps being read whole.
    let thin = build_bytes(&fat_gds(200, 10), &opts).unwrap();
    assert_eq!(thin.report.tiled_cells, 0);

    // And the consequence, which is the reason for the decision rather than a restatement of it:
    // a query over one corner must not pay for the whole cell. Asserted in bytes read, which is
    // what the cost is, and against the same question asked of the whole cell.
    let top = fat.idx.cell_by_name("TOP").unwrap();
    let whole = fat.idx.cell(top).unwrap().bbox.unwrap();
    let corner = Rect {
        min: whole.min,
        max: Point::new(whole.min.x + 400, whole.min.y + 400),
    };
    let read = |region: Rect| {
        let q = Query {
            region: Some(region),
            ..Query::flat(top)
        };
        let stats = fat
            .idx
            .query(&q, &QueryOptions::default(), &mut |_| Control::Continue)
            .unwrap();
        stats.tile_bytes + stats.source_cells_read
    };
    // At most half, and measured at 384,273 bytes against 1,200,872 - a factor of 3.1. The
    // ceiling on that factor is the cell's raw bytes over `leaf_target_raw_bytes`, since one leaf
    // is the least a query can read: this cell is about 1.2 MB of tile bytes and a leaf is sized
    // for 256 KiB, so about five leaves is all there is to win. The assertion is therefore on the
    // requirement - a corner must not pay for the whole cell - and not on the measured factor,
    // which belongs to the fixture's size rather than to the rule.
    let (part, all) = (read(corner), read(whole));
    assert!(
        part * 2 <= all,
        "a corner read {part} where the whole cell read {all}; a tiled cell must let a query pay \
         for the part it asked about"
    );
}

/// Strict OASIS with a cell `BIG` of `labels` labels cycling through `distinct` strings (and ten
/// boxes), and a cell `SMALL` of `small` labels of strings of its own.
fn strict_labels(labels: u64, distinct: u64, small: u64) -> Vec<u8> {
    let text = |string: String, i: u64| {
        Element::Text(OasisText {
            string: NameRef::Name(string),
            layer: 2,
            texttype: 0,
            at: Point::new((i % 300) as i64 * 3, (i / 300) as i64 * 3),
            repetition: None,
            properties: vec![],
        })
    };
    let mut big: Vec<Element> = (0..10)
        .map(|i| oasis_rect(i * 1000, 0, 500, 500, None))
        .collect();
    big.extend((0..labels).map(|i| text(format!("NET{}", i % distinct), i)));
    let small: Vec<Element> = (0..small).map(|i| text(format!("PIN{i}"), i)).collect();
    oasis_bytes_of(
        &oasis_library(vec![oasis_cell("BIG", big), oasis_cell("SMALL", small)]),
        true,
        false,
    )
}

fn text_table_len(b: &Built) -> usize {
    let bytes = fs::read(b.dir.path().join("layout.bin.rctidx")).unwrap();
    sections(&bytes)[&section::TEXT_TABLE].1
}

/// The tables a build reports are the tables it wrote: the report of the index opened fresh
/// afterwards, which measures the sections, gives the same count.
#[test]
fn a_build_and_a_fresh_open_report_the_same_tables() {
    let bytes = strict_labels(1_000, 40, 3);
    let b = build_bytes(&bytes, &IndexOptions::default()).unwrap();
    assert_eq!(b.report.reason, BuildReason::Missing);
    let src = b.dir.path().join("layout.bin");
    let (_, fresh) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(fresh.reason, BuildReason::Fresh);
    assert_eq!(b.report.tables_bytes, fresh.tables_bytes);
}

#[test]
fn a_strict_file_keeps_the_text_table_entries_a_reader_needs() {
    let bytes = strict_labels(100_000, 400, 3);
    let b = build_bytes(&bytes, &IndexOptions::default()).unwrap();
    // BIG is tiled and names its strings by id; SMALL is read from the source and looks its
    // three strings up by number, so those are the only table entries.
    assert_eq!(b.report.tiled_cells, 1);
    // The tables the report counts include the strings and the text table.
    let index = fs::read(b.dir.path().join("layout.bin.rctidx")).unwrap();
    let strings = sections(&index)[&section::STRINGS].1 as u64;
    assert!(strings > 400 * 4, "{strings}");
    assert!(b.report.tables_bytes >= strings + text_table_len(&b) as u64);
    assert!(b.report.tables_ratio > 0.0);
    assert_eq!(
        text_table_len(&b),
        3 * size_of::<rectilis_index::format::TextTableRecord>()
    );
    let texts = |name: &str| {
        let mut got = Vec::new();
        let id = b.idx.cell_by_name(name).unwrap();
        b.idx
            .query(
                &Query::flat(id),
                &QueryOptions::default(),
                &mut |e: QueryEvent| {
                    if let QueryEvent::Texts(v) = e {
                        got.extend(v.into_iter().map(|t| t.string));
                    }
                    Control::Continue
                },
            )
            .unwrap();
        got.sort();
        got
    };
    assert_eq!(texts("SMALL"), ["PIN0", "PIN1", "PIN2"]);
    let big = texts("BIG");
    assert_eq!(big.len(), 100_000);
    assert_eq!(
        big.iter().collect::<std::collections::BTreeSet<_>>().len(),
        400
    );
    // With the tiles off, every label is read by number and every entry is needed.
    let all = IndexOptions {
        tile_threshold_shapes: u64::MAX,
        ..IndexOptions::default()
    };
    let untiled = build_bytes(&bytes, &all).unwrap();
    assert_eq!(untiled.report.tiled_cells, 0);
    assert_eq!(
        text_table_len(&untiled),
        (400 + 3) * size_of::<rectilis_index::format::TextTableRecord>()
    );
}

#[test]
fn tables_that_do_not_fit_the_budget_are_refused_with_the_need() {
    // 60,000 empty structures: a few hundred bytes of tables each, far over the floor a small
    // budget is given.
    let names: Vec<String> = (0..60_000).map(|i| format!("C{i:06}")).collect();
    let lib = gds_lib(names.iter().map(|n| (n.as_str(), vec![])).collect());
    let bytes = library_bytes(&lib).unwrap();
    let small = IndexOptions {
        memory_budget: 16 << 20,
        ..IndexOptions::default()
    };
    match build_bytes(&bytes, &small) {
        Err(IndexError::TablesOverBudget {
            what,
            more_than,
            need,
            limit,
            budget,
            suggested,
        }) => {
            assert_eq!(what, "cell tables");
            assert_eq!(budget, 16 << 20);
            assert!(need > limit && limit >= 12 << 20, "{need} {limit}");
            // The figure asked for is enough: three quarters of it covers the need.
            assert!(suggested / 4 * 3 >= need, "{suggested} for {need}");
            assert!(!more_than);
            let text = IndexError::TablesOverBudget {
                what,
                more_than,
                need,
                limit,
                budget,
                suggested,
            }
            .to_string();
            assert!(text.contains(&need.to_string()) && text.contains(&suggested.to_string()));
        }
        other => panic!("{:?}", other.map(|b| b.report)),
    }
    let enough = IndexOptions {
        memory_budget: 256 << 20,
        ..IndexOptions::default()
    };
    let b = build_bytes(&bytes, &enough).unwrap();
    assert_eq!(b.idx.cell_count(), 60_000);
    // What the build charged is on the report, and within what the budget allows.
    assert!(b.report.table_memory_bytes > 60_000 * 256);
    assert!(b.report.table_memory_bytes <= (256 << 20) / 4 * 3);
}

/// A gzip-wrapped file is inflated whole, so it may not inflate to more than an eighth of the
/// budget, however well it compresses.
#[test]
fn a_gzip_file_is_inflated_within_a_share_of_the_budget() {
    let rects: Vec<Element> = (0..150_000)
        .map(|i| oasis_rect(i % 1000 * 20, i / 1000 * 20, 10, 10, None))
        .collect();
    let plain = oasis_bytes_of(&oasis_library(vec![oasis_cell("TOP", rects)]), false, false);
    assert!(plain.len() > 1 << 20, "{}", plain.len());
    let gz = gzip(&plain, flate2::Compression::default());
    // The compressed file is under the old limit of an eighth of the budget.
    assert!(gz.len() < 1 << 20, "{}", gz.len());
    let tight = IndexOptions {
        memory_budget: 8 << 20,
        ..IndexOptions::default()
    };
    match build_bytes(&gz, &tight) {
        Err(IndexError::Unsupported(m)) => {
            assert!(m.contains("inflates to more than 1048576 bytes"), "{m}");
        }
        other => panic!("{:?}", other.map(|b| b.report)),
    }
    let roomy = IndexOptions {
        memory_budget: 64 << 20,
        ..IndexOptions::default()
    };
    let b = build_bytes(&gz, &roomy).unwrap();
    assert!(b.report.gzip);
    assert_eq!(b.report.instances, 0);
}

/// 640 cells in ten chunks of 64; the first of each chunk has `labels` distinct labels and
/// nothing else.
fn label_race_gds(labels: i64) -> Vec<u8> {
    let names: Vec<String> = (0..640).map(|i| format!("C{i:04}")).collect();
    let structures = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let elements = if i % 64 == 0 {
                (0..labels)
                    .map(|k| {
                        GdsElement::Text(GdsText {
                            layer: 2,
                            texttype: 0,
                            strans: Strans::default(),
                            origin: Point::new(k, i as i64),
                            string: format!("L{i}_{k}"),
                            presentation: 0,
                            properties: vec![],
                        })
                    })
                    .collect()
            } else {
                vec![]
            };
            (n.as_str(), elements)
        })
        .collect();
    library_bytes(&gds_lib(structures)).unwrap()
}

fn built_sections(bytes: &[u8], opts: &IndexOptions) -> Result<Vec<(u32, Vec<u8>)>, IndexError> {
    let b = build_bytes(bytes, opts)?;
    let index = fs::read(b.dir.path().join("layout.bin.rctidx")).unwrap();
    let mut v: Vec<(u32, Vec<u8>)> = sections(&index)
        .into_iter()
        .filter(|(k, _)| *k != section::META)
        .map(|(k, (at, len))| (k, index[at..at + len].to_vec()))
        .collect();
    v.sort();
    Ok(v)
}

/// The label sets of cells being scanned are held by the workers at once. Whether a build is
/// refused must not depend on how many there are: workers whose sets would not fit wait.
#[test]
fn refusal_for_label_sets_does_not_depend_on_the_thread_count() {
    let small = IndexOptions {
        memory_budget: 16 << 20,
        tile_threshold_shapes: 100_000,
        ..IndexOptions::default()
    };
    // Each set takes about 4 MB; ten at once would pass the 16 MiB the tables are given.
    let bytes = label_race_gds(30_000);
    let mut first = None;
    for threads in [1, 2, 4, 10, 64] {
        let opts = IndexOptions {
            threads,
            ..small.clone()
        };
        let got =
            built_sections(&bytes, &opts).unwrap_or_else(|e| panic!("{threads} threads: {e}"));
        match &first {
            None => first = Some(got),
            Some(f) => assert!(f == &got, "{threads} threads: the index differs"),
        }
    }
    // One set that cannot fit beside the kept charges is refused, at every thread count, and
    // says so as "more than" the limit with twice the budget as the way out.
    let big = label_race_gds(200_000);
    for threads in [1, 4, 10] {
        let opts = IndexOptions {
            threads,
            tile_threshold_shapes: 1_000_000,
            ..small.clone()
        };
        match build_bytes(&big, &opts) {
            Err(IndexError::TablesOverBudget {
                what,
                more_than,
                suggested,
                budget,
                ..
            }) => {
                assert_eq!(what, "label strings", "{threads} threads");
                assert!(more_than);
                assert_eq!(suggested, 2 * budget);
            }
            other => panic!("{threads} threads: {:?}", other.map(|b| b.report)),
        }
    }
}
