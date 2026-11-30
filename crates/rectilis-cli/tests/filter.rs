// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis filter`: only the chosen layers survive, every cell and instance does too.
use std::fs;
use std::path::Path;
use std::process::Command;

use rectilis_fixtures::{cases, library_bytes};
use rectilis_gds::{Element, Library, Structure, Text, parse_library};
use rectilis_geom::Point;

fn rectilis(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .output()
        .expect("run rectilis");
    (
        out.status.code().expect("exit code"),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn layer_of(e: &Element) -> Option<(u16, u16)> {
    match e {
        Element::Boundary(b) => Some((b.layer, b.datatype)),
        Element::Text(t) => Some((t.layer, t.texttype)),
        _ => None,
    }
}

/// The instances in a fixed order: the index stores them in R-tree order, not file order.
fn instances(st: &Structure) -> Vec<String> {
    let mut v: Vec<String> = st
        .elements
        .iter()
        .filter(|e| matches!(e, Element::Sref(_) | Element::Aref(_)))
        .map(|e| format!("{e:?}"))
        .collect();
    v.sort();
    v
}

#[test]
fn filter_keeps_only_chosen_layers() {
    let mut lib = cases()
        .into_iter()
        .find(|c| c.name == "sref_orthogonal")
        .expect("case")
        .library;
    // A text on each of layers 1 and 2, so texts are filtered too.
    for (i, st) in lib.structures.iter_mut().enumerate() {
        for layer in [1u16, 2] {
            st.elements.push(Element::Text(Text {
                layer,
                texttype: 0,
                string: format!("t{i}{layer}"),
                origin: Point::new(5, 5),
                strans: Default::default(),
                presentation: 0,
                properties: vec![],
            }));
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.gds");
    fs::write(&input, library_bytes(&lib).unwrap()).unwrap();

    for ext in ["gds", "oas"] {
        let out = dir.path().join(format!("out.{ext}"));
        let (code, stderr) = rectilis(&["filter", s(&input), "--layers", "2/0", "-o", s(&out)]);
        assert_eq!(code, 0, "{stderr}");
        let parsed: Library = if ext == "gds" {
            parse_library(&fs::read(&out).unwrap()).unwrap()
        } else {
            let o =
                rectilis_oasis::parse_oasis(&fs::read(&out).unwrap(), &Default::default()).unwrap();
            rectilis_oasis::to_gds_library(&o, &Default::default()).unwrap()
        };
        assert_eq!(parsed.structures.len(), lib.structures.len(), "{ext}");
        let mut seen_layer_2 = 0;
        for original in &lib.structures {
            let got = parsed
                .structures
                .iter()
                .find(|st| st.name == original.name)
                .unwrap_or_else(|| panic!("{ext}: cell {} dropped", original.name));
            for e in &got.elements {
                if let Some(key) = layer_of(e) {
                    assert_eq!(key, (2, 0), "{ext}: {e:?}");
                    seen_layer_2 += 1;
                }
            }
            // Instances are intact (GDSII output keeps them as written).
            if ext == "gds" {
                assert_eq!(instances(got), instances(original), "{}", original.name);
            } else {
                assert_eq!(instances(got).len(), instances(original).len(), "{ext}");
            }
        }
        assert!(seen_layer_2 > 0);
    }
    // A layer the file lacks leaves every cell empty but defined.
    let out = dir.path().join("none.gds");
    let (code, stderr) = rectilis(&["filter", s(&input), "--layers", "99", "-o", s(&out)]);
    assert_eq!(code, 0, "{stderr}");
    let parsed = parse_library(&fs::read(&out).unwrap()).unwrap();
    assert_eq!(parsed.structures.len(), lib.structures.len());
    assert!(parsed.structures.iter().all(layer_of_none));
}

fn layer_of_none(st: &Structure) -> bool {
    st.elements.iter().all(|e| layer_of(e).is_none())
}

#[test]
fn filter_needs_layers_and_a_new_output() {
    let lib = cases().into_iter().next().expect("case").library;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.gds");
    fs::write(&input, library_bytes(&lib).unwrap()).unwrap();
    let out = dir.path().join("out.gds");
    let (code, stderr) = rectilis(&["filter", s(&input), "-o", s(&out)]);
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("--layers"), "{stderr}");
    let (code, _) = rectilis(&["filter", s(&input), "--layers", "1", "-o", s(&input)]);
    assert_eq!(code, 1);
}

#[test]
fn filter_reports_what_it_drops() {
    let lib = cases().into_iter().next().expect("case").library;
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.gds");
    fs::write(&input, library_bytes(&lib).unwrap()).unwrap();
    let out = dir.path().join("out.gds");
    let run = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args([
            "--json",
            "filter",
            s(&input),
            "--layers",
            "1",
            "-o",
            s(&out),
        ])
        .output()
        .unwrap();
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(v["dropped"]["properties"], 0);
    assert_eq!(v["dropped"]["text_orientation"], true);
}

fn square(layer: u16, x: i64) -> Element {
    Element::Boundary(rectilis_gds::Boundary {
        layer,
        datatype: 0,
        points: vec![
            Point::new(x, 0),
            Point::new(x + 4, 0),
            Point::new(x + 4, 4),
            Point::new(x, 4),
        ],
        properties: vec![],
    })
}

fn sref(name: &str, x: i64) -> Element {
    Element::Sref(rectilis_gds::Sref {
        sname: name.into(),
        strans: Default::default(),
        origin: Point::new(x, 0),
        properties: vec![],
    })
}

/// What `filter` wrote before it was a recipe: each starting cell, and what it places, copied in
/// id order, every cell for a whole layout and the one named for `--top`.
fn filter_as_it_was(input: &Path, out: &Path, keep: &[(u64, u64)], top: Option<&str>) {
    use rectilis_index::layout_ops::copy::copy_cells;
    use rectilis_index::layout_ops::writer::{write_err, write_output};
    use rectilis_index::model::LayerKey;
    use rectilis_index::query::LayerFilter;

    let index = rectilis_index::open_or_build(
        input,
        Some(&input.with_extension("golden.rctidx")),
        &Default::default(),
        &mut |_| {},
    )
    .unwrap()
    .0;
    let keep = LayerFilter::Only(
        keep.iter()
            .map(|&(layer, datatype)| LayerKey { layer, datatype })
            .collect(),
    );
    let starts: Vec<_> = match top {
        Some(name) => vec![index.cell_by_name(name).unwrap()],
        None => index.cells().collect(),
    };
    let h = index.header();
    write_output(out, false, h.meters_per_dbu, h.user_units_per_dbu, |w| {
        w.file_properties(&index.file_properties()?)
            .map_err(write_err)?;
        copy_cells(&index, w, starts, &keep)
    })
    .unwrap();
}

/// A recorded session replays a `filter` by running it again, so `filter` writes the bytes it
/// always wrote: the cells in id order, not the top cells first.
#[test]
fn filter_writes_the_bytes_it_wrote_before_it_was_a_recipe() {
    // The leaf first and the top last, so id order is not the order the top places them in.
    let lib = Library {
        name: "LIB".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "LEAF".into(),
                elements: vec![square(1, 0), square(2, 10)],
            },
            Structure {
                name: "MID".into(),
                elements: vec![square(1, 20), sref("LEAF", 0), sref("LEAF", 100)],
            },
            Structure {
                name: "TOP".into(),
                elements: vec![sref("MID", 0), sref("LEAF", 500), square(2, 30)],
            },
            Structure {
                name: "OTHER".into(),
                elements: vec![square(1, 40), sref("LEAF", 0)],
            },
        ],
    };
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.gds");
    fs::write(&input, library_bytes(&lib).unwrap()).unwrap();
    for ext in ["gds", "oas"] {
        for top in [None, Some("MID")] {
            let ours = dir.path().join(format!("ours.{ext}"));
            let golden = dir.path().join(format!("golden.{ext}"));
            let _ = fs::remove_file(&ours);
            let _ = fs::remove_file(&golden);
            let mut args = vec!["filter", s(&input), "--layers", "1/0", "-o", s(&ours)];
            if let Some(name) = top {
                args.extend(["--top", name]);
            }
            let (code, stderr) = rectilis(&args);
            assert_eq!(code, 0, "{stderr}");
            filter_as_it_was(&input, &golden, &[(1, 0)], top);
            assert!(
                fs::read(&ours).unwrap() == fs::read(&golden).unwrap(),
                "{ext} {top:?}: filter wrote other bytes than before"
            );
        }
    }
}
