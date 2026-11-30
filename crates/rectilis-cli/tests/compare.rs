// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis compare`: two runs of the checks, and the exit code a gate reads from the second one.
//!
//! The runs are real: each test checks a layout, keeps the findings file, and compares two of
//! them. A comparison tested on hand-written findings would pass while the file the check actually
//! writes went unread.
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

fn rectangle(x: i64, y: i64, w: u64, h: u64) -> Element {
    Element::Rectangle(Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(x, y),
        width: w,
        height: h,
        repetition: None,
        properties: vec![],
    })
}

fn write_oas(dir: &Path, name: &str, elements: Vec<Element>) -> PathBuf {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements,
            properties: vec![],
            name_properties: vec![],
        }],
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

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Checks a layout and keeps its findings, which is the file a comparison reads.
fn run_of(dir: &Path, name: &str, elements: Vec<Element>) -> PathBuf {
    let file = write_oas(dir, name, elements);
    let findings = dir.join(format!("{name}.jsonl"));
    let run = rectilis(&[
        "check",
        s(&file),
        "--space",
        "1/0:50dbu",
        "--findings",
        s(&findings),
        "--json",
    ]);
    assert!(
        run.code == 0 || run.code == 4,
        "the check failed: {}{}",
        run.stdout,
        run.stderr
    );
    findings
}

/// Two rectangles a gap apart: a spacing violation when the gap is under the rule.
fn pair(left: i64, gap: i64, height: u64) -> Vec<Element> {
    vec![
        rectangle(left, 0, 100, height),
        rectangle(left + 100 + gap, 0, 100, height),
    ]
}

/// The same layout checked twice compares clean, with every place unchanged.
///
/// The case a reader tries first: if comparing a run with itself says anything moved, nothing the
/// comparison says afterwards can be believed.
#[test]
fn the_same_run_compared_with_itself_is_clean() {
    let dir = scratch();
    let run = run_of(dir.path(), "same", pair(0, 10, 100));

    let out = rectilis(&["compare", s(&run), s(&run), "--json"]);

    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let report = out.json();
    assert_eq!(report["places"]["unchanged"], 1);
    assert_eq!(report["places"]["new"], 0);
    assert_eq!(report["places"]["fixed"], 0);
    assert_eq!(report["clean"], true);
}

/// A violation the edit removed is reported as fixed, and the gate passes.
#[test]
fn a_violation_the_edit_removed_is_fixed_and_the_gate_passes() {
    let dir = scratch();
    let before = run_of(dir.path(), "broken", pair(0, 10, 100));
    let after = run_of(dir.path(), "mended", pair(0, 300, 100));

    let out = rectilis(&["compare", s(&before), s(&after), "--json"]);

    assert_eq!(out.code, 0, "a fix is not a regression: {}", out.stdout);
    let report = out.json();
    assert_eq!(report["places"]["fixed"], 1);
    assert_eq!(report["places"]["new"], 0);
    assert_eq!(report["findings"]["before"], 1);
    assert_eq!(report["findings"]["after"], 0);
}

/// A violation the edit introduced exits 4, which is what a gate reads.
#[test]
fn a_violation_the_edit_introduced_breaks_the_gate() {
    let dir = scratch();
    let before = run_of(dir.path(), "was-clean", pair(0, 300, 100));
    let after = run_of(dir.path(), "now-broken", pair(0, 10, 100));

    let out = rectilis(&["compare", s(&before), s(&after), "--json"]);

    assert_eq!(out.code, 4, "{}{}", out.stdout, out.stderr);
    let report = out.json();
    assert_eq!(report["places"]["new"], 1);
    assert_eq!(report["clean"], false);
}

/// A violation that was worked on and is still broken is changed, and does not break the gate.
///
/// The answer an identity-free row join cannot give: it sees one row in each run with different
/// numbers and has no way to say they are the same place, so it reports a fix and a regression
/// where there was neither.
#[test]
fn a_violation_that_shrank_is_changed_and_does_not_break_the_gate() {
    let dir = scratch();
    let before = run_of(dir.path(), "tall", pair(0, 10, 100));
    let after = run_of(dir.path(), "short", pair(0, 10, 40));

    let out = rectilis(&["compare", s(&before), s(&after), "--json"]);

    assert_eq!(
        out.code, 0,
        "still broken is not newly broken: {}",
        out.stdout
    );
    let report = out.json();
    assert_eq!(report["places"]["changed"], 1);
    assert_eq!(report["places"]["new"], 0);
    assert_eq!(report["places"]["fixed"], 0);
}

/// The groups file is one JSON object per place, with each run's area and box.
#[test]
fn the_groups_file_is_one_json_object_per_place() {
    let dir = scratch();
    let before = run_of(dir.path(), "before-g", pair(0, 10, 100));
    let after = run_of(dir.path(), "after-g", pair(0, 10, 40));
    let groups = dir.path().join("places.jsonl");

    let out = rectilis(&[
        "compare",
        s(&before),
        s(&after),
        "--groups",
        s(&groups),
        "--json",
    ]);

    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let text = fs::read_to_string(&groups).expect("the groups file");
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("one object per line"))
        .collect();
    assert_eq!(rows.len(), 1, "{text}");
    assert_eq!(rows[0]["rule"], "space 1/0:50");
    assert_eq!(rows[0]["change"], "changed");
    assert_eq!(rows[0]["before"]["count"], 1);
    assert_eq!(
        rows[0]["before"]["area"], "1000",
        "ten wide by a hundred tall"
    );
    assert_eq!(rows[0]["after"]["area"], "400");
    assert_eq!(
        rows[0]["after"]["box"],
        serde_json::json!([100, 0, 110, 40])
    );
}

/// A finding whose ring runs the other way round is the same finding, and has the same area on
/// both sides of the report: the rings are matched by the area they go round, and measured by it.
#[test]
fn a_ring_drawn_the_other_way_round_keeps_its_area() {
    let dir = scratch();
    let before = run_of(dir.path(), "drawn", pair(0, 10, 100));
    let mut row: Value =
        serde_json::from_str(fs::read_to_string(&before).unwrap().trim()).expect("one finding");
    for ring in row["piece"].as_array_mut().unwrap() {
        ring.as_array_mut().unwrap().reverse();
    }
    let after = dir.path().join("turned.jsonl");
    fs::write(&after, format!("{row}\n")).unwrap();
    let groups = dir.path().join("places.jsonl");

    let out = rectilis(&[
        "compare",
        s(&before),
        s(&after),
        "--all",
        "--groups",
        s(&groups),
    ]);

    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stdout
            .contains("unchanged: space 1/0:50 at 100,0 110,100, area 1000 -> 1000"),
        "{}",
        out.stdout
    );
    let place: Value = serde_json::from_str(fs::read_to_string(&groups).unwrap().trim()).unwrap();
    assert_eq!(place["after"]["area"], "1000", "{place}");
}

/// A tolerance matches a violation that the edit moved no further than the tolerance allows.
#[test]
fn a_tolerance_matches_a_violation_that_moved_within_it() {
    let dir = scratch();
    let before = run_of(dir.path(), "here", pair(0, 10, 100));
    let after = run_of(dir.path(), "moved", pair(20, 10, 100));

    let apart = rectilis(&["compare", s(&before), s(&after), "--json"]);
    assert_eq!(
        apart.code, 4,
        "twenty units clear of itself: {}",
        apart.stdout
    );
    assert_eq!(apart.json()["places"]["new"], 1);
    assert_eq!(apart.json()["places"]["fixed"], 1);

    let together = rectilis(&[
        "compare",
        s(&before),
        s(&after),
        "--tolerance",
        "20",
        "--json",
    ]);
    assert_eq!(together.code, 0, "{}{}", together.stdout, together.stderr);
    assert_eq!(together.json()["places"]["changed"], 1);
}

/// The report counts the places per rule, so a reader sees which rule the edit moved.
#[test]
fn the_report_counts_the_places_of_each_rule() {
    let dir = scratch();
    let before = run_of(dir.path(), "one-rule", pair(0, 10, 100));
    let after = run_of(dir.path(), "one-rule-after", pair(0, 10, 40));

    let out = rectilis(&["compare", s(&before), s(&after), "--json"]);

    let report = out.json();
    assert_eq!(report["by_rule"][0]["rule"], "space 1/0:50");
    assert_eq!(report["by_rule"][0]["changed"], 1);
    assert_eq!(report["by_rule"][0]["new"], 0);
}

/// A findings file with a line that is not a finding names the line, not just the file.
#[test]
fn a_findings_file_that_cannot_be_read_names_the_line() {
    let dir = scratch();
    let good = run_of(dir.path(), "good", pair(0, 10, 100));
    let bad = dir.path().join("bad.jsonl");
    let mut text = fs::read_to_string(&good).unwrap();
    text.push_str("{\"piece\": [[[0, 0], [1, 0], [1, 1]]]}\n");
    fs::write(&bad, text).unwrap();

    let out = rectilis(&["compare", s(&good), s(&bad)]);

    // The same code a malformed waiver file gives: the file is the caller's to fix.
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stderr.contains("bad.jsonl:2") && out.stderr.contains("rule"),
        "the message names the line and what was missing: {}",
        out.stderr
    );
}

/// Text output says only what the later run introduced, unless every place is asked for.
#[test]
fn the_text_report_names_what_the_edit_introduced() {
    let dir = scratch();
    let before = run_of(dir.path(), "quiet", pair(0, 300, 100));
    let after = run_of(dir.path(), "loud", pair(0, 10, 100));

    let out = rectilis(&["compare", s(&before), s(&after)]);

    assert_eq!(out.code, 4, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stdout.contains("new: space 1/0:50 at 100,0 110,100"),
        "the place, in words: {}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("1 new, 0 changed, 0 fixed, 0 unchanged")
    );
}

/// The difference of two layouts, as `diff --findings` writes it.
fn difference_of(dir: &Path, name: &str, first: &Path, second: &Path) -> PathBuf {
    let findings = dir.join(format!("{name}.jsonl"));
    let run = rectilis(&[
        "diff",
        s(first),
        s(second),
        "--findings",
        s(&findings),
        "--json",
    ]);
    assert!(
        run.code == 0 || run.code == 4,
        "{}{}",
        run.stdout,
        run.stderr
    );
    findings
}

/// Two runs of the difference, the second with its layouts the other way round: each piece is
/// where it was, and was removed in one and added in the other. That is not the same place
/// again: what one run says the edit took away, the other says it put there.
#[test]
fn a_piece_of_a_difference_on_the_other_side_is_fixed_and_new() {
    let dir = scratch();
    let a = write_oas(dir.path(), "a", vec![rectangle(0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", vec![rectangle(500, 0, 100, 100)]);
    let forward = difference_of(dir.path(), "forward", &a, &b);
    let backward = difference_of(dir.path(), "backward", &b, &a);

    let same = rectilis(&["compare", s(&forward), s(&forward), "--json"]);
    assert_eq!(same.code, 0, "{}{}", same.stdout, same.stderr);
    assert_eq!(same.json()["places"]["unchanged"], 2);

    let out = rectilis(&["compare", s(&forward), s(&backward), "--json"]);
    assert_eq!(out.code, 4, "{}{}", out.stdout, out.stderr);
    let report = out.json();
    assert_eq!(report["places"]["new"], 2, "{report}");
    assert_eq!(report["places"]["fixed"], 2, "{report}");
    assert_eq!(report["places"]["unchanged"], 0, "{report}");
}

/// A run written before pieces had a side, compared with one that has them either way round: the
/// pieces are the same, so the places are unchanged, as an older reader of the file says.
#[test]
fn a_run_without_sides_compares_with_one_that_has_them() {
    let dir = scratch();
    let a = write_oas(dir.path(), "a", vec![rectangle(0, 0, 100, 100)]);
    let b = write_oas(dir.path(), "b", vec![rectangle(500, 0, 100, 100)]);
    let sided = difference_of(dir.path(), "sided", &a, &b);
    let plain = dir.path().join("plain.jsonl");
    let lines: Vec<String> = fs::read_to_string(&sided)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            row.as_object_mut().unwrap().remove("side");
            row.to_string()
        })
        .collect();
    assert_eq!(lines.len(), 2);
    fs::write(&plain, lines.join("\n") + "\n").unwrap();

    for (before, after) in [(&plain, &sided), (&sided, &plain)] {
        let out = rectilis(&["compare", s(before), s(after), "--json"]);
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
        let report = out.json();
        assert_eq!(report["places"]["unchanged"], 2, "{report}");
        assert_eq!(report["places"]["new"], 0, "{report}");
        assert_eq!(report["places"]["fixed"], 0, "{report}");
    }
}

/// The help says what a groups line holds, as the groups file writes it: the category and the
/// cell beside the rule, which are what tell two places of one rule name apart.
#[test]
fn the_help_names_what_a_groups_line_holds() {
    let run = rectilis(&["compare", "--help"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let text = run.stdout.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(text.contains("its category, rule and cell"), "{text}");
}
