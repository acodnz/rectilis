// SPDX-License-Identifier: MIT OR Apache-2.0
//! `OasisStream`, `probe` and `read_strict_tables` over every OASIS fixture, written under every
//! option combination that writes: feeding the stream into `NameTables` and resolving gives what
//! `parse_oasis` gives, and each strict cell is found again through its `S_CELL_OFFSET`.
use rectilis_fixtures::{oasis_cases, oasis_raw_cases};
use rectilis_oasis::{
    CellRef, Element, LayerName, NameMode, NameRef, NameTables, OasisLibrary, OasisStream,
    Property, ReadOptions, StreamItem, Validation, WriteOptions, parse_oasis, probe,
    read_strict_tables, write_oasis,
};

type Resolved = (String, Vec<Element>, Vec<Property>);

fn resolve_element(t: &NameTables, mut e: Element) -> Element {
    match &mut e {
        Element::Placement(p) => p.cell = NameRef::Name(t.cell_name(&p.cell, 0).unwrap()),
        Element::Text(x) => x.string = NameRef::Name(t.text_string(&x.string, 0).unwrap()),
        _ => {}
    }
    for p in e.properties_mut() {
        *p = t.resolve_property(p, 0).unwrap();
    }
    e
}

/// Reads the items of `stream` into raw cells and the tables they refer to.
fn collect(
    stream: OasisStream<'_>,
    tables: &mut NameTables,
) -> Vec<(CellRef, Vec<Element>, Vec<Property>)> {
    collect_all(stream, tables, &mut Vec::new(), &mut Vec::new())
}

/// As `collect`, also keeping the file properties and the layer names.
fn collect_all(
    mut stream: OasisStream<'_>,
    tables: &mut NameTables,
    file_props: &mut Vec<Property>,
    layers: &mut Vec<LayerName>,
) -> Vec<(CellRef, Vec<Element>, Vec<Property>)> {
    let mut cells: Vec<(CellRef, Vec<Element>, Vec<Property>)> = Vec::new();
    while let Some(item) = stream.next().unwrap() {
        match item {
            StreamItem::Name(e) => tables.add(&e).unwrap(),
            StreamItem::LayerName(l, _) => layers.push(l),
            StreamItem::FileProperty(p) => file_props.push(p),
            StreamItem::CellStart { cell, .. } => cells.push((cell, Vec::new(), Vec::new())),
            StreamItem::Element(e) => cells.last_mut().unwrap().1.push(e),
            StreamItem::CellProperty(p) => cells.last_mut().unwrap().2.push(p),
            StreamItem::CellEnd { .. } | StreamItem::Extension { .. } | StreamItem::End { .. } => {}
        }
    }
    cells
}

fn resolve_cells(
    tables: &NameTables,
    cells: Vec<(CellRef, Vec<Element>, Vec<Property>)>,
) -> Vec<Resolved> {
    cells
        .into_iter()
        .map(|(cell, elements, props)| {
            let r = match cell {
                CellRef::Number(n) => NameRef::Number(n),
                CellRef::Name(s) => NameRef::Name(s),
            };
            (
                tables.cell_name(&r, 0).unwrap(),
                elements
                    .into_iter()
                    .map(|e| resolve_element(tables, e))
                    .collect(),
                props
                    .iter()
                    .map(|p| tables.resolve_property(p, 0).unwrap())
                    .collect(),
            )
        })
        .collect()
}

fn via_parse(lib: &OasisLibrary) -> Vec<Resolved> {
    lib.cells
        .iter()
        .map(|c| (c.name.clone(), c.elements.clone(), c.properties.clone()))
        .collect()
}

fn check_stream(name: &str, bytes: &[u8]) {
    let opts = ReadOptions::default();
    let Ok(lib) = parse_oasis(bytes, &opts) else {
        return;
    };
    let (stream, _) = OasisStream::open(bytes, &opts).unwrap();
    let mut tables = NameTables::new();
    let (mut file_props, mut layers) = (Vec::new(), Vec::new());
    let cells = collect_all(stream, &mut tables, &mut file_props, &mut layers);
    assert_eq!(resolve_cells(&tables, cells), via_parse(&lib), "{name}");
    let file_props: Vec<Property> = file_props
        .iter()
        .map(|p| tables.resolve_property(p, 0).unwrap())
        .collect();
    assert_eq!(file_props, lib.properties, "{name}");
    assert_eq!(layers, lib.layer_names, "{name}");
}

fn all_options() -> Vec<WriteOptions> {
    let mut out = Vec::new();
    for names in [
        NameMode::Inline,
        NameMode::ImplicitNumbers,
        NameMode::ExplicitNumbers,
    ] {
        for strict in [false, true] {
            for cblocks in [false, true] {
                for validation in [Validation::None, Validation::Crc32, Validation::Checksum32] {
                    for table_offsets_in_end in [false, true] {
                        for use_modal in [false, true] {
                            out.push(WriteOptions {
                                names,
                                strict,
                                cblocks,
                                validation,
                                table_offsets_in_end,
                                use_modal,
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

#[test]
fn stream_matches_parse_oasis() {
    let mut files = 0;
    for case in oasis_cases() {
        for opts in all_options() {
            let mut bytes = Vec::new();
            if write_oasis(&case.library, &opts, &mut bytes).is_ok() {
                check_stream(case.name, &bytes);
                files += 1;
            }
        }
    }
    let mut raw = 0;
    for case in oasis_raw_cases() {
        check_stream(case.name, &case.bytes);
        raw += 1;
    }
    assert!(files > 1000 && raw > 0, "{files} written files, {raw} raw");
    eprintln!("{files} written files, {raw} raw files");
}

#[test]
fn cell_at_each_strict_offset_matches() {
    let opts = ReadOptions::default();
    let mut found = 0;
    for case in oasis_cases() {
        for w in all_options().into_iter().filter(|w| w.strict) {
            let mut bytes = Vec::new();
            if write_oasis(&case.library, &w, &mut bytes).is_err() {
                continue;
            }
            let features = probe(&bytes, &opts).unwrap();
            assert!(features.strict, "{}", case.name);
            let lib = parse_oasis(&bytes, &opts).unwrap();
            let expected = via_parse(&lib);
            let tables = read_strict_tables(&bytes, &features, &opts).unwrap();
            for (name, at) in tables.cell_offsets().unwrap() {
                let Some(at) = at else {
                    // A name no CELL record defines.
                    assert!(!lib.cells.iter().any(|c| c.name == name), "{}", case.name);
                    continue;
                };
                let stream = OasisStream::cell_at_named(&bytes, at, &name, &tables, &opts).unwrap();
                let mut scratch = NameTables::new();
                let got = resolve_cells(&tables, collect(stream, &mut scratch));
                assert_eq!(got.len(), 1, "{} {name}", case.name);
                let want: Vec<&Resolved> = expected.iter().filter(|c| c.0 == name).collect();
                assert_eq!(want, [&got[0]], "{} {name}", case.name);
                found += 1;
            }
        }
    }
    assert!(found > 100, "{found} cells");
}

#[test]
fn xname_records_are_reported_as_extensions() {
    // The fixture set has no `xgeometry_and_xname_ignored` case; these are its XNAME files.
    for name in ["raw_xname_inline", "raw_xname_numbered"] {
        let case = oasis_raw_cases()
            .into_iter()
            .find(|c| c.name == name)
            .expect("the raw case exists");
        let (mut s, _) = OasisStream::open(&case.bytes, &ReadOptions::default()).unwrap();
        let mut xnames = 0;
        while let Some(item) = s.next().unwrap() {
            if let StreamItem::Extension { xname: true, .. } = item {
                xnames += 1;
            }
        }
        assert_eq!(xnames, 3, "{name}");
    }
}
