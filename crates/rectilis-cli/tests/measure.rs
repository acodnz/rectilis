// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis measure`: the width or the gap at a point, as the engine's `measure_at` gives it.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Boundary, Element, Library, Structure};
use rectilis_geom::Point;
use serde_json::{Value, json};

fn rectilis(args: &[&str]) -> (i32, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .output()
        .expect("run rectilis");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let value = serde_json::from_str(&text).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {text} {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (out.status.code().expect("exit code"), value)
}

fn rect(layer: u16, x1: i64, y1: i64, x2: i64, y2: i64) -> Element {
    let p = Point::new;
    Element::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![p(x1, y1), p(x2, y1), p(x2, y2), p(x1, y2)],
        properties: vec![],
    })
}

/// Two wires on layer 1, 10 wide and 30 apart.
fn layout(dir: &Path) -> PathBuf {
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".to_string(),
            elements: vec![rect(1, 0, 0, 400, 10), rect(1, 0, 40, 400, 50)],
        }],
    };
    let path = dir.join("wires.gds");
    fs::write(&path, library_bytes(&lib).unwrap()).unwrap();
    path
}

#[test]
fn a_width_and_a_gap_come_with_their_edges() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path());
    let file = gds.to_str().unwrap();
    let (code, v) = rectilis(&[
        "--json", "measure", file, "--at", "100,4", "--layers", "1/0",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(
        v["pairs"],
        json!([{
            "kind": "width",
            "layer": "1/0",
            "distance": 10,
            "distance_um": "0.010 µm",
            "first": [[0, 0], [400, 0]],
            "second": [[0, 10], [400, 10]],
        }])
    );
    // The point in nanometres, as a go-to reads one.
    let (code, v) = rectilis(&["--json", "measure", file, "--at", "100nm,25nm"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["pairs"][0]["kind"], "gap");
    assert_eq!(v["pairs"][0]["distance"], 30);
    assert_eq!(v["unmeasured"], json!([]));
}

#[test]
fn a_reach_too_short_says_so_and_a_name_is_not_a_point() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path());
    let file = gds.to_str().unwrap();
    let (code, v) = rectilis(&[
        "--json", "measure", file, "--at", "100,25", "--layers", "1/0", "--reach", "8dbu",
    ]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["pairs"], json!([]));
    assert_eq!(
        v["unmeasured"],
        json!([{ "layer": "1/0", "why": "beyond_reach" }])
    );
    let (code, v) = rectilis(&["--json", "measure", file, "--at", "TOP"]);
    assert_ne!(code, 0, "{v}");
    assert!(v.to_string().contains("--at takes a point"), "{v}");
}

/// A reach of nothing is refused on every surface rather than read as a default or as one unit.
#[test]
fn a_reach_of_nothing_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path());
    let file = gds.to_str().unwrap();
    for reach in ["0dbu", "0um"] {
        let (code, v) = rectilis(&["--json", "measure", file, "--at", "100,4", "--reach", reach]);
        assert_eq!(code, 1, "{v}");
        assert_eq!(v["code"], "invalid_argument", "{v}");
    }
}
