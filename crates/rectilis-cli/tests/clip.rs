// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis clip` on hand-built and fixture libraries: instances inside the box stay hierarchical,
//! crossing ones are flattened and cut, and the result equals the flattener's output cut by the
//! box.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::{Exactness, cases, library_bytes, random_library, random_top};
use rectilis_gds::{
    Aref, Boundary, Element, FlatLayout, FlattenOptions, Library, Sref, Strans, Structure, flatten,
    parse_library,
};
use rectilis_geom::{Point, Polygon, Rect, clip_polygon_to_rect};
use rectilis_oasis::{
    Cell, ConvertOptions, NameMode, OasisLibrary, ReadOptions, Rectangle, Validation, WriteOptions,
    parse_oasis, to_gds_library, write_oasis,
};
use serde_json::Value;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", self.stdout))
    }
}

fn rectilis(args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .output()
        .expect("run rectilis");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn rect_el(layer: u16, x0: i64, y0: i64, x1: i64, y1: i64) -> Element {
    Element::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)],
        properties: vec![],
    })
}

fn sref(name: &str, x: i64, y: i64) -> Element {
    Element::Sref(Sref {
        sname: name.to_string(),
        strans: Strans::default(),
        origin: p(x, y),
        properties: vec![],
    })
}

fn library(structures: Vec<(&str, Vec<Element>)>) -> Library {
    Library {
        name: "T".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: structures
            .into_iter()
            .map(|(name, elements)| Structure {
                name: name.to_string(),
                elements,
            })
            .collect(),
    }
}

fn write_lib(dir: &Path, name: &str, lib: &Library) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, library_bytes(lib).expect("serialise")).expect("write");
    path
}

fn fixture(name: &str) -> (Library, String, Exactness) {
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no case {name}"));
    (case.library, case.top, case.exactness)
}

fn box_arg(b: &Rect) -> String {
    format!("{},{},{},{}", b.min.x, b.min.y, b.max.x, b.max.y)
}

fn bx(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: p(x0, y0),
        max: p(x1, y1),
    }
}

/// Runs `rectilis clip` and returns the output parsed back as a library.
fn clip(gds: &Path, top: &str, b: &Rect, out: &Path) -> (Library, Value) {
    let run = rectilis(&[
        "--json",
        "clip",
        s(gds),
        "--top",
        top,
        "--box",
        &box_arg(b),
        "-o",
        s(out),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let parsed = parse_library(&fs::read(out).expect("read output")).expect("parse output");
    (parsed, run.json())
}

fn structure<'a>(lib: &'a Library, name: &str) -> &'a Structure {
    lib.structures
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no structure {name}"))
}

fn boundaries(s: &Structure) -> Vec<&Boundary> {
    s.elements
        .iter()
        .filter_map(|e| match e {
            Element::Boundary(b) => Some(b),
            _ => None,
        })
        .collect()
}

#[test]
fn clip_keeps_inside_instances_and_cuts_crossing_ones() {
    let dir = tempfile::tempdir().unwrap();
    let cell = vec![rect_el(1, 0, 0, 100, 100)];
    let lib = library(vec![
        ("CELL", cell.clone()),
        (
            "TOP",
            vec![
                sref("CELL", 0, 0),
                sref("CELL", 950, 0),
                sref("CELL", 3000, 0),
                rect_el(2, 900, 200, 1100, 300),
            ],
        ),
    ]);
    let gds = write_lib(dir.path(), "in.gds", &lib);
    let (out, _) = clip(
        &gds,
        "TOP",
        &bx(-10, -10, 1000, 500),
        &dir.path().join("out.gds"),
    );

    let names: Vec<&str> = out.structures.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["TOP", "CELL"]);
    assert_eq!(structure(&out, "CELL").elements, cell);
    let top = structure(&out, "TOP");
    let srefs: Vec<&Sref> = top
        .elements
        .iter()
        .filter_map(|e| match e {
            Element::Sref(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(srefs.len(), 1, "{:?}", top.elements);
    assert_eq!(
        (srefs[0].sname.as_str(), srefs[0].origin),
        ("CELL", p(0, 0))
    );
    let mut cut: Vec<(u16, Vec<Point>)> = boundaries(top)
        .iter()
        .map(|b| (b.layer, b.points.clone()))
        .collect();
    cut.sort_by_key(|(layer, _)| *layer);
    assert_eq!(top.elements.len(), 3, "{:?}", top.elements);
    assert_eq!(cut.len(), 2);
    assert_eq!(cut[0].0, 1);
    assert_eq!(
        Rect::bounding(cut[0].1.iter().copied()),
        Some(bx(950, 0, 1000, 100))
    );
    assert_eq!(cut[1].0, 2);
    assert_eq!(
        Rect::bounding(cut[1].1.iter().copied()),
        Some(bx(900, 200, 1000, 300))
    );
}

#[test]
fn array_inside_box_stays_one_repetition() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, top, _) = fixture("aref_grid");
    let gds = write_lib(dir.path(), "in.gds", &lib);
    let (out, report) = clip(
        &gds,
        &top,
        &bx(-10, -10, 170, 120),
        &dir.path().join("out.gds"),
    );
    let t = structure(&out, &top);
    assert_eq!(t.elements.len(), 1, "{:?}", t.elements);
    let Element::Aref(a) = &t.elements[0] else {
        panic!("not an Aref: {:?}", t.elements[0]);
    };
    assert_eq!((a.sname.as_str(), a.cols, a.rows), ("UNIT", 4, 3));
    assert_eq!(a.origin, p(0, 0));
    assert_eq!((a.col_point, a.row_point), (p(160, 0), p(0, 120)));
    assert_eq!(structure(&out, "UNIT").elements.len(), 1);
    assert_eq!(report["instances_flattened"], 0);
    assert_eq!(report["instances_kept"], 1);
}

#[test]
fn array_crossing_box_splits_into_inside_grid_and_cut_ring() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, top, _) = fixture("aref_grid");
    let gds = write_lib(dir.path(), "in.gds", &lib);
    // Columns 0 and 1 (x 0..80) are inside, column 2 (x 80..120) crosses x = 100.
    let (out, report) = clip(
        &gds,
        &top,
        &bx(-10, -10, 100, 120),
        &dir.path().join("out.gds"),
    );
    let t = structure(&out, &top);
    let arefs: Vec<&Aref> = t
        .elements
        .iter()
        .filter_map(|e| match e {
            Element::Aref(a) => Some(a),
            _ => None,
        })
        .collect();
    assert_eq!(arefs.len(), 1, "{:?}", t.elements);
    assert_eq!((arefs[0].cols, arefs[0].rows), (2, 3));
    assert_eq!(arefs[0].origin, p(0, 0));
    let cuts = boundaries(t);
    assert_eq!(cuts.len(), 3, "{:?}", t.elements);
    for b in cuts {
        let r = Rect::bounding(b.points.iter().copied()).unwrap();
        assert_eq!((r.min.x, r.max.x), (80, 100));
    }
    assert_eq!(report["instances_flattened"], 3);
}

type Canon = BTreeMap<(u16, u16), Vec<Vec<(i64, i64)>>>;

fn canonical(points: &[Point]) -> Vec<(i64, i64)> {
    let mut v: Vec<(i64, i64)> = points.iter().map(|q| (q.x, q.y)).collect();
    if v.len() > 1 && v.first() == v.last() {
        v.pop();
    }
    let n = v.len();
    let area2: i128 = (0..n)
        .map(|i| {
            let (a, b) = (v[i], v[(i + 1) % n]);
            i128::from(a.0) * i128::from(b.1) - i128::from(b.0) * i128::from(a.1)
        })
        .sum();
    if area2 < 0 {
        v.reverse();
    }
    if let Some(start) = (0..v.len()).min_by_key(|&i| v[i]) {
        v.rotate_left(start);
    }
    v
}

fn canon_flat(flat: &FlatLayout, cut: Option<&Rect>) -> Canon {
    let mut c = Canon::new();
    for (&k, polys) in &flat.shapes {
        for poly in polys {
            let points = match cut {
                Some(b) => match clip_polygon_to_rect(&poly.points, b) {
                    Some(q) => q,
                    None => continue,
                },
                None => poly.points.clone(),
            };
            c.entry(k).or_default().push(canonical(&points));
        }
    }
    for v in c.values_mut() {
        v.sort();
    }
    c
}

fn poly_of(v: &[(i64, i64)]) -> Polygon {
    Polygon {
        points: v.iter().map(|&(x, y)| p(x, y)).collect(),
    }
}

/// The Approx rule: per layer the same polygon count, areas within twice the perimeter,
/// bounding boxes within two database units.
fn same_approx(label: &str, got: &Canon, want: &Canon) {
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>(),
        "{label}: layers"
    );
    for (k, w) in want {
        let g = &got[k];
        assert_eq!(g.len(), w.len(), "{label} {k:?}: polygon count");
        let area =
            |v: &[Vec<(i64, i64)>]| -> i128 { v.iter().map(|q| poly_of(q).area2().abs()).sum() };
        let perimeter: u128 = w.iter().map(|q| poly_of(q).perimeter2()).sum();
        assert!(
            (area(g) - area(w)).unsigned_abs() <= 2 * perimeter,
            "{label} {k:?}: area {} vs {}",
            area(g),
            area(w)
        );
        let bbox =
            |v: &[Vec<(i64, i64)>]| Rect::bounding(v.iter().flatten().map(|&(x, y)| p(x, y)));
        match (bbox(g), bbox(w)) {
            (Some(a), Some(b)) => assert!(
                a.min.x.abs_diff(b.min.x) <= 2
                    && a.min.y.abs_diff(b.min.y) <= 2
                    && a.max.x.abs_diff(b.max.x) <= 2
                    && a.max.y.abs_diff(b.max.y) <= 2,
                "{label} {k:?}: {a:?} vs {b:?}"
            ),
            (a, b) => assert_eq!(a, b, "{label} {k:?}"),
        }
    }
}

fn texts(flat: &FlatLayout, within: Option<&Rect>) -> Vec<(u16, u16, String, i64, i64)> {
    let mut v: Vec<_> = flat
        .texts
        .iter()
        .filter(|t| within.is_none_or(|b| b.contains(t.origin)))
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
    v.sort();
    v
}

/// Our flatten of the clip equals the fixture's flatten with every polygon cut by the box.
fn check_clip(
    label: &str,
    dir: &Path,
    lib: &Library,
    top: &str,
    exactness: Exactness,
    b: &Rect,
) -> Value {
    let gds = write_lib(dir, "in.gds", lib);
    let out = dir.join("out.gds");
    let (clipped, report) = clip(&gds, top, b, &out);
    let opts = FlattenOptions::default();
    let want = flatten(lib, top, &opts).expect("flatten original");
    let got = flatten(&clipped, top, &opts).expect("flatten clip");
    let label = format!("{label} {}", box_arg(b));
    let (got_c, want_c) = (canon_flat(&got, None), canon_flat(&want, Some(b)));
    match exactness {
        Exactness::Exact => assert_eq!(got_c, want_c, "{label}"),
        Exactness::Approx => same_approx(&label, &got_c, &want_c),
    }
    assert_eq!(texts(&got, None), texts(&want, Some(b)), "{label}: texts");
    report
}

/// Boxes from a small deterministic generator, around and partly outside the layout.
fn boxes(flat: &FlatLayout, seed: u64, count: usize) -> Vec<Rect> {
    let all = Rect::bounding(
        flat.shapes
            .values()
            .flatten()
            .flat_map(|q| q.points.iter().copied())
            .chain(flat.texts.iter().map(|t| t.origin)),
    )
    .unwrap_or(bx(0, 0, 100, 100));
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |lo: i64, hi: i64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        lo + (state % (hi - lo + 1) as u64) as i64
    };
    let (w, h) = (all.width() as i64 + 1, all.height() as i64 + 1);
    (0..count)
        .map(|_| {
            let bw = next(w / 4 + 1, w);
            let bh = next(h / 4 + 1, h);
            let x0 = next(all.min.x - w / 8, all.max.x - bw / 2);
            let y0 = next(all.min.y - h / 8, all.max.y - bh / 2);
            bx(x0, y0, x0 + bw, y0 + bh)
        })
        .collect()
}

#[test]
fn clip_area_equals_flatten_cut_by_box() {
    let mut inputs: Vec<(String, Library, String, Exactness)> = cases()
        .into_iter()
        .filter(|c| !matches!(c.name, "duplicate_structure_names" | "strans_abs_flags"))
        .map(|c| (c.name.to_string(), c.library, c.top, c.exactness))
        .collect();
    for seed in 0..4 {
        let lib = random_library(seed);
        let top = random_top(&lib);
        inputs.push((format!("random_{seed}"), lib, top, Exactness::Exact));
    }
    let (mut kept, mut flattened, mut shapes) = (0u64, 0u64, 0u64);
    for (name, lib, top, exactness) in inputs {
        let flat = flatten(&lib, &top, &FlattenOptions::default()).expect("flatten");
        for (n, b) in boxes(&flat, name.len() as u64 * 7 + 1, 10)
            .iter()
            .enumerate()
        {
            let dir = tempfile::tempdir().unwrap();
            let r = check_clip(&format!("{name}#{n}"), dir.path(), &lib, &top, exactness, b);
            kept += r["instances_kept"].as_u64().unwrap();
            flattened += r["instances_flattened"].as_u64().unwrap();
            shapes += r["shapes"].as_u64().unwrap();
        }
    }
    // The boxes must exercise both paths, or the comparison above proves little.
    assert!(
        kept > 20 && flattened > 20 && shapes > 100,
        "{kept} {flattened} {shapes}"
    );
}

#[test]
fn box_outside_layout_gives_empty_top() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, top, _) = fixture("aref_grid");
    let gds = write_lib(dir.path(), "in.gds", &lib);
    let (out, report) = clip(
        &gds,
        &top,
        &bx(1_000_000, 1_000_000, 1_000_100, 1_000_100),
        &dir.path().join("out.gds"),
    );
    assert_eq!(structure(&out, &top).elements.len(), 0);
    assert_eq!(out.structures.len(), 1);
    assert_eq!(report["cells"], 1);
}

#[test]
fn zero_area_box_is_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, _, _) = fixture("aref_grid");
    let gds = write_lib(dir.path(), "in.gds", &lib);
    let out = dir.path().join("out.gds");
    for b in ["0,0,0,50", "0,0,50,0"] {
        let run = rectilis(&["clip", s(&gds), "--box", b, "-o", s(&out)]);
        assert_eq!(run.code, 1, "{}", run.stderr);
    }
    assert!(!out.exists());
}

#[test]
fn rotated_crossing_instance() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, top, exactness) = fixture("sref_mag_angle");
    // The 30 degree copy at (500, 0) and the mirrored 1.5x one at (800, 0) both cross these.
    for b in [
        bx(510, 5, 540, 40),
        bx(790, -20, 830, 25),
        bx(-5, -5, 700, 90),
    ] {
        let dir = tempfile::tempdir_in(dir.path()).unwrap();
        check_clip("sref_mag_angle", dir.path(), &lib, &top, exactness, &b);
    }
}

#[test]
fn oas_and_gds_outputs_agree() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, top, _) = fixture("aref_grid");
    let gds = write_lib(dir.path(), "in.gds", &lib);
    let b = box_arg(&bx(-10, -10, 100, 120));
    let (gds_out, oas_out) = (dir.path().join("out.gds"), dir.path().join("out.oas"));
    for out in [&gds_out, &oas_out] {
        let run = rectilis(&["clip", s(&gds), "--top", &top, "--box", &b, "-o", s(out)]);
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
    let oasis = parse_oasis(&fs::read(&oas_out).unwrap(), &ReadOptions::default()).expect("oasis");
    let from_oasis = to_gds_library(&oasis, &ConvertOptions::default()).expect("convert");
    let from_gds = parse_library(&fs::read(&gds_out).unwrap()).unwrap();
    let opts = FlattenOptions::default();
    let a = flatten(&from_oasis, &top, &opts).unwrap();
    let c = flatten(&from_gds, &top, &opts).unwrap();
    assert_eq!(canon_flat(&a, None), canon_flat(&c, None));
    assert!(!canon_flat(&a, None).is_empty());
    // The OASIS output keeps the array as one placement with a repetition.
    let cell = oasis.cells.iter().find(|c| c.name == top).unwrap();
    assert_eq!(cell.elements.len(), 1 + 3, "{:?}", cell.elements);
}

fn oasis_bytes_of(cells: Vec<Cell>) -> Vec<u8> {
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
    let opts = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &opts, &mut bytes).expect("write oasis");
    bytes
}

fn oasis_with_layer(layer: u64) -> Vec<u8> {
    let rect = rectilis_oasis::Element::Rectangle(Rectangle {
        layer,
        datatype: 0,
        at: p(0, 0),
        width: 100,
        height: 100,
        repetition: None,
        properties: vec![],
    });
    oasis_bytes_of(vec![Cell {
        name: "TOP".into(),
        elements: vec![rect],
        properties: vec![],
        name_properties: vec![],
    }])
}
#[test]
fn layer_above_u16_refused_for_gds() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("big.oas");
    fs::write(&input, oasis_with_layer(70_000)).unwrap();
    let to_gds = dir.path().join("out.gds");
    let run = rectilis(&["clip", s(&input), "--box", "-5,-5,50,50", "-o", s(&to_gds)]);
    assert_ne!(run.code, 0);
    assert!(run.stderr.contains("70000"), "{}", run.stderr);
    assert!(!to_gds.exists(), "a failed run must not leave an output");
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp") || n.starts_with(".rectilis-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    // The same clip as OASIS keeps the layer.
    let to_oas = dir.path().join("out.oas");
    let run = rectilis(&["clip", s(&input), "--box", "-5,-5,50,50", "-o", s(&to_oas)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let oasis = parse_oasis(&fs::read(&to_oas).unwrap(), &ReadOptions::default()).unwrap();
    let rectilis_oasis::Element::Rectangle(r) = &oasis.cells[0].elements[0] else {
        panic!("not a rectangle");
    };
    assert_eq!((r.layer, r.width, r.height), (70_000, 50, 50));
}

#[test]
fn output_must_have_a_known_extension_and_not_be_the_input() {
    let dir = tempfile::tempdir().unwrap();
    let (lib, _, _) = fixture("aref_grid");
    let gds = write_lib(dir.path(), "in.gds", &lib);
    let before = fs::read(&gds).unwrap();
    let run = rectilis(&["clip", s(&gds), "--box", "0,0,50,50", "-o", s(&gds)]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert_eq!(fs::read(&gds).unwrap(), before);
    let txt = dir.path().join("out.txt");
    let run = rectilis(&["clip", s(&gds), "--box", "0,0,50,50", "-o", s(&txt)]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(!txt.exists());
}

#[test]
fn several_top_cells_need_top() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(vec![
        ("A", vec![rect_el(1, 0, 0, 10, 10)]),
        ("B", vec![rect_el(1, 0, 0, 20, 20)]),
    ]);
    let gds = write_lib(dir.path(), "two.gds", &lib);
    let out = dir.path().join("out.gds");
    let run = rectilis(&["clip", s(&gds), "--box", "0,0,50,50", "-o", s(&out)]);
    assert_eq!(run.code, 1);
    assert!(
        run.stderr.contains('A') && run.stderr.contains('B'),
        "{}",
        run.stderr
    );
    let run = rectilis(&[
        "clip",
        s(&gds),
        "--top",
        "B",
        "--box",
        "0,0,15,50",
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
}

fn skewed_library(cols: u16, rows: u16) -> Library {
    let (c, r) = (i64::from(cols), i64::from(rows));
    library(vec![
        ("U", vec![rect_el(1, 0, 0, 1, 1)]),
        (
            "TOP",
            vec![Element::Aref(Aref {
                sname: "U".to_string(),
                strans: Strans::default(),
                cols,
                rows,
                origin: p(0, 0),
                col_point: p(2 * c, c),
                row_point: p(0, 2 * r),
                properties: vec![],
            })],
        ),
    ])
}

#[test]
fn skewed_array_crossing_box_is_bounded_by_the_ring() {
    let dir = tempfile::tempdir().unwrap();
    let lib = skewed_library(300, 300);
    // About half of the 90,000 copies are inside; the box edge crosses a few hundred.
    let started = std::time::Instant::now();
    let report = check_clip(
        "skewed",
        dir.path(),
        &lib,
        "TOP",
        Exactness::Exact,
        &bx(-5, -5, 300, 500),
    );
    let flattened = report["instances_flattened"].as_u64().unwrap();
    let kept = report["instances_kept"].as_u64().unwrap();
    assert!(flattened < 2_000, "{report}");
    assert!(
        (1..=300).contains(&kept),
        "one line reference per row at most: {report}"
    );
    assert!(started.elapsed().as_secs() < 30);
}

fn huge_grid_oasis() -> Vec<u8> {
    let rect = rectilis_oasis::Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: p(0, 0),
        width: 1,
        height: 1,
        repetition: None,
        properties: vec![],
    });
    let place = rectilis_oasis::Element::Placement(rectilis_oasis::Placement {
        cell: rectilis_oasis::NameRef::Name("U".into()),
        at: p(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: Some(rectilis_oasis::Repetition::Grid {
            cols: 1 << 32,
            rows: 1 << 32,
            col_step: p(1, 0),
            row_step: p(0, 1),
        }),
        properties: vec![],
    });
    let cell = |name: &str, elements| Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    };
    oasis_bytes_of(vec![cell("U", vec![rect]), cell("TOP", vec![place])])
}

#[test]
fn huge_inside_grid_stays_one_repetition() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("huge.oas");
    fs::write(&input, huge_grid_oasis()).unwrap();
    let b = "-10,-10,5000000000,5000000000";
    let oas = dir.path().join("out.oas");
    let run = rectilis(&["--json", "clip", s(&input), "--box", b, "-o", s(&oas)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["instances_kept"], 1);
    assert_eq!(v["instances_flattened"], 0);
    let parsed = parse_oasis(&fs::read(&oas).unwrap(), &ReadOptions::default()).unwrap();
    let top = parsed.cells.iter().find(|c| c.name == "TOP").unwrap();
    let rectilis_oasis::Element::Placement(pl) = &top.elements[0] else {
        panic!("not a placement");
    };
    assert_eq!(pl.repetition.as_ref().map(|r| r.count()), Some(u64::MAX));
    // GDSII cannot hold 2^64 copies: a refusal, not a panic.
    let gds = dir.path().join("out.gds");
    let run = rectilis(&["clip", s(&input), "--box", b, "-o", s(&gds)]);
    assert_eq!(run.code, 2, "{}", run.stderr);
    assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
    assert!(!gds.exists());
}

fn skewed_oasis(cols: u64, rows: u64) -> Vec<u8> {
    let rect = rectilis_oasis::Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: p(0, 0),
        width: 3,
        height: 3,
        repetition: None,
        properties: vec![],
    });
    let place = rectilis_oasis::Element::Placement(rectilis_oasis::Placement {
        cell: rectilis_oasis::NameRef::Name("U".into()),
        at: p(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: Some(rectilis_oasis::Repetition::Grid {
            cols,
            rows,
            col_step: p(2, 1),
            row_step: p(0, 2),
        }),
        properties: vec![],
    });
    let cell = |name: &str, elements| Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    };
    oasis_bytes_of(vec![cell("U", vec![rect]), cell("TOP", vec![place])])
}

#[test]
fn huge_skewed_array_costs_the_ring_not_the_area() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("skew.oas");
    fs::write(&input, skewed_oasis(1 << 20, 1 << 20)).unwrap();
    let out = dir.path().join("out.oas");
    let run = rectilis(&[
        "--json",
        "clip",
        s(&input),
        "--box",
        "0,0,100001,100001",
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    // The ring is a few copies per row at most; the area is billions of copies.
    assert!(v["instances_flattened"].as_u64().unwrap() < 400_000, "{v}");
    assert_eq!(v["dropped"]["degenerate_cuts"], 0, "{v}");
}

#[test]
fn skewed_array_wholly_inside_stays_one_reference() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("skew.oas");
    fs::write(&input, skewed_oasis(1024, 1024)).unwrap();
    let out = dir.path().join("out.oas");
    let run = rectilis(&[
        "--json",
        "clip",
        s(&input),
        "--box",
        "-10,-10,100000,100000",
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["instances_kept"], 1, "{v}");
    assert_eq!(v["instances_flattened"], 0, "{v}");
    let parsed = parse_oasis(&fs::read(&out).unwrap(), &ReadOptions::default()).unwrap();
    let top = parsed.cells.iter().find(|c| c.name == "TOP").unwrap();
    let rectilis_oasis::Element::Placement(pl) = &top.elements[0] else {
        panic!("not a placement");
    };
    assert_eq!(pl.repetition.as_ref().map(|r| r.count()), Some(1024 * 1024));
}
