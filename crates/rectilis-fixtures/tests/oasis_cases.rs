// SPDX-License-Identifier: MIT OR Apache-2.0

use rectilis_fixtures::{oasis_bytes, oasis_cases, oasis_raw_cases};
use rectilis_gds::{FlattenOptions, flatten};
use rectilis_oasis::{ConvertOptions, ReadOptions, parse_oasis, to_gds_library};

#[test]
fn oasis_case_names_are_stable() {
    let names: Vec<_> = oasis_cases().iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        [
            "rect_square_and_plain",
            "polygons_pointlist_types",
            "paths_extension_schemes",
            "trapezoids_both_orientations",
            "ctrapezoid_all_types",
            "circles",
            "texts",
            "placements_90",
            "placements_real",
            "repetitions_all_types_on_placements",
            "repetitions_all_types_on_geometry",
            "names_inline",
            "names_implicit",
            "names_explicit_forward_refs",
            "strict_cblock",
            "ctrapezoid_modal",
            "modal_heavy",
            "xgeometry_and_xname_ignored",
        ]
    );
}

#[test]
fn every_oasis_case_parses_and_converts() {
    for case in oasis_cases() {
        let bytes = oasis_bytes(&case).unwrap_or_else(|e| panic!("{}: write: {e}", case.name));
        let parsed = parse_oasis(&bytes, &ReadOptions::default())
            .unwrap_or_else(|e| panic!("{}: parse: {e}", case.name));
        let gds = to_gds_library(&parsed, &ConvertOptions::default())
            .unwrap_or_else(|e| panic!("{}: convert: {e}", case.name));
        let flat = flatten(&gds, &case.top, &FlattenOptions::default())
            .unwrap_or_else(|e| panic!("{}: flatten: {e}", case.name));
        assert!(
            !flat.shapes.is_empty() || !flat.texts.is_empty(),
            "{} flattens to nothing",
            case.name
        );
    }
}

#[test]
fn oasis_raw_case_names_are_stable() {
    let names: Vec<_> = oasis_raw_cases().iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        [
            "raw_pointlist_types_0_1_5",
            "raw_repetition_types_5_7_11",
            "raw_xname_inline",
            "raw_xname_numbered",
        ]
    );
}

#[test]
fn every_raw_case_parses_and_converts() {
    for case in oasis_raw_cases() {
        let parsed = parse_oasis(&case.bytes, &ReadOptions::default())
            .unwrap_or_else(|e| panic!("{}: parse: {e}", case.name));
        let gds = to_gds_library(&parsed, &ConvertOptions::default())
            .unwrap_or_else(|e| panic!("{}: convert: {e}", case.name));
        let flat = flatten(&gds, &case.top, &FlattenOptions::default())
            .unwrap_or_else(|e| panic!("{}: flatten: {e}", case.name));
        assert!(!flat.shapes.is_empty(), "{} flattens to nothing", case.name);
    }
}
