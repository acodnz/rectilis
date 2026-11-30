// SPDX-License-Identifier: MIT OR Apache-2.0
//! `generate_soc`: a strict, synthetic OASIS file whose hierarchy is deep and uneven, as the
//! index sees it.
use std::fs;

use rectilis_fixtures::{SOC_DEPTH, SocOptions, generate_soc};
use rectilis_oasis::{NameRef, ReadOptions, parse_oasis};

fn options(target_bytes: u64) -> SocOptions {
    SocOptions {
        target_bytes,
        seed: 1,
    }
}

#[test]
fn soc_is_deep_and_uneven() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("soc.oas");
    let target = 4 << 20;
    let report = generate_soc(&path, &options(target)).expect("generate");
    let bytes = fs::metadata(&path).unwrap().len();
    assert_eq!(report.bytes, bytes);
    assert!(
        bytes >= target && bytes < target + target / 2,
        "{bytes} bytes"
    );
    assert_eq!(report.depth, SOC_DEPTH);

    let (index, _) = rectilis_index::open_or_build(
        &path,
        None,
        &rectilis_index::IndexOptions::default(),
        &mut |_| {},
    )
    .expect("index");
    let names: Vec<String> = index
        .top_cells()
        .into_iter()
        .map(|c| index.cell(c).unwrap().name.to_owned())
        .collect();
    assert_eq!(names, ["TOP"], "every cell is placed under the top");
    assert_eq!(u64::from(index.cell_count()), report.cells);
    let depth = |name: &str| {
        let id = index.cell_by_name(name).expect(name);
        index.cell(id).unwrap().depth_below
    };
    assert_eq!(depth("TOP"), SOC_DEPTH);
    // Branches end at different depths, as in a real chip.
    assert_eq!(
        depth("SUB_0"),
        SOC_DEPTH - 3,
        "a subsystem with the analog block"
    );
    assert_eq!(depth("SUB_1"), 7, "a subsystem without it");
    assert_eq!(depth("PAD_SIDE"), 3);
    assert_eq!(depth("VIA1"), 0);
}

#[test]
fn soc_is_marked_synthetic_and_repeatable() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a.oas"), dir.path().join("b.oas"));
    generate_soc(&a, &options(1 << 20)).unwrap();
    generate_soc(&b, &options(1 << 20)).unwrap();
    let bytes = fs::read(&a).unwrap();
    assert_eq!(
        bytes,
        fs::read(&b).unwrap(),
        "the same seed gives the same bytes"
    );
    let lib = parse_oasis(&bytes, &ReadOptions::default()).expect("parse");
    assert!(
        lib.properties
            .iter()
            .any(|p| p.name == NameRef::Name("RECTILIS_SYNTHETIC".to_string())),
        "marked synthetic"
    );
}
