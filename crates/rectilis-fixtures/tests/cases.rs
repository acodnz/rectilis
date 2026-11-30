// SPDX-License-Identifier: MIT OR Apache-2.0

use std::fs;

use rectilis_fixtures::{Exactness, cases, generate, library_bytes, random_library, random_top};
use rectilis_gds::{Element, FlattenOptions, PathType, flatten, parse_library, top_structures};

#[test]
fn case_names_are_unique_and_stable() {
    let names: Vec<_> = cases().iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        [
            "boxes_layers",
            "polygons_45",
            "polygons_any_angle",
            "paths_manhattan",
            "paths_round_and_diagonal",
            "sref_orthogonal",
            "sref_mag_angle",
            "aref_grid",
            "aref_skewed",
            "texts",
            "big_polygon_8191",
            "big_polygon_multi_xy",
            "deep_hierarchy",
            "multi_top_unused",
            "properties",
            "units_quarter_nm",
            "strans_abs_flags",
            "duplicate_structure_names",
            "dense_tile",
        ]
    );
}

#[test]
fn every_case_parses_back() {
    for case in cases() {
        let bytes = library_bytes(&case.library).unwrap();
        let parsed = parse_library(&bytes).unwrap_or_else(|e| panic!("{}: {e}", case.name));
        let flat = flatten(&parsed, &case.top, &FlattenOptions::default())
            .unwrap_or_else(|e| panic!("{}: {e}", case.name));
        assert!(
            !flat.shapes.is_empty() || !flat.texts.is_empty(),
            "{} flattens to nothing",
            case.name
        );
    }
}

#[test]
fn case_tops_are_alphabetically_first_top_structure() {
    for case in cases() {
        assert_eq!(top_structures(&case.library)[0], case.top, "{}", case.name);
    }
}

#[test]
fn exact_cases_use_orthogonal_unit_magnification() {
    let ortho = |s: &rectilis_gds::Strans| s.mag == 1.0 && s.angle_deg % 90.0 == 0.0;
    for case in cases().iter().filter(|c| c.exactness == Exactness::Exact) {
        for e in case.library.structures.iter().flat_map(|s| &s.elements) {
            let ok = match e {
                Element::Sref(r) => ortho(&r.strans),
                Element::Aref(a) => ortho(&a.strans),
                Element::Path(p) => p.pathtype != PathType::Round,
                _ => true,
            };
            assert!(ok, "{} has a non-exact element", case.name);
        }
    }
}

#[test]
fn big_polygons_have_the_stated_point_counts() {
    let count = |name: &str| {
        let c = cases().into_iter().find(|c| c.name == name).unwrap();
        match &c.library.structures[0].elements[0] {
            Element::Boundary(b) => b.points.len(),
            _ => unreachable!(),
        }
    };
    assert_eq!(count("big_polygon_8191"), 8190);
    assert_eq!(count("big_polygon_multi_xy"), 20_000);
}

#[test]
fn random_is_deterministic() {
    let a = library_bytes(&random_library(7)).unwrap();
    let b = library_bytes(&random_library(7)).unwrap();
    let c = library_bytes(&random_library(8)).unwrap();
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[test]
fn random_has_no_cycles() {
    for seed in 0..20 {
        let lib = random_library(seed);
        let parsed = parse_library(&library_bytes(&lib).unwrap()).unwrap();
        flatten(&parsed, &random_top(&lib), &FlattenOptions::default())
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
    }
}

#[test]
fn generate_is_deterministic_and_writes_a_manifest() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    generate(&a.path().join("nested"), 3).unwrap();
    generate(&b.path().join("nested"), 3).unwrap();
    let mut names: Vec<_> = fs::read_dir(a.path().join("nested"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names.len(), 19 + 3 + 18 + 4 + 1);
    for name in names {
        let x = fs::read(a.path().join("nested").join(&name)).unwrap();
        let y = fs::read(b.path().join("nested").join(&name)).unwrap();
        assert_eq!(x, y, "{name:?} differs between runs");
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(a.path().join("nested/manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest[0]["file"], "boxes_layers.gds");
    assert_eq!(manifest[0]["exactness"], "exact");
    assert_eq!(manifest[4]["exactness"], "approx");
}

#[test]
fn random_top_always_has_hierarchy() {
    for seed in 0..20 {
        let lib = random_library(seed);
        let top = lib.structures.last().unwrap();
        let predecessor = &lib.structures[lib.structures.len() - 2].name;
        let refs: Vec<&str> = top
            .elements
            .iter()
            .filter_map(|e| match e {
                Element::Sref(r) => Some(r.sname.as_str()),
                Element::Aref(a) => Some(a.sname.as_str()),
                _ => None,
            })
            .collect();
        assert!(!refs.is_empty(), "seed {seed}: top has no SREF or AREF");
        assert!(
            refs.contains(&predecessor.as_str()),
            "seed {seed}: top does not reference {predecessor}"
        );
    }
}
