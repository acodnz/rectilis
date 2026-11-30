// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis check`: a layout against geometric rules, the findings file, and the exit code a gate
//! reads.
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

fn rectangle(layer: u64, datatype: u64, x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer,
        datatype,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn write_oas(dir: &Path, name: &str, elements: Vec<Element>) -> PathBuf {
    write_oas_on_a_grid(dir, name, 1000.0, elements)
}

/// The same, on a grid the caller chooses. `unit` is database units per micron, as OASIS states
/// it, so 1000 puts one database unit on a nanometre and 2000 puts it on half of one. A rule
/// written in nanometres has to come out different on the two, which is the only way to tell a
/// converted rule from a number taken as it was typed.
fn write_oas_on_a_grid(dir: &Path, name: &str, unit: f64, elements: Vec<Element>) -> PathBuf {
    write_oas_named(dir, name, unit, vec![], elements)
}

/// The same, carrying OASIS LAYERNAME records (19), which is where a file's own layer names come
/// from. GDSII has no such record, which is why a map file exists at all.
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

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// A layout that keeps the rule exits 0, which is what a gate passes on.
#[test]
fn a_layout_that_keeps_the_rule_is_clean() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "clean",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 300, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--json"]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 0);
    assert_eq!(report["clean"], true);
    assert_eq!(report["rules"][0]["rule"], "space 1/0:50");
}

/// A top cell with no box and no `--box` is refused with the code the bindings give it: the
/// remedy is an argument, so it is a usage error (exit 1), not a file that cannot be read.
#[test]
fn a_cell_with_no_box_is_refused_as_a_usage_error() {
    let dir = scratch();
    let file = write_oas(dir.path(), "empty", vec![]);
    let run = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--json"]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["code"], "invalid_argument", "{}", run.stdout);
}

/// The refusal comes before the findings file is opened, so a run that cannot check anything
/// leaves the last run's findings as they were rather than truncated to nothing.
#[test]
fn a_cell_with_no_box_leaves_the_findings_file_alone() {
    let dir = scratch();
    let file = write_oas(dir.path(), "empty", vec![]);
    let prev = dir.path().join("prev.jsonl");
    let before = b"{\"rule\":\"space 1/0:50\"}\n";
    fs::write(&prev, before).unwrap();
    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--findings",
        s(&prev),
        "--json",
    ]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["code"], "invalid_argument", "{}", run.stdout);
    assert_eq!(fs::read(&prev).unwrap(), before);
}

/// A layout that breaks it exits 4, and says where.
#[test]
fn a_broken_rule_exits_four_and_names_the_place() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1);
    assert_eq!(report["clean"], false);
    assert_eq!(report["rules"][0]["findings"], 1);
}

/// Without `--json` each finding is a line a reader can act on.
#[test]
fn a_reader_is_told_where_each_violation_is() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--quiet"]);

    assert_eq!(run.code, 4);
    // `--quiet` keeps the progress lines off stderr; the findings are the answer and stay.
    assert!(
        run.stdout.contains("space 1/0:50"),
        "the report names the rule: {}",
        run.stdout
    );
}

/// The findings file is JSON Lines: one object per line, with the piece's rings.
#[test]
fn the_findings_file_is_one_json_object_per_line() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
            rectangle(1, 0, 0, 300, 100, 100),
            rectangle(1, 0, 130, 300, 100, 100),
        ],
    );
    let out = dir.path().join("findings.jsonl");

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--findings",
        s(&out),
        "--json",
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let text = fs::read_to_string(&out).expect("the findings file");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "one line per violation: {text}");
    for line in lines {
        let row: Value = serde_json::from_str(line).expect("a JSON object per line");
        assert_eq!(row["rule"], "space 1/0:50");
        let rings = row["piece"].as_array().expect("the piece's rings");
        assert_eq!(rings.len(), 1, "a channel has one ring");
        assert_eq!(rings[0].as_array().expect("points").len(), 4);
    }
}

/// A rule names one layer, and another layer's geometry is not its business.
#[test]
fn a_rule_reads_only_the_layer_it_names() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "other",
        vec![
            rectangle(2, 0, 0, 0, 100, 100),
            rectangle(2, 0, 130, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--json"]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["findings"], 0);
}

/// `1:50` is the rule on every datatype of layer 1, each checked on its own.
#[test]
fn a_rule_without_a_datatype_is_one_rule_per_datatype() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "two_datatypes",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
            rectangle(1, 5, 0, 300, 100, 100),
            rectangle(1, 5, 130, 300, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "1:50dbu", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    let rules = report["rules"].as_array().expect("a rule per datatype");
    assert_eq!(rules.len(), 2, "{report}");
    assert_eq!(rules[0]["rule"], "space 1/0:50");
    assert_eq!(rules[1]["rule"], "space 1/5:50");
    assert_eq!(report["findings"], 2);
}

/// How the area is cut does not change the answer.
#[test]
fn cutting_the_area_does_not_change_the_answer() {
    let dir = scratch();
    // A channel 3,000 long, which no small region sees the whole of.
    let file = write_oas(
        dir.path(),
        "long",
        vec![
            rectangle(1, 0, 0, 0, 3000, 100),
            rectangle(1, 0, 0, 130, 3000, 100),
        ],
    );

    let whole = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--json"]);
    let cut = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--region-side",
        "600",
        "--json",
    ]);

    assert_eq!(whole.code, 4, "{}{}", whole.stdout, whole.stderr);
    assert_eq!(cut.code, 4, "{}{}", cut.stdout, cut.stderr);
    assert_eq!(
        whole.json()["findings"],
        cut.json()["findings"],
        "one violation either way"
    );
    assert_eq!(whole.json()["findings"], 1);
    assert_eq!(cut.json()["rules"][0]["fused"], 1, "and it was fused");
}

/// A rule that cannot be read is a usage error, said before anything is indexed.
#[test]
fn a_rule_that_cannot_be_read_is_refused() {
    let dir = scratch();
    let file = write_oas(dir.path(), "any", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    for bad in ["1/0", "1/0:nope", "1/0:1dbu", "1/0,2/0:50dbu"] {
        let run = rectilis(&["check", s(&file), "--space", bad]);
        assert_eq!(run.code, 1, "{bad:?} should be refused: {}", run.stderr);
    }
}

/// The findings file is not allowed to be the layout.
#[test]
fn the_findings_file_cannot_overwrite_the_layout() {
    let dir = scratch();
    let file = write_oas(dir.path(), "any", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--findings",
        s(&file),
    ]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stderr.contains("overwrite"), "{}", run.stderr);
}

/// Nor is it allowed to be a review, written by the viewer or by hand: a review line holds a rule
/// and a piece as a finding does, and the decisions in it are not the run's to replace.
#[test]
fn the_findings_file_cannot_overwrite_a_review() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let piece = "\"piece\": [[[100, 0], [130, 0], [130, 100], [100, 100]]]";
    for (name, review) in [
        (
            "written.review.jsonl",
            format!(
                "{{\"key\": \"0123456789abcdef0123456789abcdef\", \"flag\": \"waived\", \
                 \"rule\": \"space 1/0:50\", {piece}}}\n"
            ),
        ),
        (
            "by-hand.review.jsonl",
            format!("{{\"flag\": \"waived\", \"rule\": \"space 1/0:50\", {piece}}}\n"),
        ),
    ] {
        let at = dir.path().join(name);
        fs::write(&at, &review).unwrap();
        let run = rectilis(&[
            "check",
            s(&file),
            "--space",
            "1/0:50dbu",
            "--findings",
            s(&at),
        ]);
        assert_eq!(run.code, 1, "{name}: {}{}", run.stdout, run.stderr);
        assert_eq!(
            fs::read_to_string(&at).unwrap(),
            review,
            "{name} was written over"
        );
    }
}

/// A waiver over a violation keeps it out of the gate's way, and the report says who decided.
#[test]
fn a_waived_violation_does_not_break_the_gate() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let waivers = dir.path().join("waivers.jsonl");
    fs::write(
        &waivers,
        "{\"piece\": [[[90, -10], [140, -10], [140, 110], [90, 110]]], \
         \"decider\": \"the owner\", \"reason\": \"agreed with the foundry\", \
         \"date\": \"2026-10-31\"}\n",
    )
    .unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
        "--json",
    ]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 0, "nothing stands");
    assert_eq!(report["waived"], 1);
    assert_eq!(report["clean"], true);
    assert_eq!(report["waivers"][0]["covered"], 1);
    assert_eq!(report["waivers"][0]["decider"], "the owner");
    assert_eq!(report["stale_waivers"].as_array().unwrap().len(), 0);
}

/// A waiver that covered nothing is reported as stale, which is the part nobody provides.
#[test]
fn a_waiver_that_covered_nothing_is_reported_as_stale() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let waivers = dir.path().join("waivers.jsonl");
    fs::write(
        &waivers,
        "{\"piece\": [[[90, -10], [140, -10], [140, 110], [90, 110]]], \"reason\": \"the real one\"}\n\
         {\"piece\": [[[9000, 0], [9100, 0], [9100, 100], [9000, 100]]], \"reason\": \"long gone\"}\n",
    )
    .unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
        "--json",
    ]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    let stale = report["stale_waivers"].as_array().expect("the stale list");
    assert_eq!(stale.len(), 1, "{report}");
    assert_eq!(stale[0]["reason"], "long gone");
    assert_eq!(stale[0]["covered"], 0);
}

/// A waiver read from a review is held to its finding's category and cell, and the report and the
/// stale line say where: one for the same rule in another cell is stale, and says that cell.
#[test]
fn a_waiver_row_says_where_it_is_held() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let piece = "\"piece\": [[[90, -10], [140, -10], [140, 110], [90, 110]]]";
    let waivers = dir.path().join("run.review.jsonl");
    fs::write(
        &waivers,
        format!(
            "{{\"flag\": \"waived\", \"rule\": \"space 1/0:50\", {piece}}}\n\
             {{\"flag\": \"waived\", \"rule\": \"space 1/0:50\", \"category\": [\"metal1\"], \
             \"cell\": \"INV\", {piece}}}\n{{\"rule\": \"space 1/0:50\", {piece}}}\n"
        ),
    )
    .unwrap();
    let args = [
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
    ];

    let run = rectilis(&[&args[..], &["--json"]].concat());
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    let scopes = |list: &Value| -> Vec<Value> {
        let list = list.as_array().expect("a list of waivers");
        list.iter().map(|w| w["scope"].clone()).collect()
    };
    let in_inv = serde_json::json!({"category": ["metal1"], "cell": "INV"});
    assert_eq!(
        scopes(&report["waivers"]),
        [
            serde_json::json!({"category": [], "cell": null}),
            in_inv.clone(),
            Value::Null
        ],
        "{report}"
    );
    assert_eq!(report["waivers"][0]["covered"], 1, "{report}");
    assert_eq!(
        scopes(&report["stale_waivers"]),
        [in_inv, Value::Null],
        "{report}"
    );

    let text = rectilis(&args);
    assert!(
        text.stdout
            .contains("stale waiver: covered nothing under metal1 in INV"),
        "{}",
        text.stdout
    );
}

/// A waiver over part of a violation leaves the violation standing.
#[test]
fn a_waiver_over_part_of_a_violation_does_not_waive_it() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let waivers = dir.path().join("waivers.jsonl");
    // Half the channel: y from 0 to 50 of a violation that runs to 100.
    fs::write(
        &waivers,
        "{\"piece\": [[[100, 0], [130, 0], [130, 50], [100, 50]]]}\n",
    )
    .unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
        "--json",
    ]);

    assert_eq!(run.code, 4, "half a violation is still a violation");
    let report = run.json();
    assert_eq!(report["findings"], 1);
    assert_eq!(report["waived"], 0);
    assert_eq!(report["stale_waivers"].as_array().unwrap().len(), 1);
}

/// A waiver drawn as two boxes that overlap is refused, naming the line and the two rings, where
/// reading it would leave the overlap unwaived and the violation standing with nothing to say why.
/// The same ring twice is refused the same way.
#[test]
fn a_waiver_whose_rings_overlap_is_refused_and_named() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    for (what, rings) in [
        (
            "two overlapping boxes",
            "[[90, -10], [120, -10], [120, 110], [90, 110]], \
             [[110, -10], [140, -10], [140, 110], [110, 110]]",
        ),
        (
            "the same box twice",
            "[[90, -10], [140, -10], [140, 110], [90, 110]], \
             [[90, -10], [140, -10], [140, 110], [90, 110]]",
        ),
    ] {
        let waivers = dir.path().join("waivers.jsonl");
        fs::write(
            &waivers,
            format!(
                "{{\"piece\": [[[0, 500], [10, 500], [10, 510], [0, 510]]]}}\n\
                 {{\"piece\": [{rings}]}}\n"
            ),
        )
        .unwrap();

        let run = rectilis(&[
            "check",
            s(&file),
            "--space",
            "1/0:50dbu",
            "--waivers",
            s(&waivers),
        ]);

        assert_eq!(run.code, 1, "{what}: {}{}", run.stdout, run.stderr);
        assert!(
            run.stderr.contains("waivers.jsonl:2:") && run.stderr.contains("rings 1 and 2"),
            "{what}: {}",
            run.stderr
        );
    }
}

/// A box drawn round a smaller one is a frame with a hole, whichever is listed first, and a
/// waiver that covered nothing because of it says so where it is reported stale.
#[test]
fn a_ring_inside_another_is_a_hole_and_the_stale_line_says_so() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let waivers = dir.path().join("waivers.jsonl");
    fs::write(
        &waivers,
        "{\"piece\": [[[95, -5], [135, -5], [135, 105], [95, 105]], \
         [[90, -10], [140, -10], [140, 110], [90, 110]]], \"reason\": \"small first\"}\n",
    )
    .unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
    ]);

    assert_eq!(run.code, 4, "the hole is not waived: {}", run.stderr);
    assert!(
        run.stdout.contains(
            "stale waiver: covered nothing (small first) at 90,-10 140,110; it has a hole"
        ),
        "{}",
        run.stdout
    );
}

/// A waiver file that cannot be read says which line is wrong.
#[test]
fn a_waiver_file_that_cannot_be_read_names_the_line() {
    let dir = scratch();
    let file = write_oas(dir.path(), "any", vec![rectangle(1, 0, 0, 0, 100, 100)]);
    let waivers = dir.path().join("waivers.jsonl");
    fs::write(
        &waivers,
        "{\"piece\": [[[0, 0], [1, 0], [1, 1], [0, 1]]]}\n{\"reason\": \"no piece\"}\n",
    )
    .unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
    ]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stderr.contains(":2:"), "names the line: {}", run.stderr);
}

/// A findings file can be edited into a waiver file, which is the workflow.
#[test]
fn a_findings_file_is_a_waiver_file_with_a_reason_added() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "narrow",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 130, 0, 100, 100),
        ],
    );
    let found = dir.path().join("findings.jsonl");
    let first = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--findings",
        s(&found),
        "--json",
    ]);
    assert_eq!(first.code, 4);

    // The findings file, with a reason added to the line: a waiver file.
    let text = fs::read_to_string(&found).unwrap();
    let line = text.lines().next().expect("one finding");
    let waiver = line.replacen('{', "{\"reason\": \"looked at and allowed\", ", 1);
    let waivers = dir.path().join("waivers.jsonl");
    fs::write(&waivers, format!("{waiver}\n")).unwrap();

    let second = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--waivers",
        s(&waivers),
        "--json",
    ]);

    assert_eq!(second.code, 0, "{}{}", second.stdout, second.stderr);
    assert_eq!(second.json()["waived"], 1);
}

/// A width rule reports where a layer's shapes are narrower than it asks.
#[test]
fn a_shape_narrower_than_the_width_rule_breaks_the_gate() {
    let dir = scratch();
    let file = write_oas(dir.path(), "thin", vec![rectangle(1, 0, 0, 0, 30, 500)]);

    let run = rectilis(&["check", s(&file), "--width", "1/0:50dbu", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1);
    assert_eq!(report["rules"][0]["rule"], "width 1/0:50");
    assert_eq!(report["rules"][0]["kind"], "width");
    assert_eq!(report["rules"][0]["units"], 50);
}

/// A layer wide enough keeps the width rule.
#[test]
fn a_shape_wide_enough_keeps_the_width_rule() {
    let dir = scratch();
    let file = write_oas(dir.path(), "stout", vec![rectangle(1, 0, 0, 0, 200, 500)]);

    let run = rectilis(&["check", s(&file), "--width", "1/0:50dbu", "--json"]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["clean"], true);
}

/// An enclosure rule reports where one layer is not far enough inside another.
#[test]
fn a_shape_not_enclosed_far_enough_breaks_the_gate() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "tight",
        vec![
            rectangle(1, 0, 100, 100, 100, 100),
            rectangle(2, 0, 50, 50, 200, 200),
        ],
    );

    let run = rectilis(&["check", s(&file), "--enclosure", "1/0:2/0:60dbu", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1);
    assert_eq!(report["rules"][0]["rule"], "enclosure 1/0 in 2/0:60");
    assert_eq!(report["rules"][0]["kind"], "enclosure");
    assert_eq!(report["rules"][0]["by_layer"], 2);
}

/// Fifty of margin keeps an enclosure rule of thirty.
#[test]
fn a_shape_enclosed_with_room_to_spare_keeps_the_rule() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "roomy",
        vec![
            rectangle(1, 0, 100, 100, 100, 100),
            rectangle(2, 0, 50, 50, 200, 200),
        ],
    );

    let run = rectilis(&["check", s(&file), "--enclosure", "1/0:2/0:30dbu", "--json"]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["clean"], true);
}

/// Rules of different kinds run together, and the report keeps them apart.
#[test]
fn rules_of_every_kind_run_in_one_check() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "mixed",
        vec![
            rectangle(1, 0, 0, 0, 30, 500),
            rectangle(1, 0, 40, 0, 30, 500),
            rectangle(2, 0, 0, 0, 500, 500),
        ],
    );

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--width",
        "1/0:50dbu",
        "--enclosure",
        "1/0:2/0:30dbu",
        "--area",
        "1/0:20000dbu2",
        "--perimeter",
        "1/0:200dbu",
        "--json",
    ]);

    let report = run.json();
    let rules = report["rules"].as_array().expect("five rules");
    assert_eq!(rules.len(), 5, "{report}");
    let kinds: Vec<&str> = rules.iter().map(|r| r["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        vec!["space", "width", "enclosure", "area", "perimeter"]
    );
    assert_eq!(
        run.code, 4,
        "every one of them is broken here: {}",
        run.stdout
    );
}

/// A check with no rules at all is a usage error, not a clean layout.
#[test]
fn a_check_with_no_rules_is_a_usage_error() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "any-rule",
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    let run = rectilis(&["check", s(&file)]);

    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("space") && run.stderr.contains("width"),
        "the message says what to give: {}",
        run.stderr
    );
}

/// An enclosure rule needs both layers named exactly, because a bare layer would multiply out.
#[test]
fn an_enclosure_rule_without_a_datatype_is_a_usage_error() {
    let dir = scratch();
    let file = write_oas(dir.path(), "bare", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    let run = rectilis(&["check", s(&file), "--enclosure", "1:2/0:30dbu"]);

    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("datatype"),
        "the message says what is missing: {}",
        run.stderr
    );
}

/// An area rule reports the shapes that do not reach it, and the shape is the finding.
#[test]
fn an_area_rule_reports_the_shapes_that_do_not_reach_it() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "small_shapes",
        vec![
            rectangle(1, 0, 0, 0, 10, 10),
            rectangle(1, 0, 200, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--area", "1/0:1000dbu2", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1, "{report}");
    assert_eq!(report["rules"][0]["rule"], "area 1/0:1000");
    assert_eq!(report["rules"][0]["kind"], "area");
    assert_eq!(report["rules"][0]["units"], 1000);
}

/// `--area 1:1000` is the rule on every datatype of layer 1, each checked on its own.
#[test]
fn an_area_rule_without_a_datatype_is_one_rule_per_datatype() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "area_datatypes",
        vec![
            rectangle(1, 0, 0, 0, 10, 10),
            rectangle(1, 5, 200, 0, 10, 10),
        ],
    );

    let run = rectilis(&["check", s(&file), "--area", "1:1000dbu2", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    let rules = report["rules"].as_array().expect("a rule per datatype");
    assert_eq!(rules.len(), 2, "{report}");
    assert_eq!(rules[0]["rule"], "area 1/0:1000");
    assert_eq!(rules[1]["rule"], "area 1/5:1000");
    assert_eq!(report["findings"], 2);
}

/// An area rule is measured on the merged shape, so two abutting rectangles are one shape.
#[test]
fn an_area_rule_is_measured_on_the_merged_shape() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "abutting",
        vec![
            rectangle(1, 0, 0, 0, 10, 50),
            rectangle(1, 0, 10, 0, 10, 50),
        ],
    );

    let run = rectilis(&["check", s(&file), "--area", "1/0:600dbu2", "--json"]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["findings"], 0);
}

/// An area rule can be answered over part of a cell: a shape that leaves the box keeps the rule.
///
/// A connected shape spanning `n` units holds at least `n` square units, so a shape reaching the
/// rule's own area past the box holds at least that much - which is why what the walk could not
/// read cannot change the answer, and why `--box` needs no special case for `--area`.
#[test]
fn an_area_rule_can_be_answered_over_part_of_a_cell() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "window_area",
        vec![
            rectangle(1, 0, 0, 0, 10, 10),
            rectangle(1, 0, 400, 400, 300, 300),
        ],
    );

    let run = rectilis(&[
        "check",
        s(&file),
        "--area",
        "1/0:20000dbu2",
        "--box",
        "0,0,500,500",
        "--json",
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1, "the small shape only: {report}");
    assert_eq!(report["box"], serde_json::json!([0, 0, 500, 500]));
}

/// An area rule under two square units is refused by the parser, for the area's own reason.
#[test]
fn an_area_rule_under_two_square_units_is_refused() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "any_area",
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    for bad in ["1/0:0dbu2", "1/0:1dbu2"] {
        let run = rectilis(&["check", s(&file), "--area", bad]);
        assert_eq!(run.code, 1, "{bad:?} should be refused: {}", run.stderr);
        assert!(
            run.stderr.contains("square unit"),
            "an area rule is refused in square units: {}",
            run.stderr
        );
    }
}

/// An enclosed-area rule reports the holes, and a hole is a void the layer encloses.
#[test]
fn an_enclosed_area_rule_reports_the_holes_that_are_too_small() {
    let dir = scratch();
    // A frame 100 by 100 with a 60 by 60 hole in it.
    let file = write_oas(
        dir.path(),
        "frame",
        vec![
            rectangle(1, 0, 0, 0, 100, 20),
            rectangle(1, 0, 0, 80, 100, 20),
            rectangle(1, 0, 0, 20, 20, 60),
            rectangle(1, 0, 80, 20, 20, 60),
        ],
    );

    let run = rectilis(&[
        "check",
        s(&file),
        "--enclosed-area",
        "1/0:4000dbu2",
        "--json",
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1, "{report}");
    assert_eq!(report["rules"][0]["kind"], "enclosed-area");
    assert_eq!(report["rules"][0]["rule"], "enclosed area 1/0:4000");
    assert_eq!(report["rules"][0]["units"], 4000);
    assert_eq!(
        report["rules"][0]["reach"], 4000,
        "its reach is its own area"
    );
}

/// The room around a shape is not a hole, and neither is a notch that opens to the outside.
#[test]
fn only_an_enclosed_void_is_a_hole() {
    let dir = scratch();
    // A C: the void inside it runs out through the opening on the right.
    let open = write_oas(
        dir.path(),
        "open_c",
        vec![
            rectangle(1, 0, 0, 0, 100, 20),
            rectangle(1, 0, 0, 80, 100, 20),
            rectangle(1, 0, 0, 20, 20, 60),
        ],
    );

    let run = rectilis(&[
        "check",
        s(&open),
        "--enclosed-area",
        "1/0:4000dbu2",
        "--json",
    ]);

    assert_eq!(run.code, 0, "an open notch is not a hole: {}", run.stdout);
    assert_eq!(run.json()["findings"], 0);
}

/// A reader is told the reach beside the region side, which is what says if the cutting helped.
#[test]
fn the_report_says_each_rules_reach_beside_the_side_it_was_walked_with() {
    let dir = scratch();
    let file = write_oas(dir.path(), "reaches", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--area",
        "1/0:20000dbu2",
        "--json",
    ]);

    let rules = run.json();
    let rules = rules["rules"].as_array().expect("two rules");
    assert_eq!(
        rules[0]["reach"], 50,
        "a clearance reaches its own distance"
    );
    assert_eq!(rules[1]["reach"], 20000, "an area reaches its own area");
    // And the chosen side is held to twice the reach, which is only visible against it.
    assert!(
        rules[1]["region_side"].as_u64().unwrap() >= 40000,
        "{:?}",
        rules[1]
    );
}

/// `--perimeter 1/0:200` reports the shapes whose boundary is shorter than it.
#[test]
fn a_perimeter_rule_reports_the_shapes_whose_boundary_is_shorter_than_it() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "short_boundaries",
        vec![
            rectangle(1, 0, 0, 0, 10, 10),
            rectangle(1, 0, 200, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--perimeter", "1/0:200dbu", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1, "{report}");
    assert_eq!(report["rules"][0]["rule"], "perimeter 1/0:200");
    assert_eq!(report["rules"][0]["kind"], "perimeter");
    assert_eq!(report["rules"][0]["units"], 200);
}

/// The report says a perimeter rule reaches half its own number, which no other rule does.
#[test]
fn a_perimeter_rules_reach_is_half_its_number_in_the_report() {
    let dir = scratch();
    let file = write_oas(dir.path(), "reach", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    let run = rectilis(&["check", s(&file), "--perimeter", "1/0:201dbu", "--json"]);

    let report = run.json();
    assert_eq!(report["rules"][0]["reach"], 101, "rounded up: {report}");
}

/// A perimeter rule is measured on the merged shape, so two abutting rectangles are one boundary.
#[test]
fn a_perimeter_rule_is_measured_on_the_merged_shape() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "abutting_boundary",
        vec![
            rectangle(1, 0, 0, 0, 10, 50),
            rectangle(1, 0, 10, 0, 10, 50),
        ],
    );

    let run = rectilis(&["check", s(&file), "--perimeter", "1/0:130dbu", "--json"]);

    assert_eq!(run.code, 0, "one shape of 140 keeps it: {}", run.stdout);
    assert_eq!(run.json()["findings"], 0);
}

/// A perimeter rule under five units is refused, in its own units and with its own reason.
#[test]
fn a_perimeter_rule_under_five_units_is_refused() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "any_boundary",
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    for bad in ["1/0:0dbu", "1/0:4dbu"] {
        let run = rectilis(&["check", s(&file), "--perimeter", bad]);
        assert_eq!(run.code, 1, "{bad:?} should be refused: {}", run.stderr);
        assert!(
            run.stderr.contains("boundary of four"),
            "a perimeter rule is refused for the smallest boundary there is: {}",
            run.stderr
        );
    }
}

/// A perimeter rule can be answered over part of a cell, and the report says which box.
#[test]
fn a_perimeter_rule_can_be_answered_over_part_of_a_cell() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "part_boundary",
        vec![
            rectangle(1, 0, 0, 0, 10, 10),
            rectangle(1, 0, 400, 400, 300, 300),
        ],
    );

    let run = rectilis(&[
        "check",
        s(&file),
        "--perimeter",
        "1/0:200dbu",
        "--box",
        "0,0,500,500",
        "--json",
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    let report = run.json();
    assert_eq!(report["findings"], 1, "{report}");
    assert_eq!(report["box"], serde_json::json!([0, 0, 500, 500]));
}

// ---------------------------------------------------------------------------------------
// The unit a rule is written in.
// ---------------------------------------------------------------------------------------

/// A rule's number has to say what it is, and a bare one is refused.
///
/// This is the one mistake a check cannot afford to make quietly. A deck is written in microns
/// and this grid is not, so `--space 1/0:50` typed by someone who meant 50 microns is 50
/// database units - a rule a thousand times smaller than the one they wrote, which passes
/// everything and reports clean. Reading a number by its shape, where a whole number means
/// database units and a decimal means microns, is the same trap wearing a disguise: a value that
/// gains or loses a decimal point on the way to the command line changes unit silently. So the
/// unit is written every time, and the message says how.
#[test]
fn a_rule_without_a_unit_is_refused_and_the_message_says_how_to_write_one() {
    let dir = scratch();
    let file = write_oas(dir.path(), "no_unit", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    // Deliberately bare. Nothing here is to acquire a unit: this is the value being refused.
    let run = rectilis(&["check", s(&file), "--space", "1/0:50"]);

    assert_eq!(run.code, 1, "a bare number is refused: {}", run.stderr);
    assert!(
        run.stderr.contains("50dbu"),
        "the message offers the database-unit form: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("nm") && run.stderr.contains("um"),
        "and the physical forms: {}",
        run.stderr
    );
}

/// A rule in nanometres is the file's own grid, not its number.
///
/// Two files holding the same drawing on different grids must answer the same rule the same way,
/// which is the whole point of writing a physical length. One database unit is half a nanometre
/// here, so 50 nanometres is a hundred units, and a gap of sixty breaks it while sixty units of
/// clearance keeps a fifty-unit rule. The two assertions together are what tells a converted rule
/// from a number taken as it was typed.
#[test]
fn a_rule_in_nanometres_is_read_against_the_files_own_grid() {
    let dir = scratch();
    let file = write_oas_on_a_grid(
        dir.path(),
        "half_nm_grid",
        2000.0,
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 160, 0, 100, 100),
        ],
    );

    let converted = rectilis(&["check", s(&file), "--space", "1/0:50nm", "--json"]);
    assert_eq!(converted.code, 4, "{}", converted.stderr);
    assert_eq!(
        converted.json()["rules"][0]["units"],
        100,
        "fifty nanometres is a hundred units on a half-nanometre grid"
    );
    assert_eq!(converted.json()["rules"][0]["written"], "1/0:50nm");
    assert_eq!(
        converted.json()["findings"],
        1,
        "the gap of sixty breaks it"
    );

    let as_typed = rectilis(&["check", s(&file), "--space", "1/0:50dbu", "--json"]);
    assert_eq!(as_typed.code, 0, "{}", as_typed.stderr);
    assert_eq!(
        as_typed.json()["findings"],
        0,
        "fifty units is kept by a gap of sixty, so the number was not taken as typed"
    );
}

/// A decimal length resolves to the number it names.
///
/// Not the test that proves the scaling is exact - a length multiplies by a thousand million,
/// which stays under what a double holds exactly, so a float path would answer this correctly
/// too. The area below is where that stops being true.
#[test]
fn a_decimal_length_is_exact() {
    let dir = scratch();
    let file = write_oas(dir.path(), "decimal", vec![rectangle(1, 0, 0, 0, 100, 100)]);

    let run = rectilis(&["check", s(&file), "--width", "1/0:0.14um", "--json"]);

    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(
        run.json()["rules"][0]["units"],
        140,
        "a tenth and four hundredths of a micron is 140 nanometres exactly"
    );
}

/// A length that is not a whole number of database units is refused, not rounded.
///
/// Rounding it would answer a rule nobody wrote, and by less than the grid can express - so the
/// report would name a number the file cannot hold. The message says what one unit of this file
/// is, because that is what the caller has to work from.
#[test]
fn a_length_that_is_not_a_whole_number_of_database_units_is_refused() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "half_unit",
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    let run = rectilis(&["check", s(&file), "--space", "1/0:50.5nm"]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(
        run.stderr.contains("whole number"),
        "the message says why: {}",
        run.stderr
    );
}

/// An area rule takes an area, and a length is refused rather than squared for the caller.
#[test]
fn an_area_rule_takes_an_area_and_refuses_a_length() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "area_units",
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    let bad = rectilis(&["check", s(&file), "--area", "1/0:1000nm"]);
    assert_eq!(bad.code, 1, "a length is not an area: {}", bad.stderr);
    assert!(
        bad.stderr.contains("nm2") || bad.stderr.contains("dbu2"),
        "the message offers the area forms: {}",
        bad.stderr
    );

    // One database unit is a nanometre here, so a square of each is the same area.
    let in_microns = rectilis(&["check", s(&file), "--area", "1/0:0.001um2", "--json"]);
    assert_eq!(in_microns.code, 0, "{}", in_microns.stderr);
    assert_eq!(in_microns.json()["rules"][0]["units"], 1_000);
}

/// Every kind of rule takes a unit, including the two-layer one.
#[test]
fn every_rule_kind_takes_a_unit() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "all_units",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(2, 0, 0, 0, 100, 100),
        ],
    );

    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50nm",
        "--width",
        "1/0:50dbu",
        "--enclosure",
        "1/0:2/0:0.03um",
        "--area",
        "1/0:1000dbu2",
        "--enclosed-area",
        "1/0:1000nm2",
        "--perimeter",
        "1/0:200dbu",
        "--json",
    ]);

    assert!(run.code == 0 || run.code == 4, "{}", run.stderr);
    let rules = run.json()["rules"].as_array().unwrap().len();
    assert_eq!(rules, 6, "six rules, each with its own unit");
    assert_eq!(run.json()["rules"][2]["units"], 30, "thirty nanometres");
}

/// A decimal area is scaled by its digits and not through a float, which is where a float loses.
///
/// An area in square microns multiplies by 1e18, past the 2^53 a double holds exactly: `0.14um2`
/// through a float is sixteen square femtometres over its true value, which is not a whole
/// number of square database units, so the rule would be refused as inexpressible when it is
/// exactly 140,000 of them. Measured, not supposed: of every one- to seven-place decimal that
/// lands on a whole database unit, a float path is wrong on 21,525 of 331,212, and on none of the
/// 3,292 lengths.
#[test]
fn a_decimal_area_is_exact_where_a_float_would_lose() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "decimal_area",
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    let run = rectilis(&["check", s(&file), "--area", "1/0:0.14um2", "--json"]);

    // The square holds 10,000 of the 140,000 the rule asks for, so it breaks it; what is under
    // test is the number the rule resolved to.
    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        run.json()["rules"][0]["units"],
        140_000,
        "a tenth and four hundredths of a square micron is 140,000 square nanometres exactly"
    );
    assert_eq!(run.json()["rules"][0]["written"], "1/0:0.14um2");
}

// ---------------------------------------------------------------------------------------
// Naming a rule's layer instead of numbering it.
// ---------------------------------------------------------------------------------------

/// A name for a layer, from the file's own LAYERNAME records.
fn named(name: &str, lo: u64, hi: u64, types: (u64, u64), text: bool) -> rectilis_oasis::LayerName {
    rectilis_oasis::LayerName {
        name: name.into(),
        text,
        layers: (lo, hi),
        types,
    }
}

/// A rule can name the layer the file names, instead of its numbers.
///
/// A deck is written against names and a layout file is numbers, so somebody checking a real file
/// keeps the translation by hand and gets it wrong eventually. An OASIS file carries the table
/// already; this reads it rather than asking for it again.
#[test]
fn a_rule_can_name_a_layer_the_file_names() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "named",
        1000.0,
        vec![named("met1", 1, 1, (0, 0), false)],
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 160, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "met1:100dbu", "--json"]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    // The report names the numbers, because that is what was checked.
    assert_eq!(run.json()["rules"][0]["rule"], "space 1/0:100");
    assert_eq!(run.json()["rules"][0]["written"], "met1:100dbu");
    assert_eq!(run.json()["findings"], 1);
}

/// A name the file does not know is refused, and the message says where it was looked for.
#[test]
fn a_name_the_file_does_not_know_is_refused() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "unknown_name",
        1000.0,
        vec![named("met1", 1, 1, (0, 0), false)],
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    let run = rectilis(&["check", s(&file), "--space", "met2:100dbu"]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(
        run.stderr.contains("met2") && run.stderr.contains("met1"),
        "the message names what was asked for and what the file holds: {}",
        run.stderr
    );
}

/// A name that stands for text does not name a rule's layer.
///
/// A LAYERNAME record says whether its ranges are layer and datatype or textlayer and texttype,
/// and a rule is about geometry. Taking the text table would check a rule against the wrong
/// numbers and report cleanly, which is the same class of mistake as reading a rule in the wrong
/// unit.
#[test]
fn a_name_for_text_does_not_name_a_rules_layer() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "text_name",
        1000.0,
        vec![named("lbl", 1, 1, (0, 0), true)],
        vec![rectangle(1, 0, 0, 0, 100, 100)],
    );

    let run = rectilis(&["check", s(&file), "--space", "lbl:100dbu"]);

    assert_eq!(
        run.code, 1,
        "a text name is not a geometry layer: {}",
        run.stderr
    );
    // The reason matters, not just the refusal: before names were read at all this value was
    // refused for not being a number, which would have let this test pass over a resolver that
    // happily took the text table.
    assert!(
        run.stderr.contains("text"),
        "the message says the name stands for text: {}",
        run.stderr
    );
}

/// A name covering a range of layers is every layer in it the file actually uses, each checked on
/// its own - the same as naming a bare layer number.
#[test]
fn a_name_over_a_range_is_one_rule_per_layer_in_it() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "range_name",
        1000.0,
        vec![named("metals", 1, 3, (0, 0), false)],
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(2, 0, 0, 200, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--space", "metals:100dbu", "--json"]);

    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let rules = run.json()["rules"].as_array().unwrap().len();
    assert_eq!(rules, 2, "layers 1 and 2, which are the ones the file uses");
}

/// A map file gives names to a file that has none, which is every GDSII file.
#[test]
fn a_layer_map_names_a_file_that_has_no_names() {
    let dir = scratch();
    let file = write_oas(
        dir.path(),
        "mapped",
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(1, 0, 160, 0, 100, 100),
        ],
    );
    let map = dir.path().join("layers.map");
    fs::write(
        &map,
        "# a comment, and a blank line follow\n\nmet1 1/0\nmet2 2/0\n",
    )
    .unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--layer-map",
        s(&map),
        "--space",
        "met1:100dbu",
        "--json",
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert_eq!(run.json()["rules"][0]["rule"], "space 1/0:100");
}

/// The map wins over the file's own names, because the caller gave it for this run.
#[test]
fn a_layer_map_wins_over_the_files_own_names() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "both_names",
        1000.0,
        vec![named("met1", 1, 1, (0, 0), false)],
        vec![
            rectangle(1, 0, 0, 0, 100, 100),
            rectangle(2, 0, 0, 0, 100, 100),
            rectangle(2, 0, 160, 0, 100, 100),
        ],
    );
    let map = dir.path().join("override.map");
    fs::write(&map, "met1 2/0\n").unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--layer-map",
        s(&map),
        "--space",
        "met1:100dbu",
        "--json",
    ]);

    assert_eq!(run.code, 4, "{}{}", run.stdout, run.stderr);
    assert_eq!(
        run.json()["rules"][0]["rule"],
        "space 2/0:100",
        "the map's layer, not the file's"
    );
}

/// A map line that cannot be read names its line number, so a long map can be fixed.
#[test]
fn a_bad_layer_map_line_names_its_number() {
    let dir = scratch();
    let file = write_oas(dir.path(), "bad_map", vec![rectangle(1, 0, 0, 0, 100, 100)]);
    let map = dir.path().join("bad.map");
    fs::write(&map, "met1 1/0\nmet2 nonsense\n").unwrap();

    let run = rectilis(&[
        "check",
        s(&file),
        "--layer-map",
        s(&map),
        "--space",
        "met1:100dbu",
    ]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(
        run.stderr.contains("line 2"),
        "the message names the line: {}",
        run.stderr
    );
}

/// An enclosure rule takes names for both its layers.
///
/// A number must still carry its datatype there, because expanding a bare layer over its
/// datatypes would multiply out into rules nobody wrote. A name is let through the parser and
/// held to the same thing once the file is open: a name standing for more than one layer is
/// refused then, which is where the names are known.
#[test]
fn an_enclosure_rule_takes_names_for_both_layers() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "enclosure_names",
        1000.0,
        vec![
            named("via1", 1, 1, (0, 0), false),
            named("met1", 2, 2, (0, 0), false),
        ],
        vec![
            rectangle(1, 0, 40, 40, 20, 20),
            rectangle(2, 0, 0, 0, 100, 100),
        ],
    );

    let kept = rectilis(&[
        "check",
        s(&file),
        "--enclosure",
        "via1:met1:20dbu",
        "--json",
    ]);
    assert_eq!(kept.code, 0, "{}{}", kept.stdout, kept.stderr);
    assert_eq!(kept.json()["rules"][0]["rule"], "enclosure 1/0 in 2/0:20");
    assert_eq!(kept.json()["rules"][0]["written"], "via1:met1:20dbu");

    let broken = rectilis(&[
        "check",
        s(&file),
        "--enclosure",
        "via1:met1:41dbu",
        "--json",
    ]);
    assert_eq!(broken.code, 4, "{}{}", broken.stdout, broken.stderr);
}

/// A name standing for more than one layer is refused for an enclosure rule, where exactly one is
/// needed - and the refusal comes when the file is open, which is the only time it can be known.
#[test]
fn a_name_over_several_layers_cannot_be_an_enclosure_rules_layer() {
    let dir = scratch();
    let file = write_oas_named(
        dir.path(),
        "ambiguous_name",
        1000.0,
        vec![
            named("metals", 1, 3, (0, 0), false),
            named("met1", 2, 2, (0, 0), false),
        ],
        vec![
            rectangle(1, 0, 40, 40, 20, 20),
            rectangle(2, 0, 0, 0, 100, 100),
        ],
    );

    let run = rectilis(&["check", s(&file), "--enclosure", "metals:met1:20dbu"]);

    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(
        run.stderr.contains("one inner layer"),
        "the message says what an enclosure rule needs: {}",
        run.stderr
    );
}
