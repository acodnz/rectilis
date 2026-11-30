// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis diff`: what two layouts do not share, and the exit code a gate reads.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, NameMode, OasisLibrary, Rectangle, Validation, WriteOptions, write_oasis,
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

fn rectangle(layer: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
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

fn polygon(layer: u64, points: Vec<Point>) -> Element {
    Element::Polygon(rectilis_oasis::Polygon {
        layer,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    })
}

/// Writes `name.oas` in `dir`: one cell TOP holding `elements`, at `unit` grid steps per micron.
fn write_oas(dir: &Path, name: &str, unit: f64, elements: Vec<Element>) -> PathBuf {
    write_oas_named(dir, name, unit, vec![], elements)
}

/// The same, carrying OASIS LAYERNAME records (19), which is where a file's own layer names come
/// from.
fn write_oas_named(
    dir: &Path,
    name: &str,
    unit: f64,
    layer_names: Vec<rectilis_oasis::LayerName>,
    elements: Vec<Element>,
) -> PathBuf {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit,
        cells: vec![Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
        layer_names,
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let options = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    path
}

/// A library of several named cells, so a placement can be written.
fn write_cells(dir: &Path, name: &str, cells: Vec<(&str, Vec<Element>)>) -> PathBuf {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: cells
            .into_iter()
            .map(|(n, elements)| Cell {
                name: n.into(),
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
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &options, &mut bytes).unwrap();
    let path = dir.join(format!("{name}.oas"));
    fs::write(&path, &bytes).unwrap();
    path
}

/// A placement of `name` turned by `angle_deg`.
fn turned_placement(name: &str, angle_deg: f64) -> Element {
    Element::Placement(rectilis_oasis::Placement {
        cell: rectilis_oasis::NameRef::Name(name.into()),
        at: Point::new(0, 0),
        flip: false,
        magnification: 1.0,
        angle_deg,
        repetition: None,
        properties: vec![],
    })
}

#[test]
fn two_files_that_agree_exit_zero_and_report_no_difference() {
    let dir = tempfile::tempdir().unwrap();
    let shapes = vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 10, 10, 20, 20)];
    let a = write_oas(dir.path(), "a", 1000.0, shapes.clone());
    let b = write_oas(dir.path(), "b", 1000.0, shapes);
    let run = rectilis(&["diff", s(&a), s(&b), "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let v = run.json();
    assert_eq!(v["different"], Value::Bool(false));
    assert_eq!(v["area"], 0);
    assert_eq!(v["layers"].as_array().unwrap().len(), 0);
}

/// Exit 4 is the gate: the run worked, and the two layouts differ.
#[test]
fn an_edited_file_exits_four_and_names_the_layer_and_the_area() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(dir.path(), "a", 1000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(1, 50, 0, 100, 100)]);
    let run = rectilis(&["diff", s(&a), s(&b), "--json"]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let v = run.json();
    assert_eq!(v["different"], Value::Bool(true));
    assert_eq!(v["area"], 2 * 50 * 100);
    let layers = v["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0]["layer"], 1);
    assert_eq!(layers[0]["datatype"], 0);
    assert_eq!(layers[0]["area"], 2 * 50 * 100);
    assert_eq!(layers[0]["bbox"], serde_json::json!([0, 0, 150, 100]));
}

#[test]
fn the_text_report_says_which_layer_differs_and_by_how_much() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(dir.path(), "a", 1000.0, vec![rectangle(3, 0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(3, 50, 0, 100, 100)]);
    let run = rectilis(&["diff", s(&a), s(&b)]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    // One `name: value` line per field, as every other command renders a result.
    for part in [
        "different: true",
        "area: 10000",
        "layers[0].layer: 3",
        "layers[0].datatype: 0",
        "layers[0].area: 10000",
        "layers[0].bbox: 0, 0, 150, 100",
    ] {
        assert!(
            run.stdout.contains(part),
            "{part:?} missing from {}",
            run.stdout
        );
    }
}

/// `--box` bounds the comparison, so a gate can ask about one area of a die.
#[test]
fn a_box_bounds_what_is_compared() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), rectangle(1, 5_000, 0, 10, 10)],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    // The difference is at 5,000; a box short of it finds nothing.
    let near = rectilis(&["diff", s(&a), s(&b), "--box", "0,0,1000,1000", "--json"]);
    assert_eq!(near.code, 0, "{}{}", near.stdout, near.stderr);
    assert_eq!(near.json()["different"], Value::Bool(false));
    // A box that reaches it finds it.
    let far = rectilis(&["diff", s(&a), s(&b), "--box", "0,0,10000,10000", "--json"]);
    assert_eq!(far.code, 4, "{}{}", far.stdout, far.stderr);
    assert_eq!(far.json()["area"], 10 * 10);
}

/// However finely the area is cut, the answer is the same; only the number of queries changes.
#[test]
fn the_region_side_does_not_change_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![rectangle(1, 0, 0, 1_000, 500)],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(1, 0, 0, 400, 500)]);
    let mut counts = Vec::new();
    for side in ["97", "250", "100000"] {
        let run = rectilis(&["diff", s(&a), s(&b), "--region-side", side, "--json"]);
        assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
        let v = run.json();
        assert_eq!(v["area"], 600 * 500, "region side {side}");
        counts.push(v["regions_compared"].as_u64().unwrap());
    }
    assert!(
        counts[0] > counts[1] && counts[1] > counts[2],
        "a smaller region side means more queries: {counts:?}"
    );
}

#[test]
fn two_files_whose_database_units_differ_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(dir.path(), "a", 1000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", 2000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    let run = rectilis(&["diff", s(&a), s(&b), "--json"]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    let said = run.json()["error"].as_str().unwrap().to_string();
    assert!(said.contains("database unit"), "{said}");
}

/// `--sliver` tells grid noise from an edit by width, not by area.
#[test]
fn the_sliver_option_drops_a_thin_difference_and_keeps_a_wide_one() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![rectangle(1, 0, 0, 1_000, 1), rectangle(2, 0, 0, 20, 20)],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![]);
    // Without it, both the long thin strip and the small square are differences.
    let all = rectilis(&["diff", s(&a), s(&b), "--json"]);
    assert_eq!(all.code, 4, "{}{}", all.stdout, all.stderr);
    assert_eq!(all.json()["area"], 1_000 + 20 * 20);
    // With it, the strip is noise and the square - smaller in area - is not.
    let kept = rectilis(&["diff", s(&a), s(&b), "--sliver", "1", "--json"]);
    assert_eq!(kept.code, 4, "{}{}", kept.stdout, kept.stderr);
    let v = kept.json();
    assert_eq!(v["area"], 20 * 20);
    assert_eq!(v["sliver"], 1);
    let layers = v["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0]["layer"], 2);
    // A sliver wide enough drops everything, and then the two agree: exit 0.
    let none = rectilis(&["diff", s(&a), s(&b), "--sliver", "20", "--json"]);
    assert_eq!(none.code, 0, "{}{}", none.stdout, none.stderr);
    assert_eq!(none.json()["different"], Value::Bool(false));
}

/// `--out` writes the difference as a layout, so it can be opened beside the originals. Checked
/// by indexing what was written and asking it for the same area the diff reported.
#[test]
fn the_difference_is_written_as_a_layout_and_holds_the_same_area() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), rectangle(7, 500, 500, 40, 40)],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(1, 50, 0, 100, 100)]);
    let out = dir.path().join("difference.oas");
    let run = rectilis(&["diff", s(&a), s(&b), "--out", s(&out), "--json"]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let reported = run.json()["area"].as_u64().unwrap();
    assert_eq!(reported, 2 * 50 * 100 + 40 * 40);
    assert!(out.exists(), "nothing was written");

    // What was written is a layout: index it, and a diff of it against an empty file must report
    // the same area on the same layers. That is the difference's own geometry, checked by the
    // same engine that produced it.
    let empty = write_oas(dir.path(), "empty", 1000.0, vec![]);
    let again = rectilis(&["diff", s(&out), s(&empty), "--json"]);
    assert_eq!(again.code, 4, "{}{}", again.stdout, again.stderr);
    let v = again.json();
    assert_eq!(v["area"].as_u64().unwrap(), reported);
    let layers: Vec<u64> = v["layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["layer"].as_u64().unwrap())
        .collect();
    assert_eq!(layers, vec![1, 7]);
}

/// A difference the output format cannot hold leaves **no file behind**.
///
/// `--out` writes region by region as the walk finds them, so a shape the format refuses is found
/// with part of the file already written. The refusal is reported, and the half-written file must
/// not be left where a reader would find it: a difference file is opened beside the originals and
/// believed, and a truncated one is a quietly wrong answer of exactly the kind this tool exists to
/// prevent. `clip` and `filter` already get this right by returning the error from inside
/// `write_output`, which deletes the temporary; `diff` carried it out in a variable instead.
///
/// GDSII holds a layer number in sixteen bits, so a layer above 65535 is the cheapest shape no
/// GDSII file can hold.
#[test]
fn a_difference_the_format_cannot_hold_leaves_no_file_behind() {
    let dir = tempfile::tempdir().unwrap();
    // The first layer is written, then the second is refused: the file is part-written when the
    // refusal happens, which is the case that matters.
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![
            rectangle(1, 0, 0, 100, 100),
            rectangle(70_000, 500, 500, 40, 40),
        ],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![]);
    let out = dir.path().join("difference.gds");
    let run = rectilis(&["diff", s(&a), s(&b), "--out", s(&out), "--json"]);
    // Exit 2 and not 3: a value the format cannot hold is a problem with the input, which is the
    // judgement `write_err` makes and the code `clip` and `filter` already give for the same
    // refusal. `diff` reported it as I/O because the error was carried out of the walk in a
    // variable and re-wrapped, which is the same slip that left the file behind.
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    // With `--json` the refusal is the `error` member rather than a line on stderr.
    assert!(
        run.stdout.contains("65535"),
        "the message must name the limit: {}",
        run.stdout
    );
    assert!(
        !out.exists(),
        "a half-written difference was left at {}",
        out.display()
    );
}

/// Nothing is written for a pair that agrees, and the exit code still says so.
#[test]
fn no_difference_writes_a_layout_with_nothing_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let shapes = vec![rectangle(1, 0, 0, 100, 100)];
    let a = write_oas(dir.path(), "a", 1000.0, shapes.clone());
    let b = write_oas(dir.path(), "b", 1000.0, shapes);
    let out = dir.path().join("none.oas");
    let run = rectilis(&["diff", s(&a), s(&b), "--out", s(&out), "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert!(out.exists(), "a readable layout is written either way");
    let empty = write_oas(dir.path(), "empty", 1000.0, vec![]);
    let again = rectilis(&["diff", s(&out), s(&empty), "--json"]);
    assert_eq!(again.code, 0, "{}{}", again.stdout, again.stderr);
}

/// The output cannot be one of the inputs, and its extension must be one the writers know.
#[test]
fn a_bad_output_path_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(dir.path(), "a", 1000.0, vec![rectangle(1, 0, 0, 10, 10)]);
    let b = write_oas(dir.path(), "b", 1000.0, vec![]);
    let onto_input = rectilis(&["diff", s(&a), s(&b), "--out", s(&a)]);
    assert_eq!(
        onto_input.code, 1,
        "{}{}",
        onto_input.stdout, onto_input.stderr
    );
    let wrong_kind = dir.path().join("difference.png");
    let bad = rectilis(&["diff", s(&a), s(&b), "--out", s(&wrong_kind)]);
    assert_eq!(bad.code, 1, "{}{}", bad.stdout, bad.stderr);
}

/// One polygon the boolean engine cannot take must not stop a die being compared on every other
/// layer. The report carries both: the difference it found and the layer it could not judge. The
/// exit code is 2, not 4 and not 0, because the run is not a verdict on the whole layout.
#[test]
fn an_unsupported_layer_is_reported_with_the_rest_and_exits_two() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![
            rectangle(1, 0, 0, 100, 100),
            polygon(
                4,
                vec![Point::new(0, 0), Point::new(100, 0), Point::new(0, 100)],
            ),
        ],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(1, 50, 0, 100, 100)]);
    let run = rectilis(&["diff", s(&a), s(&b), "--json"]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    let v = run.json();
    assert_eq!(v["complete"], Value::Bool(false));
    assert_eq!(v["different"], Value::Bool(true));
    // The layer it could compare is still reported.
    assert_eq!(v["area"], 2 * 50 * 100);
    assert_eq!(v["layers"].as_array().unwrap()[0]["layer"], 1);
    // And the one it could not is named, with the side and where to look.
    let refused = v["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["layer"], 4);
    assert_eq!(refused[0]["side"], "first");
    assert_eq!(refused[0]["at"], serde_json::json!([0, 0, 100, 100]));
}

/// `--skip-unsupported` says "I know, compare what you can": the refusals are still reported and
/// the exit code becomes the verdict on the layers it did compare.
#[test]
fn skip_unsupported_turns_a_refusal_into_a_verdict_on_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let triangle = polygon(
        4,
        vec![Point::new(0, 0), Point::new(100, 0), Point::new(0, 100)],
    );
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), triangle.clone()],
    );
    let differs = write_oas(
        dir.path(),
        "differs",
        1000.0,
        vec![rectangle(1, 50, 0, 100, 100)],
    );
    let run = rectilis(&["diff", s(&a), s(&differs), "--skip-unsupported", "--json"]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let v = run.json();
    assert_eq!(v["complete"], Value::Bool(false));
    assert_eq!(v["refused"].as_array().unwrap().len(), 1);

    // Two files that are the same, triangle and all. Nothing needs comparing, so the layer the
    // engine cannot take never has to be, and the verdict is complete: the fingerprint answers a
    // question the geometry could not. `--skip-unsupported` makes no difference to it.
    let agrees = write_oas(
        dir.path(),
        "agrees",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), triangle],
    );
    let clean = rectilis(&["diff", s(&a), s(&agrees), "--json"]);
    assert_eq!(clean.code, 0, "{}{}", clean.stdout, clean.stderr);
    let v = clean.json();
    assert_eq!(v["different"], Value::Bool(false));
    assert_eq!(v["skipped_identical"], Value::Bool(true));
    assert_eq!(v["complete"], Value::Bool(true));
    assert_eq!(v["refused"].as_array().unwrap().len(), 0);

    // Without the whole-file shortcut the hierarchy still answers it, region by region: the two
    // files share every region, so the layer the engine cannot take never has to be compared and
    // the verdict is still complete. Nothing was compared, and nothing needed to be.
    let by_region = rectilis(&["diff", s(&a), s(&agrees), "--no-skip-identical", "--json"]);
    assert_eq!(
        by_region.code, 0,
        "{}{}",
        by_region.stdout, by_region.stderr
    );
    let v = by_region.json();
    assert_eq!(v["complete"], Value::Bool(true));
    assert_eq!(v["refused"].as_array().unwrap().len(), 0);
    assert_eq!(v["regions_compared"], 0);

    // Compared the long way round, with both shortcuts off, the same pair cannot judge layer 4 at
    // all: exit 2, and the refusal named. The three answers do not disagree - the shortcuts know
    // more, because a fingerprint can tell two shapes apart that the boolean engine cannot take.
    let long = rectilis(&[
        "diff",
        s(&a),
        s(&agrees),
        "--no-skip-identical",
        "--no-skip-shared",
        "--json",
    ]);
    assert_eq!(long.code, 2, "{}{}", long.stdout, long.stderr);
    let v = long.json();
    assert_eq!(v["different"], Value::Bool(false));
    assert_eq!(v["complete"], Value::Bool(false));
    assert_eq!(v["refused"].as_array().unwrap().len(), 1);
}

/// A placement the database grid cannot hold makes the run exit 2, not 0 or 4, and the report
/// names the cell. It is the same contract as a refusal - the answer is not a verdict on the whole
/// of what is there - and it has to be read from the exit code, because a gate parses nothing.
#[test]
fn a_rounded_placement_exits_two_and_names_the_cell() {
    let dir = tempfile::tempdir().unwrap();
    let diamond = polygon(
        1,
        vec![
            Point::new(0, 10),
            Point::new(10, 0),
            Point::new(20, 10),
            Point::new(10, 20),
        ],
    );
    let lib = write_cells(
        dir.path(),
        "turned",
        vec![
            ("TOP", vec![turned_placement("D", 45.0)]),
            ("D", vec![diamond]),
        ],
    );
    let empty = write_oas(dir.path(), "empty", 1000.0, vec![]);

    let run = rectilis(&["diff", s(&lib), s(&empty), "--json"]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    let v = run.json();
    assert_eq!(v["complete"], Value::Bool(false));
    assert_eq!(v["different"], Value::Bool(true));
    let rounded = v["rounded"].as_array().unwrap();
    assert_eq!(rounded.len(), 1);
    assert_eq!(rounded[0]["cell"], "D");
    assert_eq!(rounded[0]["side"], "first");
    // The area is still given, with the warning beside it. The diamond's own area is 200.
    assert_eq!(v["area"], 196);

    // `--skip-unsupported` is how a caller says it knows, as it is for a refusal.
    let known = rectilis(&["diff", s(&lib), s(&empty), "--skip-unsupported", "--json"]);
    assert_eq!(known.code, 4, "{}{}", known.stdout, known.stderr);
    assert_eq!(known.json()["complete"], Value::Bool(false));
}

/// The flag that chooses the other boolean engine, and the two things it has to refuse rather than
/// answer. A diamond written as geometry - not under a turned placement, which is the rounding
/// case above - is what the default engine cannot take at all.
#[test]
fn the_octilinear_flag_compares_what_the_default_engine_refuses() {
    let dir = tempfile::tempdir().unwrap();
    // Half-diagonals of ten about (20, 20): an area of 200 square units exactly, which is the
    // shape a report of whole square units can only round.
    let diamond = polygon(
        1,
        vec![
            Point::new(30, 20),
            Point::new(20, 30),
            Point::new(10, 20),
            Point::new(20, 10),
        ],
    );
    let a = write_oas(dir.path(), "diamond", 1000.0, vec![diamond]);
    let empty = write_oas(dir.path(), "empty", 1000.0, vec![]);

    // The default engine refuses the layer, so the run is not a verdict: exit 2.
    let refused = rectilis(&["diff", s(&a), s(&empty), "--json"]);
    assert_eq!(refused.code, 2, "{}{}", refused.stdout, refused.stderr);
    let v = refused.json();
    assert_eq!(v["complete"], Value::Bool(false));
    assert_eq!(v["octilinear"], Value::Bool(false));
    assert_eq!(v["refused"].as_array().unwrap().len(), 1);
    assert!(v.get("area_eighths").is_none(), "{v}");

    // The octilinear engine takes it, exactly, and says so in the unit it is exact in.
    let taken = rectilis(&["diff", s(&a), s(&empty), "--octilinear", "--json"]);
    assert_eq!(taken.code, 4, "{}{}", taken.stdout, taken.stderr);
    let v = taken.json();
    assert_eq!(v["complete"], Value::Bool(true));
    assert_eq!(v["octilinear"], Value::Bool(true));
    assert_eq!(v["refused"].as_array().unwrap().len(), 0);
    assert_eq!(v["area_eighths"], 200 * 8);
    // The field is renamed and not reused, so a reader of the old one finds nothing rather than a
    // figure eight times what it meant.
    assert!(v.get("area").is_none(), "{v}");
    let layers = v["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0]["area_eighths"], 200 * 8);
    assert!(layers[0].get("area").is_none(), "{}", layers[0]);
    // The box of an octilinear difference is in whole units, rounded outward, so it still bounds
    // what it reports: the diamond reaches ten units either way from its centre.
    assert_eq!(layers[0]["bbox"], serde_json::json!([10, 10, 30, 30]));

    // The text report is what a person reads, and it names the unit for the same reason the JSON
    // does: a line reading `area: 1600` would be eight times the area of the diamond.
    let read = rectilis(&["diff", s(&a), s(&empty), "--octilinear"]);
    assert_eq!(read.code, 4, "{}{}", read.stdout, read.stderr);
    assert!(
        read.stdout.contains("area_eighths: 1600"),
        "the text report should name the unit: {}",
        read.stdout
    );
    assert!(
        !read.stdout.contains("area: "),
        "the text report should not name a unit it did not measure in: {}",
        read.stdout
    );
}

#[test]
fn the_two_engines_report_the_same_area_on_rectilinear_input() {
    // The oracle, through the command: eight eighths are one square unit, and a caller can check
    // the new engine against the old one without reading any Rust.
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "first",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 10, 10, 30, 70)],
    );
    let b = write_oas(
        dir.path(),
        "second",
        1000.0,
        vec![rectangle(1, 40, 0, 100, 100)],
    );

    let flat = rectilis(&["diff", s(&a), s(&b), "--json"]);
    let oct = rectilis(&["diff", s(&a), s(&b), "--octilinear", "--json"]);

    assert_eq!(flat.code, 4, "{}{}", flat.stdout, flat.stderr);
    assert_eq!(oct.code, 4, "{}{}", oct.stdout, oct.stderr);
    let (flat, oct) = (flat.json(), oct.json());
    let units = flat["area"].as_u64().expect("an area in whole units");
    assert!(units > 0, "the fixture should differ");
    assert_eq!(oct["area_eighths"], units * 8);
    assert_eq!(flat["layers"].as_array().unwrap().len(), 2);
    assert_eq!(oct["layers"].as_array().unwrap().len(), 2);
}

#[test]
fn the_octilinear_flag_takes_a_sliver_rule_and_writes_a_difference_that_needs_no_rounding() {
    // The rule reaches this engine now that it can open a region. Writing the geometry is no
    // longer a usage error either: `--out` writes it rounded outward, and for a difference that is
    // already on whole units - which this one is, the engine having merely been asked for - there
    // is nothing to round and `out_rounded` says so.
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "first",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100)],
    );
    let b = write_oas(
        dir.path(),
        "second",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 101)],
    );

    let slivered = rectilis(&[
        "diff",
        s(&a),
        s(&b),
        "--octilinear",
        "--sliver",
        "3",
        "--json",
    ]);
    // A strip one unit high is noise from the grid, so the rule drops it and the two agree: exit
    // 0, with nothing in it, in eighths.
    assert_eq!(slivered.code, 0, "{}{}", slivered.stdout, slivered.stderr);
    let v = slivered.json();
    assert_eq!(v["area_eighths"], 0);
    assert_eq!(v["octilinear"], Value::Bool(true));
    assert_eq!(v["different"], Value::Bool(false));

    // Writing the geometry is no longer refused. This difference is rectilinear even though the
    // octilinear engine found it, so nothing had to be rounded and the report says so.
    let out = dir.path().join("difference.oas");
    let written = rectilis(&[
        "diff",
        s(&a),
        s(&b),
        "--octilinear",
        "-o",
        s(&out),
        "--json",
    ]);
    assert_eq!(written.code, 4, "{}{}", written.stdout, written.stderr);
    assert!(out.exists(), "the geometry should have been written");
    assert_eq!(written.json()["out_rounded"], Value::Bool(false));

    // `--out-inner` brackets a rounding, so it is a usage error without `--octilinear` and a usage
    // error without `--out`: exit 1 either way, and nothing written.
    let no_oct = rectilis(&[
        "diff",
        s(&a),
        s(&b),
        "-o",
        s(&dir.path().join("x.oas")),
        "--out-inner",
        s(&dir.path().join("y.oas")),
        "--json",
    ]);
    assert_eq!(no_oct.code, 1, "{}{}", no_oct.stdout, no_oct.stderr);
    assert!(!dir.path().join("x.oas").exists());
    let no_out = rectilis(&[
        "diff",
        s(&a),
        s(&b),
        "--octilinear",
        "--out-inner",
        s(&dir.path().join("z.oas")),
        "--json",
    ]);
    assert_eq!(no_out.code, 1, "{}{}", no_out.stdout, no_out.stderr);
    assert!(!dir.path().join("z.oas").exists());

    // The control: the same sliver rule is taken by the engine that can open a region.
    let taken = rectilis(&["diff", s(&a), s(&b), "--sliver", "3", "--json"]);
    assert_eq!(taken.code, 0, "{}{}", taken.stdout, taken.stderr);
    assert_eq!(taken.json()["area"], 0);
}

/// The pair `--out` and `--out-inner` write brackets the exact difference.
///
/// The fixture is two triangles whose hypotenuses have **opposite** slope and intercepts of
/// different parity - `y = x` and `y = -x + 31` cross at (15.5, 15.5) - because that is the only
/// way a vertex lands on a half unit. A difference made by moving a parallel edge has none, and
/// nor has one from an even displacement, so a fixture that looks adversarial can easily reach
/// nothing at all.
///
/// The two written files are measured the way the rectilinear golden test measures its one: index
/// what was written and diff it against an empty file of the same unit, which gives the union of
/// the polygons rather than their sum - the outward ones overlap where they grew into each other.
#[test]
fn the_written_pair_brackets_an_octilinear_difference() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![polygon(
            1,
            vec![Point::new(0, 0), Point::new(40, 0), Point::new(40, 40)],
        )],
    );
    let b = write_oas(
        dir.path(),
        "b",
        1000.0,
        vec![polygon(
            1,
            vec![Point::new(31, 0), Point::new(31, 31), Point::new(0, 31)],
        )],
    );
    let outer = dir.path().join("outer.oas");
    let inner = dir.path().join("inner.oas");
    let run = rectilis(&[
        "diff",
        s(&a),
        s(&b),
        "--octilinear",
        "-o",
        s(&outer),
        "--out-inner",
        s(&inner),
        "--json",
    ]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let v = run.json();
    let eighths = v["area_eighths"].as_u64().expect("an area in eighths");
    assert!(eighths > 0, "the fixture must differ");
    // The fixture must reach the case, or the bracket would be about nothing.
    assert_eq!(
        v["out_rounded"],
        Value::Bool(true),
        "nothing was rounded, so this fixture does not test the pair: {}",
        run.stdout
    );
    assert!(
        outer.exists() && inner.exists(),
        "both files should be written"
    );

    // Each written file's own area, by the engine that produced it. The rounding keeps every
    // slope, so the written geometry is still octilinear and `--octilinear` reads it back: a tool
    // that cannot compare its own output cannot check its own work, which is the objection that
    // ruled out halving the output's database unit.
    let empty = write_oas(dir.path(), "empty", 1000.0, vec![]);
    let eighths_of = |p: &std::path::Path| -> u64 {
        let again = rectilis(&["diff", s(p), s(&empty), "--octilinear", "--json"]);
        assert!(
            again.code == 4 || again.code == 0,
            "{}{}",
            again.stdout,
            again.stderr
        );
        let v = again.json();
        assert_eq!(
            v["complete"],
            Value::Bool(true),
            "the written file should be readable by the engine that wrote it: {}",
            again.stdout
        );
        v["area_eighths"].as_u64().unwrap_or(0)
    };
    let (out_area, in_area) = (eighths_of(&outer), eighths_of(&inner));
    assert!(
        out_area >= eighths,
        "the outer holds {out_area} eighths and the difference is {eighths}"
    );
    assert!(
        in_area <= eighths,
        "the inner holds {in_area} eighths and the difference is {eighths}"
    );
    // And the bracket must be a bracket rather than two copies of the same thing, or the rounding
    // would not have been worth reporting.
    assert!(
        in_area < out_area,
        "inner {in_area} against outer {out_area}"
    );
}

/// `--layers` compares the layers named and leaves the rest unread.
///
/// A reviewer's question is usually about the metals: implants and fill change for reasons nobody
/// is reviewing, and a whole-file answer buries the one difference that matters. The filter is
/// not a trim of the answer - what is left out is never queried - so comparing one layer costs
/// one layer, which is the point of having it rather than grepping the report.
#[test]
fn comparing_some_layers_leaves_the_rest_unread() {
    let dir = tempfile::tempdir().unwrap();
    let before = write_oas(
        dir.path(),
        "before",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 0, 0, 100, 100)],
    );
    // Only layer 2 moved. Layer 1 is the same in both.
    let after = write_oas(
        dir.path(),
        "after",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 50, 0, 100, 100)],
    );

    // Without the filter, the difference is found.
    let whole = rectilis(&["diff", s(&before), s(&after), "--json"]);
    assert_eq!(whole.code, 4, "{}{}", whole.stdout, whole.stderr);

    // Asking about layer 1 alone is clean, because layer 2 is never read.
    let metals = rectilis(&["diff", s(&before), s(&after), "--layers", "1/0", "--json"]);
    assert_eq!(metals.code, 0, "{}{}", metals.stdout, metals.stderr);
    assert_eq!(metals.json()["area"], 0);
    assert_eq!(
        metals.json()["layers"].as_array().map(Vec::len),
        Some(0),
        "no layer differed"
    );

    // And asking about layer 2 alone finds the whole of it.
    let only_two = rectilis(&["diff", s(&before), s(&after), "--layers", "2/0", "--json"]);
    assert_eq!(only_two.code, 4, "{}{}", only_two.stdout, only_two.stderr);
    assert_eq!(
        only_two.json()["area"],
        whole.json()["area"],
        "the filtered answer is the whole difference, since only layer 2 moved"
    );
}

/// A layer list that resolves to no layer is refused as a usage error, as an empty list is from
/// Python, C and C++: a comparison of nothing would exit 0 on two files that differ.
#[test]
fn a_layer_list_that_names_no_layer_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let before = write_oas(
        dir.path(),
        "before",
        1000.0,
        vec![rectangle(1, 0, 0, 100, 100)],
    );
    let after = write_oas(
        dir.path(),
        "after",
        1000.0,
        vec![rectangle(1, 50, 0, 100, 100)],
    );
    let run = rectilis(&["diff", s(&before), s(&after), "--layers", "99", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["code"], "invalid_argument", "{}", run.stdout);
}

/// A layer name works where numbers do, on a file that carries its own names.
#[test]
fn comparing_by_layer_name_reads_the_files_own_table() {
    let dir = tempfile::tempdir().unwrap();
    let names = vec![rectilis_oasis::LayerName {
        name: "met2".into(),
        text: false,
        layers: (2, 2),
        types: (0, 0),
    }];
    let before = write_oas_named(
        dir.path(),
        "named_before",
        1000.0,
        names.clone(),
        vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 0, 0, 100, 100)],
    );
    let after = write_oas_named(
        dir.path(),
        "named_after",
        1000.0,
        names,
        vec![rectangle(1, 0, 0, 100, 100), rectangle(2, 50, 0, 100, 100)],
    );

    let run = rectilis(&["diff", s(&before), s(&after), "--layers", "met2", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["layers"][0]["layer"], 2);
}

/// Each line of a findings file as the rule, the side that alone covers it, the box of its
/// outline, the number of rings and the signed area of the rings, sorted, so two files are compared by what they say rather than by
/// the order the walk met the pieces in.
fn rows(path: &Path) -> Vec<(String, String, [i64; 4], usize, i64)> {
    let mut out: Vec<_> = fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let v: Value = serde_json::from_str(line).unwrap();
            let rings = v["piece"].as_array().unwrap();
            let point = |p: &Value| (p[0].as_i64().unwrap(), p[1].as_i64().unwrap());
            let outline: Vec<(i64, i64)> = rings[0].as_array().unwrap().iter().map(point).collect();
            let xs = outline.iter().map(|p| p.0);
            let ys = outline.iter().map(|p| p.1);
            let bbox = [
                xs.clone().min().unwrap(),
                ys.clone().min().unwrap(),
                xs.max().unwrap(),
                ys.max().unwrap(),
            ];
            let area2: i64 = rings
                .iter()
                .map(|ring| {
                    let pts: Vec<(i64, i64)> = ring.as_array().unwrap().iter().map(point).collect();
                    (0..pts.len())
                        .map(|i| {
                            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                            a.0 * b.1 - b.0 * a.1
                        })
                        .sum::<i64>()
                })
                .sum();
            (
                v["rule"].as_str().unwrap().to_string(),
                v["side"].as_str().unwrap().to_string(),
                bbox,
                rings.len(),
                area2 / 2,
            )
        })
        .collect();
    out.sort();
    out
}

/// A known edit comes back as exactly the pieces it made, each on the side that alone covers it:
/// a move leaves two strips on its layer, one removed and one added, a long shape taken away is
/// one piece however many regions it crosses, a square cut out of a square is one piece with a
/// hole, and a square moved by its own width is two pieces that touch, one of each side. The same
/// rows at every region side.
#[test]
fn the_difference_is_written_as_one_finding_per_piece_per_layer_per_side() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![
            rectangle(1, 0, 0, 100, 100),
            rectangle(2, 0, 200, 2_000, 50),
            rectangle(3, 3_000, 0, 300, 300),
            rectangle(4, 5_000, 0, 100, 100),
        ],
    );
    let b = write_oas(
        dir.path(),
        "b",
        1000.0,
        vec![
            rectangle(1, 50, 0, 100, 100),
            rectangle(3, 3_100, 100, 100, 100),
            rectangle(4, 5_100, 0, 100, 100),
        ],
    );
    let row = |layer: u64, side: &str, bbox: [i64; 4], rings: usize, area: i64| {
        (
            format!("diff {layer}/0"),
            side.to_string(),
            bbox,
            rings,
            area,
        )
    };
    let expected = vec![
        row(1, "first", [0, 0, 50, 100], 1, 50 * 100),
        row(1, "second", [100, 0, 150, 100], 1, 50 * 100),
        row(2, "first", [0, 200, 2_000, 250], 1, 2_000 * 50),
        row(3, "first", [3_000, 0, 3_300, 300], 2, 300 * 300 - 100 * 100),
        row(4, "first", [5_000, 0, 5_100, 100], 1, 100 * 100),
        row(4, "second", [5_100, 0, 5_200, 100], 1, 100 * 100),
    ];
    for side in ["97", "250", "100000"] {
        let findings = dir.path().join(format!("diff-{side}.jsonl"));
        let run = rectilis(&[
            "diff",
            s(&a),
            s(&b),
            "--region-side",
            side,
            "--findings",
            s(&findings),
            "--json",
        ]);
        assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
        let v = run.json();
        assert_eq!(v["pieces"], 6, "region side {side}");
        assert_eq!(v["findings"], s(&findings));
        assert_eq!(rows(&findings), expected, "region side {side}");
    }
}

/// Two squares taken away that meet at a single corner are one piece, and its finding is one
/// outline round both: the box of the first ring is the box of the piece. The same at every
/// region side, including one whose cuts cross at the corner itself.
#[test]
fn squares_meeting_at_a_corner_are_one_finding_with_one_outline() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(
        dir.path(),
        "a",
        1000.0,
        vec![
            rectangle(1, 0, 0, 100, 100),
            rectangle(1, 100, 100, 100, 100),
            rectangle(2, 0, 300, 300, 10),
        ],
    );
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(2, 0, 300, 300, 10)]);
    let expected = vec![(
        "diff 1/0".to_string(),
        "first".to_string(),
        [0, 0, 200, 200],
        1,
        2 * 100 * 100,
    )];
    for side in ["97", "100", "250", "100000"] {
        let findings = dir.path().join(format!("corner-{side}.jsonl"));
        let run = rectilis(&[
            "diff",
            s(&a),
            s(&b),
            "--region-side",
            side,
            "--findings",
            s(&findings),
            "--json",
        ]);
        assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
        assert_eq!(run.json()["pieces"], 1, "region side {side}");
        assert_eq!(rows(&findings), expected, "region side {side}");
    }
}

#[test]
fn a_file_against_itself_writes_no_findings() {
    let dir = tempfile::tempdir().unwrap();
    let shapes = vec![
        rectangle(1, 0, 0, 100, 100),
        rectangle(2, 0, 200, 2_000, 50),
    ];
    let a = write_oas(dir.path(), "a", 1000.0, shapes.clone());
    let b = write_oas(dir.path(), "b", 1000.0, shapes);
    let findings = dir.path().join("none.jsonl");
    let run = rectilis(&["diff", s(&a), s(&b), "--findings", s(&findings), "--json"]);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["pieces"], 0);
    assert_eq!(fs::read_to_string(&findings).unwrap(), "");
}

/// The file is the one `check --findings` writes, so the commands that read a check's findings
/// read it unchanged: `compare` of nothing against it calls every piece new.
#[test]
fn the_findings_of_a_difference_are_read_as_a_checks_are() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_oas(dir.path(), "a", 1000.0, vec![rectangle(1, 0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", 1000.0, vec![rectangle(1, 50, 0, 100, 100)]);
    let findings = dir.path().join("diff.jsonl");
    let run = rectilis(&["diff", s(&a), s(&b), "--findings", s(&findings)]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let empty = dir.path().join("empty.jsonl");
    fs::write(&empty, "").unwrap();
    let run = rectilis(&["compare", s(&empty), s(&findings), "--json"]);
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["places"]["new"], 2, "{}", run.stdout);
}

#[test]
fn findings_of_an_octilinear_difference_are_refused_before_anything_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let findings = dir.path().join("diff.jsonl");
    let run = rectilis(&[
        "diff",
        "missing-a.oas",
        "missing-b.oas",
        "--octilinear",
        "--findings",
        s(&findings),
    ]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(!findings.exists());
}
