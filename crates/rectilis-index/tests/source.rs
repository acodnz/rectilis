// SPDX-License-Identifier: MIT OR Apache-2.0
//! The source adapters: both formats arrive as one event stream, and that stream flattens to what
//! the M1 readers produce.
use std::collections::HashMap;
use std::io::Write;

use rectilis_fixtures::{
    Exactness, cases, library_bytes, oasis_bytes, oasis_cases, oasis_raw_cases, random_library,
    random_top,
};
use rectilis_gds::{
    Boundary, Element as GdsElement, FlatLayout, FlattenOptions, Library, Node, Sref, Strans,
    Structure, Text as GdsText, flatten, scan_structures,
};
use rectilis_geom::{Point, Polygon};
use rectilis_index::IndexError;
use rectilis_index::format::SourceKind;
use rectilis_index::model::{Geometry, Placement, Rep};
use rectilis_index::source::{CellName, CellReadInfo, ScanTables, Source, SourceEvent};
use rectilis_oasis::{
    Cell, ConvertOptions, Element, NameMode, NameRef, OasisLibrary, ReadOptions, Rectangle,
    Validation, WriteOptions, XGeometry, parse_oasis, to_gds_library, write_oasis,
};

/// One cell as the events delivered it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Collected {
    name: Option<CellName>,
    start: u64,
    end: Option<u64>,
    events: Vec<SourceEvent>,
}

/// Groups events by cell; a stray event outside a cell is a failure.
fn collect(events: &[SourceEvent]) -> Vec<Collected> {
    let mut cells: Vec<Collected> = Vec::new();
    let mut open = false;
    for e in events {
        match e {
            SourceEvent::CellStart { name, offset } => {
                assert!(!open, "CellStart inside a cell");
                open = true;
                cells.push(Collected {
                    name: Some(name.clone()),
                    start: *offset,
                    ..Collected::default()
                });
            }
            SourceEvent::CellEnd { end } => {
                assert!(open, "CellEnd outside a cell");
                open = false;
                cells.last_mut().unwrap().end = Some(*end);
            }
            other => {
                assert!(open, "{other:?} outside a cell");
                cells.last_mut().unwrap().events.push(other.clone());
            }
        }
    }
    assert!(!open, "the last cell never ended");
    cells
}

fn scan_all(source: &Source) -> Result<(Vec<SourceEvent>, ScanTables), IndexError> {
    let mut events = Vec::new();
    let tables = source.scan(&mut |e| {
        events.push(e);
        Ok(())
    })?;
    Ok((events, tables))
}

fn read_cell_events(
    source: &Source,
    name: &str,
    range: std::ops::Range<u64>,
) -> Result<Vec<SourceEvent>, IndexError> {
    Ok(read_cell_info(source, name, range)?.0)
}

fn read_cell_info(
    source: &Source,
    name: &str,
    range: std::ops::Range<u64>,
) -> Result<(Vec<SourceEvent>, CellReadInfo), IndexError> {
    let mut events = Vec::new();
    let info = source.read_cell(name, range, &mut |e| {
        events.push(e);
        Ok(())
    })?;
    Ok((events, info))
}

/// The offsets of copy `(i, j)` of a repetition, or just the origin.
fn offsets(rep: &Option<Rep>) -> Vec<Point> {
    match rep {
        None => vec![Point::new(0, 0)],
        Some(Rep::Explicit(v)) => v.clone(),
        Some(Rep::Grid {
            cols,
            rows,
            col_step,
            row_step,
        }) => {
            let mut v = Vec::new();
            for j in 0..*rows as i64 {
                for i in 0..*cols as i64 {
                    v.push(Point::new(
                        i * col_step.x + j * row_step.x,
                        i * col_step.y + j * row_step.y,
                    ));
                }
            }
            v
        }
    }
}

fn shift(p: Point, o: Point) -> Point {
    Point::new(p.x + o.x, p.y + o.y)
}

/// Resolves the names a scan left as numbers.
struct Names {
    cells: HashMap<u64, String>,
    texts: HashMap<u64, String>,
}

impl Names {
    fn new(t: &ScanTables) -> Names {
        Names {
            cells: t.cells.iter().map(|(n, k)| (*k, n.clone())).collect(),
            texts: t.texts.iter().cloned().collect(),
        }
    }
    fn cell(&self, n: &CellName) -> String {
        match n {
            CellName::Name(s) => s.clone(),
            CellName::Number(k) => self.cells[k].clone(),
        }
    }
    fn text(&self, n: &CellName) -> String {
        match n {
            CellName::Name(s) => s.clone(),
            CellName::Number(k) => self.texts[k].clone(),
        }
    }
}

/// Expands collected cells into a GDSII library: rectangles and polygons become boundaries and
/// every repetition becomes one element per copy.
fn expand(cells: &[Collected], names: &Names) -> Library {
    let mut structures = Vec::new();
    for c in cells {
        let mut elements = Vec::new();
        for e in &c.events {
            match e {
                SourceEvent::Shape(s) => {
                    let base: Vec<Point> = match &s.geometry {
                        Geometry::Rect(r) => vec![
                            r.min,
                            Point::new(r.max.x, r.min.y),
                            r.max,
                            Point::new(r.min.x, r.max.y),
                        ],
                        Geometry::Polygon(p) => p.clone(),
                    };
                    for o in offsets(&s.rep) {
                        elements.push(GdsElement::Boundary(Boundary {
                            layer: s.key.layer as u16,
                            datatype: s.key.datatype as u16,
                            points: base.iter().map(|&p| shift(p, o)).collect(),
                            properties: vec![],
                        }));
                    }
                }
                SourceEvent::Text(t) => {
                    for o in offsets(&t.rep) {
                        elements.push(GdsElement::Text(GdsText {
                            layer: t.key.layer as u16,
                            texttype: t.key.datatype as u16,
                            string: names.text(&t.string),
                            origin: shift(t.at, o),
                            strans: Strans::default(),
                            presentation: 0,
                            properties: vec![],
                        }));
                    }
                }
                SourceEvent::Instance(i) => {
                    let Placement {
                        at,
                        mirror_x,
                        angle_deg,
                        magnification,
                    } = i.placement;
                    for o in offsets(&i.rep) {
                        elements.push(GdsElement::Sref(Sref {
                            sname: names.cell(&i.child),
                            strans: Strans {
                                reflect_x: mirror_x,
                                abs_mag: false,
                                abs_angle: false,
                                mag: magnification,
                                angle_deg,
                            },
                            origin: shift(at, o),
                            properties: vec![],
                        }));
                    }
                }
                // Properties are not geometry; tests/properties.rs reads them back.
                SourceEvent::Properties { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        structures.push(Structure {
            name: names.cell(c.name.as_ref().unwrap()),
            elements,
        });
    }
    Library {
        name: "T".into(),
        user_units_per_dbu: 1.0,
        meters_per_dbu: 1e-9,
        structures,
    }
}

fn canonical(points: &[Point]) -> Vec<(i64, i64)> {
    let mut poly = Polygon {
        points: points.to_vec(),
    };
    if poly.points.len() > 1 && poly.points.first() == poly.points.last() {
        poly.points.pop();
    }
    if poly.area2() < 0 {
        poly.points.reverse();
    }
    let mut v: Vec<(i64, i64)> = poly.points.iter().map(|p| (p.x, p.y)).collect();
    if let Some(start) = (0..v.len()).min_by_key(|&i| v[i]) {
        v.rotate_left(start);
    }
    v
}

fn texts(f: &FlatLayout) -> Vec<(u16, u16, String, i64, i64)> {
    let mut t: Vec<_> = f
        .texts
        .iter()
        .map(|t| {
            (
                t.layer,
                t.texttype,
                t.string.clone(),
                t.origin.x,
                t.origin.y,
            )
        })
        .collect();
    t.sort();
    t
}

/// Compares two flat layouts by the Exact or Approx rule; the first difference is returned.
fn differ(expected: &FlatLayout, actual: &FlatLayout, exactness: Exactness) -> Option<String> {
    if texts(expected) != texts(actual) {
        return Some("texts differ".into());
    }
    let layers = |f: &FlatLayout| -> Vec<(u16, u16)> {
        f.shapes
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, _)| *k)
            .collect()
    };
    if layers(expected) != layers(actual) {
        return Some(format!(
            "layers differ: {:?} vs {:?}",
            layers(expected),
            layers(actual)
        ));
    }
    for key in layers(expected) {
        let (a, b) = (&expected.shapes[&key], &actual.shapes[&key]);
        match exactness {
            Exactness::Exact => {
                let sorted = |v: &[Polygon]| {
                    let mut c: Vec<_> = v.iter().map(|p| canonical(&p.points)).collect();
                    c.sort();
                    c
                };
                if sorted(a) != sorted(b) {
                    return Some(format!("polygons differ on layer {key:?}"));
                }
            }
            Exactness::Approx => {
                let area = |v: &[Polygon]| v.iter().map(|p| p.area2()).sum::<i128>().abs();
                let perimeter = |v: &[Polygon]| v.iter().map(|p| p.perimeter2()).sum::<u128>();
                let slack = 2 * perimeter(a).max(perimeter(b)) as i128;
                if (area(a) - area(b)).abs() > slack {
                    return Some(format!("area differs on layer {key:?}"));
                }
                let bbox = |v: &[Polygon]| {
                    rectilis_geom::Rect::bounding(v.iter().flat_map(|p| p.points.iter().copied()))
                };
                let (ba, bb) = (bbox(a).unwrap(), bbox(b).unwrap());
                let close = |p: Point, q: Point| p.x.abs_diff(q.x) <= 2 && p.y.abs_diff(q.y) <= 2;
                if !close(ba.min, bb.min) || !close(ba.max, bb.max) {
                    return Some(format!("bounding box differs on layer {key:?}"));
                }
            }
        }
    }
    None
}

fn gds_check(name: &str, lib: &Library, top: &str, exactness: Exactness) {
    let bytes = library_bytes(lib).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(source.kind(), SourceKind::Gds);
    let (events, tables) = scan_all(&source).unwrap_or_else(|e| panic!("{name}: {e}"));
    let rebuilt = expand(&collect(&events), &Names::new(&tables));
    let opts = FlattenOptions::default();
    let want = flatten(lib, top, &opts).unwrap();
    let got = flatten(&rebuilt, top, &opts).unwrap();
    if let Some(d) = differ(&want, &got, exactness) {
        panic!("{name}: {d}");
    }
}

#[test]
fn gds_scan_matches_flatten() {
    for case in cases() {
        if matches!(case.name, "duplicate_structure_names" | "strans_abs_flags") {
            continue;
        }
        gds_check(case.name, &case.library, &case.top, case.exactness);
    }
    for seed in 0..20 {
        let lib = random_library(seed);
        gds_check(
            &format!("random_{seed}"),
            &lib,
            &random_top(&lib),
            Exactness::Exact,
        );
    }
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
fn oasis_scan_matches_convert() {
    let mut checked = 0;
    let mut cblock_files = 0;
    for case in oasis_cases() {
        for names in [
            NameMode::Inline,
            NameMode::ImplicitNumbers,
            NameMode::ExplicitNumbers,
        ] {
            for strict in [false, true] {
                for cblocks in [false, true] {
                    let mut bytes = Vec::new();
                    let opts = write_options(names, strict, cblocks);
                    if write_oasis(&case.library, &opts, &mut bytes).is_err() {
                        continue;
                    }
                    let label =
                        format!("{} {names:?} strict={strict} cblocks={cblocks}", case.name);
                    let parsed = parse_oasis(&bytes, &ReadOptions::default()).unwrap();
                    let lib = to_gds_library(&parsed, &ConvertOptions::default()).unwrap();
                    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
                    assert_eq!(source.kind(), SourceKind::Oasis);
                    let (events, tables) =
                        scan_all(&source).unwrap_or_else(|e| panic!("{label}: {e}"));
                    assert_eq!(tables.cblock_seen, cblocks, "{label}");
                    cblock_files += usize::from(cblocks);
                    assert_eq!(tables.meters_per_dbu, 1e-6 / case.library.unit, "{label}");
                    assert_eq!(
                        tables.user_units_per_dbu,
                        1.0 / case.library.unit,
                        "{label}"
                    );
                    let rebuilt = expand(&collect(&events), &Names::new(&tables));
                    let fo = FlattenOptions::default();
                    let want = flatten(&lib, &case.top, &fo).unwrap();
                    let got = flatten(&rebuilt, &case.top, &fo).unwrap();
                    if let Some(d) = differ(&want, &got, case.exactness) {
                        panic!("{label}: {d}");
                    }
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 100, "only {checked} combinations ran");
    assert!(cblock_files > 30);
}

fn rect(x: i64) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(x, 0),
        width: 10,
        height: 10,
        repetition: None,
        properties: vec![],
    })
}

fn place(name: &str) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: NameRef::Name(name.into()),
        at: Point::new(5, 5),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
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

/// TOP places SUB (defined) and EXT (defined nowhere).
fn small_lib() -> OasisLibrary {
    library(vec![
        cell("TOP", vec![rect(0), place("SUB"), place("EXT")]),
        cell("SUB", vec![rect(20), rect(40)]),
    ])
}

fn strict_bytes(cblocks: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let opts = write_options(NameMode::ExplicitNumbers, true, cblocks);
    write_oasis(&small_lib(), &opts, &mut bytes).unwrap();
    bytes
}

#[test]
fn strict_cells_lists_every_cell_with_its_offset() {
    for cblocks in [false, true] {
        let bytes = strict_bytes(cblocks);
        let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
        let listed = source.strict_cells().unwrap().expect("strict");
        let names: Vec<_> = listed.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["TOP", "SUB", "EXT"]);
        assert_eq!(listed[2].1, None, "EXT is referenced but not defined");

        let (events, tables) = scan_all(&source).unwrap();
        let by_name = Names::new(&tables);
        let scanned = collect(&events);
        assert_eq!(scanned.len(), 2);
        for (name, offset) in &listed {
            let Some(offset) = offset else { continue };
            let want = scanned
                .iter()
                .find(|c| by_name.cell(c.name.as_ref().unwrap()) == *name)
                .unwrap();
            assert_eq!(want.start, *offset, "{name}");
            let got = read_cell_events(&source, name, *offset..*offset).unwrap();
            let mut expected = vec![SourceEvent::CellStart {
                name: want.name.clone().unwrap(),
                offset: want.start,
            }];
            expected.extend(want.events.iter().cloned());
            expected.push(SourceEvent::CellEnd {
                end: want.end.unwrap(),
            });
            assert_eq!(got, expected, "{name}, cblocks={cblocks}");
        }
        // The wrong name at a real offset is refused.
        let (_, offset) = &listed[0];
        let at = offset.unwrap();
        assert!(read_cell_events(&source, "SUB", at..at).is_err());
    }
}

#[test]
fn read_cell_of_a_non_strict_file_needs_no_scan() {
    let mut bytes = Vec::new();
    let opts = write_options(NameMode::Inline, false, false);
    write_oasis(&small_lib(), &opts, &mut bytes).unwrap();
    let scanned = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let mut starts = Vec::new();
    scanned
        .scan(&mut |e| {
            if let SourceEvent::CellStart { name, offset } = e {
                starts.push((name, offset));
            }
            Ok(())
        })
        .unwrap();
    // A fresh source has seen no scan and has no tables.
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(source.strict_cells().unwrap(), None);
    assert!(source.tables().unwrap().is_none());
    for (name, offset) in &starts {
        let CellName::Name(name) = name else {
            panic!("inline names")
        };
        let got = read_cell_events(&source, name, *offset..*offset).unwrap();
        assert!(matches!(got.first(), Some(SourceEvent::CellStart { .. })));
        assert!(matches!(got.last(), Some(SourceEvent::CellEnd { .. })));
    }
    // The wrong name at a real offset is refused, and so is an offset that is no cell.
    let (_, offset) = &starts[0];
    assert!(read_cell_events(&source, "NOT_THE_NAME", *offset..*offset).is_err());
    assert!(read_cell_events(&source, "TOP", 20..20).is_err());
}

fn assert_sync<T: Sync>() {}

#[test]
fn source_is_sync() {
    assert_sync::<Source>();
}

/// Events with every reference number replaced by the name it stands for.
fn resolved(events: &[SourceEvent], names: &Names) -> Vec<SourceEvent> {
    events
        .iter()
        .map(|e| match e {
            SourceEvent::CellStart { name, offset } => SourceEvent::CellStart {
                name: CellName::Name(names.cell(name)),
                offset: *offset,
            },
            SourceEvent::Text(t) => {
                let mut t = t.clone();
                t.string = CellName::Name(names.text(&t.string));
                SourceEvent::Text(t)
            }
            SourceEvent::Instance(i) => {
                let mut i = i.clone();
                i.child = CellName::Name(names.cell(&i.child));
                SourceEvent::Instance(i)
            }
            other => other.clone(),
        })
        .collect()
}

#[test]
fn strict_tables_resolve_numbers_without_a_scan() {
    let mut checked = 0;
    for case in oasis_cases() {
        for names in [NameMode::ImplicitNumbers, NameMode::ExplicitNumbers] {
            for cblocks in [false, true] {
                let mut bytes = Vec::new();
                let opts = write_options(names, true, cblocks);
                if write_oasis(&case.library, &opts, &mut bytes).is_err() {
                    continue;
                }
                let label = format!("{} {names:?} cblocks={cblocks}", case.name);
                let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
                let (events, scanned) = scan_all(&source).unwrap();
                let strict = source.tables().unwrap().expect("strict");
                let sorted = |mut v: Vec<(String, u64)>| {
                    v.sort();
                    v
                };
                assert_eq!(
                    sorted(strict.cells.clone()),
                    sorted(scanned.cells.clone()),
                    "{label}"
                );
                let mut a = strict.texts.clone();
                let mut b = scanned.texts.clone();
                a.sort();
                b.sort();
                assert_eq!(a, b, "{label}");
                assert_eq!(strict.layer_names, scanned.layer_names, "{label}");
                assert_eq!(strict.meters_per_dbu, scanned.meters_per_dbu, "{label}");
                assert_eq!(
                    strict.user_units_per_dbu, scanned.user_units_per_dbu,
                    "{label}"
                );
                let (scan_names, strict_names) = (Names::new(&scanned), Names::new(&strict));
                let by_scan = collect(&events);
                for (name, offset) in source.strict_cells().unwrap().unwrap() {
                    let Some(offset) = offset else { continue };
                    let want = by_scan
                        .iter()
                        .find(|c| scan_names.cell(c.name.as_ref().unwrap()) == name)
                        .unwrap();
                    let mut all = vec![SourceEvent::CellStart {
                        name: want.name.clone().unwrap(),
                        offset: want.start,
                    }];
                    all.extend(want.events.iter().cloned());
                    all.push(SourceEvent::CellEnd {
                        end: want.end.unwrap(),
                    });
                    let got = read_cell_events(&source, &name, offset..offset).unwrap();
                    assert_eq!(
                        resolved(&got, &strict_names),
                        resolved(&all, &scan_names),
                        "{label}: {name}"
                    );
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 100, "{checked}");
}

#[test]
fn non_strict_cells_reread_after_the_scan() {
    let mut checked = 0;
    for case in oasis_cases() {
        for names in [
            NameMode::Inline,
            NameMode::ImplicitNumbers,
            NameMode::ExplicitNumbers,
        ] {
            for cblocks in [false, true] {
                let mut bytes = Vec::new();
                let opts = write_options(names, false, cblocks);
                if write_oasis(&case.library, &opts, &mut bytes).is_err() {
                    continue;
                }
                let label = format!("{} {names:?} cblocks={cblocks}", case.name);
                let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
                let (events, tables) = scan_all(&source).unwrap();
                let by_name = Names::new(&tables);
                for c in collect(&events) {
                    let name = by_name.cell(c.name.as_ref().unwrap());
                    let mut want = vec![SourceEvent::CellStart {
                        name: c.name.clone().unwrap(),
                        offset: c.start,
                    }];
                    want.extend(c.events.iter().cloned());
                    want.push(SourceEvent::CellEnd {
                        end: c.end.unwrap(),
                    });
                    let got = read_cell_events(&source, &name, c.start..c.end.unwrap())
                        .unwrap_or_else(|e| panic!("{label}: {name}: {e}"));
                    assert_eq!(got, want, "{label}: {name}");
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 100, "{checked}");
}

/// The cell `index` of a plain file, as the byte range the scan recorded.
fn plain_file_with_cells() -> (Vec<u8>, Vec<Collected>) {
    let mut bytes = Vec::new();
    let opts = WriteOptions {
        validation: Validation::None,
        ..write_options(NameMode::Inline, false, false)
    };
    write_oasis(&small_lib(), &opts, &mut bytes).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let (events, _) = scan_all(&source).unwrap();
    (bytes.clone(), collect(&events))
}

fn uint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let low = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

#[test]
fn a_cell_inside_a_cblock_is_refused_with_its_section() {
    let (bytes, cells) = plain_file_with_cells();
    let (start, end) = (cells[0].start as usize, cells[0].end.unwrap() as usize);
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&bytes[start..end]).unwrap();
    let packed = enc.finish().unwrap();
    let mut wrapped = bytes[..start].to_vec();
    wrapped.push(34);
    uint(&mut wrapped, 0);
    uint(&mut wrapped, (end - start) as u64);
    uint(&mut wrapped, packed.len() as u64);
    wrapped.extend(&packed);
    wrapped.extend(&bytes[end..]);
    let source = Source::open(&wrapped, &ReadOptions::default()).unwrap();
    let err = scan_all(&source).unwrap_err().to_string();
    assert!(err.contains("35.4"), "{err}");
}

#[test]
fn xelement_inside_a_cell_is_counted_on_every_path() {
    let (bytes, cells) = plain_file_with_cells();
    let at = cells[0].end.unwrap() as usize;
    // XELEMENT (§33): record 32, attribute 0, a one-byte string.
    let mut with = bytes[..at].to_vec();
    with.extend([32, 0, 1, 0]);
    with.extend(&bytes[at..]);
    let source = Source::open(&with, &ReadOptions::default()).unwrap();
    let (events, tables) = scan_all(&source).unwrap();
    assert_eq!(tables.skipped.extensions, 1);
    let top = &collect(&events)[0];
    let (_, info) = read_cell_info(&source, "TOP", top.start..top.end.unwrap()).unwrap();
    assert_eq!(info.skipped.extensions, 1);
}

#[test]
fn read_cell_reports_what_it_skipped() {
    // GDSII.
    let lib = skip_gds_library();
    let bytes = library_bytes(&lib).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let span = source.gds_spans().unwrap().unwrap().remove(0);
    let (events, info) = read_cell_info(&source, "TOP", span.range).unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!((info.skipped.nodes, info.skipped.degenerate_shapes), (1, 1));
    assert!(!info.cblock_seen);
    // Strict OASIS.
    let lib = library(vec![cell(
        "TOP",
        vec![skip_xgeometry(), skip_two_points(), rect(0)],
    )]);
    for cblocks in [false, true] {
        let mut bytes = Vec::new();
        let opts = write_options(NameMode::ExplicitNumbers, true, cblocks);
        write_oasis(&lib, &opts, &mut bytes).unwrap();
        let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
        let (name, offset) = source.strict_cells().unwrap().unwrap().remove(0);
        let offset = offset.unwrap();
        let (_, info) = read_cell_info(&source, &name, offset..offset).unwrap();
        assert_eq!(info.skipped.xgeometry, 1);
        assert_eq!(info.skipped.degenerate_shapes, 1);
        assert_eq!(info.cblock_seen, cblocks);
    }
}

#[test]
fn units_come_from_either_format() {
    let bytes = strict_bytes(false);
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(source.units().unwrap(), (1e-6 / 1000.0, 1.0 / 1000.0));
    let case = &cases()[0];
    let bytes = library_bytes(&case.library).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let (m, u) = source.units().unwrap();
    assert_eq!(
        (m, u),
        (case.library.meters_per_dbu, case.library.user_units_per_dbu)
    );
}

#[test]
fn both_adapters_give_the_same_cells() {
    let mut converted = 0;
    for case in cases() {
        if matches!(case.name, "duplicate_structure_names" | "strans_abs_flags") {
            continue;
        }
        let Ok(oas_cells) = case
            .library
            .structures
            .iter()
            .map(|s| rectilis_oasis::cell_from_gds(s, 64))
            .collect::<Result<Vec<_>, _>>()
        else {
            continue;
        };
        let mut oas = library(oas_cells);
        oas.unit = 1.0 / case.library.user_units_per_dbu;
        let mut obytes = Vec::new();
        let opts = WriteOptions {
            validation: Validation::None,
            ..write_options(NameMode::Inline, false, false)
        };
        if write_oasis(&oas, &opts, &mut obytes).is_err() {
            continue;
        }
        let gbytes = library_bytes(&case.library).unwrap();
        let gs = Source::open(&gbytes, &ReadOptions::default()).unwrap();
        let os = Source::open(&obytes, &ReadOptions::default()).unwrap();
        let (gev, gt) = scan_all(&gs).unwrap();
        let (oev, ot) = scan_all(&os).unwrap();
        let (gc, oc) = (collect(&gev), collect(&oev));
        assert_eq!(gc.len(), oc.len(), "{}", case.name);
        let (gl, ol) = (expand(&gc, &Names::new(&gt)), expand(&oc, &Names::new(&ot)));
        for s in &case.library.structures {
            let fo = FlattenOptions::default();
            let a = flatten(&gl, &s.name, &fo).unwrap();
            let b = flatten(&ol, &s.name, &fo).unwrap();
            if let Some(d) = differ(&a, &b, case.exactness) {
                panic!("{} / {}: {d}", case.name, s.name);
            }
        }
        // The same layer keys and counts of texts and instances per cell.
        let tally = |cells: &[Collected]| -> Vec<(usize, usize)> {
            cells
                .iter()
                .map(|c| {
                    let t = c
                        .events
                        .iter()
                        .filter(|e| matches!(e, SourceEvent::Text(_)))
                        .count();
                    let i = c
                        .events
                        .iter()
                        .filter(|e| matches!(e, SourceEvent::Instance(_)))
                        .count();
                    (t, i)
                })
                .collect()
        };
        assert_eq!(tally(&gc), tally(&oc), "{}", case.name);
        converted += 1;
    }
    assert!(converted > 10, "{converted}");
}

#[test]
fn gds_spans_match_scan() {
    let case = cases()
        .into_iter()
        .find(|c| c.name != "duplicate_structure_names" && c.library.structures.len() > 1)
        .unwrap();
    let bytes = library_bytes(&case.library).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let spans = source.gds_spans().unwrap().expect("gds");
    assert_eq!(spans, scan_structures(&bytes).unwrap().1);
    assert_eq!(source.strict_cells().unwrap(), None);
    let (events, tables) = scan_all(&source).unwrap();
    let scanned = collect(&events);
    assert_eq!(scanned.len(), spans.len());
    assert!(tables.cells.is_empty());
    assert!(!tables.cblock_seen);
    for (c, span) in scanned.iter().zip(&spans) {
        assert_eq!(c.name, Some(CellName::Name(span.name.clone())));
        assert_eq!((c.start, c.end), (span.range.start, Some(span.range.end)));
        let again = read_cell_events(&source, &span.name, span.range.clone()).unwrap();
        assert_eq!(again.len(), c.events.len() + 2);
        assert_eq!(&again[1..again.len() - 1], c.events.as_slice());
    }
    // A span under another name is refused.
    let other = &spans[1];
    assert!(read_cell_events(&source, &spans[0].name, other.range.clone()).is_err());
    assert_eq!(tables.meters_per_dbu, case.library.meters_per_dbu);
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

#[test]
fn gzip_has_no_strict_cells() {
    let gz = gzip(&strict_bytes(false));
    let source = Source::open(&gz, &ReadOptions::default()).unwrap();
    assert_eq!(source.kind(), SourceKind::Oasis);
    assert_eq!(source.strict_cells().unwrap(), None);
    assert!(read_cell_events(&source, "TOP", 20..20).is_err());
    // It still scans, as a whole.
    let (events, _) = scan_all(&source).unwrap();
    assert_eq!(collect(&events).len(), 2);
    // And a budget too small for it is refused with the way out named.
    assert!(source.check_inflatable(1 << 30).is_ok());
    let err = source.check_inflatable(8).unwrap_err().to_string();
    assert!(err.contains("gunzip"), "{err}");
    // A plain file never needs the check.
    let plain = strict_bytes(false);
    let plain = Source::open(&plain, &ReadOptions::default()).unwrap();
    assert!(plain.check_inflatable(8).is_ok());
}

#[test]
fn gzip_gds_reads_as_the_stream_it_wraps() {
    let case = cases()
        .into_iter()
        .find(|c| c.name != "duplicate_structure_names" && c.library.structures.len() > 1)
        .unwrap();
    let plain = library_bytes(&case.library).unwrap();
    let gz = gzip(&plain);
    let source = Source::open(&gz, &ReadOptions::default()).unwrap();
    assert_eq!(source.kind(), SourceKind::Gds);
    assert!(source.is_gzip());
    let reference = Source::open(&plain, &ReadOptions::default()).unwrap();
    assert!(!reference.is_gzip());
    assert_eq!(source.units().unwrap(), reference.units().unwrap());
    assert_eq!(source.gds_spans().unwrap(), reference.gds_spans().unwrap());
    let (events, tables) = scan_all(&source).unwrap();
    let (expected, expected_tables) = scan_all(&reference).unwrap();
    assert_eq!(collect(&events), collect(&expected));
    assert_eq!(tables.meters_per_dbu, expected_tables.meters_per_dbu);
    // It is inflated whole, so a budget too small for it is refused with the way out named.
    assert!(source.check_inflatable(1 << 30).is_ok());
    let err = source.check_inflatable(8).unwrap_err().to_string();
    assert!(err.contains("gunzip"), "{err}");
    // Inflation stops at the reader's cap.
    let tight = ReadOptions {
        max_inflated_bytes: 64,
        ..ReadOptions::default()
    };
    let capped = Source::open(&gz, &tight).unwrap();
    let err = scan_all(&capped).unwrap_err().to_string();
    assert!(err.contains("gunzip"), "{err}");
}

#[test]
fn open_refuses_other_files() {
    for bytes in [&b""[..], b"hello, this is not a layout file", &[0u8; 64]] {
        match Source::open(bytes, &ReadOptions::default()) {
            Err(IndexError::Unsupported(m)) => assert_eq!(m, "not a GDSII or OASIS file"),
            other => panic!("{:?}", other.map(|s| s.kind())),
        }
    }
}

fn skip_gds_library() -> Library {
    Library {
        name: "T".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".into(),
            elements: vec![
                GdsElement::Node(Node {
                    layer: 1,
                    nodetype: 0,
                    points: vec![Point::new(0, 0), Point::new(5, 5)],
                    properties: vec![],
                }),
                GdsElement::Boundary(Boundary {
                    layer: 1,
                    datatype: 0,
                    points: vec![Point::new(0, 0), Point::new(10, 10)],
                    properties: vec![],
                }),
                GdsElement::Boundary(Boundary {
                    layer: 1,
                    datatype: 0,
                    points: vec![
                        Point::new(0, 0),
                        Point::new(10, 0),
                        Point::new(10, 10),
                        Point::new(0, 10),
                    ],
                    properties: vec![],
                }),
            ],
        }],
    }
}

fn skip_xgeometry() -> Element {
    Element::XGeometry(XGeometry {
        layer: 1,
        datatype: 0,
        attribute: 3,
        data: vec![1, 2, 3],
        at: Point::new(0, 0),
        repetition: None,
        properties: vec![],
    })
}

fn skip_two_points() -> Element {
    Element::Polygon(rectilis_oasis::Polygon {
        layer: 1,
        datatype: 0,
        points: vec![Point::new(0, 0), Point::new(10, 10), Point::new(0, 0)],
        repetition: None,
        properties: vec![],
    })
}

#[test]
fn scan_counts_skips() {
    // GDSII: a NODE and a two-point boundary.
    let lib = skip_gds_library();
    let bytes = library_bytes(&lib).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let (events, tables) = scan_all(&source).unwrap();
    assert_eq!(tables.skipped.nodes, 1);
    assert_eq!(tables.skipped.degenerate_shapes, 1);
    assert_eq!(tables.skipped.xgeometry, 0);
    let cells = collect(&events);
    assert_eq!(cells[0].events.len(), 1);
    let SourceEvent::Shape(s) = &cells[0].events[0] else {
        panic!()
    };
    assert!(matches!(s.geometry, Geometry::Rect(_)));

    // OASIS: an XGEOMETRY and a degenerate polygon.
    let (xg, two_points) = (skip_xgeometry(), skip_two_points());
    let olib = library(vec![cell("TOP", vec![xg, two_points, rect(0)])]);
    let mut obytes = Vec::new();
    write_oasis(
        &olib,
        &write_options(NameMode::Inline, false, false),
        &mut obytes,
    )
    .unwrap();
    let source = Source::open(&obytes, &ReadOptions::default()).unwrap();
    let (events, tables) = scan_all(&source).unwrap();
    assert_eq!(tables.skipped.xgeometry, 1);
    assert_eq!(tables.skipped.degenerate_shapes, 1);
    assert_eq!(collect(&events)[0].events.len(), 1);

    // XNAME records are extensions.
    let raw = oasis_raw_cases()
        .into_iter()
        .find(|c| c.name.contains("xname"))
        .unwrap();
    let source = Source::open(&raw.bytes, &ReadOptions::default()).unwrap();
    let (_, tables) = scan_all(&source).unwrap();
    assert!(tables.skipped.extensions > 0);
}

#[test]
fn a_cell_that_fails_part_way_never_ends() {
    // Damage a CBLOCK file in the middle of its deflate data: the scan fails, and the cell it was
    // in is never closed.
    let mut lib = small_lib();
    lib.cells[1].elements = (0..400).map(|i| rect(i * 20)).collect();
    let mut bytes = Vec::new();
    write_oasis(
        &lib,
        &write_options(NameMode::Inline, false, true),
        &mut bytes,
    )
    .unwrap();
    // Damage the middle of the deflate data and keep START and END, so the file still opens.
    let mid = bytes.len() / 2;
    bytes[mid..mid + 64].fill(0xFF);
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let mut events = Vec::new();
    let result = source.scan(&mut |e| {
        events.push(e);
        Ok(())
    });
    assert!(result.is_err());
    let shapes = events
        .iter()
        .filter(|e| matches!(e, SourceEvent::Shape(_)))
        .count();
    assert!(shapes > 0, "no elements came before the error");
    let starts = events
        .iter()
        .filter(|e| matches!(e, SourceEvent::CellStart { .. }))
        .count();
    let ends = events
        .iter()
        .filter(|e| matches!(e, SourceEvent::CellEnd { .. }))
        .count();
    assert!(starts > ends, "{starts} starts, {ends} ends");
}

#[test]
fn the_sink_can_stop_a_scan() {
    let bytes = library_bytes(&cases()[0].library).unwrap();
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    let result = source.scan(&mut |_| Err(IndexError::BudgetExceeded { what: "test" }));
    assert!(matches!(result, Err(IndexError::BudgetExceeded { .. })));
}

/// Round trip of an oasis case file through bytes, as `oasis_bytes` writes it.
#[test]
fn fixture_files_open() {
    for case in oasis_cases() {
        if let Ok(bytes) = oasis_bytes(&case) {
            let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
            assert!(scan_all(&source).is_ok(), "{}", case.name);
        }
    }
}

#[test]
fn name_tables_are_charged_to_the_model_budget() {
    let cells = (0..300)
        .map(|i| cell(&format!("CELL_{i}"), vec![rect(0)]))
        .collect();
    let mut bytes = Vec::new();
    let opts = write_options(NameMode::ExplicitNumbers, false, false);
    write_oasis(&library(cells), &opts, &mut bytes).unwrap();
    // Each record fits the budget the stream gives one item; all 300 names together do not.
    let tight = ReadOptions {
        max_model_bytes: 8 << 10,
        model_bytes_per_input_byte: 0,
        ..ReadOptions::default()
    };
    let source = Source::open(&bytes, &tight).unwrap();
    let err = scan_all(&source).unwrap_err();
    assert!(
        matches!(err, IndexError::BudgetExceeded { what } if what == "OASIS name tables"),
        "{err}"
    );
    let source = Source::open(&bytes, &ReadOptions::default()).unwrap();
    assert_eq!(scan_all(&source).unwrap().1.cells.len(), 300);
}

#[test]
fn tables_are_the_same_before_and_after_a_scan() {
    let mut lib = small_lib();
    lib.layer_names = vec![rectilis_oasis::LayerName {
        name: "METAL1".into(),
        text: false,
        layers: (1, 1),
        types: (0, 0),
    }];
    for strict in [true, false] {
        let mut bytes = Vec::new();
        let opts = write_options(NameMode::ExplicitNumbers, strict, false);
        write_oasis(&lib, &opts, &mut bytes).unwrap();
        let fresh = Source::open(&bytes, &ReadOptions::default()).unwrap();
        let scanned = Source::open(&bytes, &ReadOptions::default()).unwrap();
        let (_, scan_tables) = scan_all(&scanned).unwrap();
        assert_eq!(scan_tables.layer_names.len(), 1);
        if !strict {
            assert!(fresh.tables().unwrap().is_none());
            continue;
        }
        let a = fresh.tables().unwrap().unwrap();
        let b = scanned.tables().unwrap().unwrap();
        assert_eq!(a.layer_names, scan_tables.layer_names);
        assert_eq!(b.layer_names, a.layer_names);
        assert_eq!((&b.cells, &b.texts), (&a.cells, &a.texts));
        let (name, offset) = fresh.strict_cells().unwrap().unwrap().remove(0);
        let at = offset.unwrap();
        let x = read_cell_events(&fresh, &name, at..at).unwrap();
        let y = read_cell_events(&scanned, &name, at..at).unwrap();
        assert_eq!(x, y);
    }
}
