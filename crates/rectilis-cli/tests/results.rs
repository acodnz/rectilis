// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis results import|export`: another tool's results through the command line, into
//! `compare` and back out.
//!
//! The report database here is written by hand in this file, from the format's public
//! description only (see `PROVENANCE.md`). No file another tool wrote is used.
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {} {}", self.stdout, self.stderr))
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

/// Hand-written: two groups of rules, a waived item, an item of text only.
const DATABASE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<report-database>
 <description>hand-written</description>
 <generator>a checker</generator>
 <top-cell>TOP</top-cell>
 <categories>
  <category><name>met1</name><categories>
   <category><name>m1.1</name></category>
   <category><name>m1.2</name></category>
  </categories></category>
  <category><name>via</name></category>
 </categories>
 <cells><cell><name>TOP</name></cell></cells>
 <items>
  <item><tags/><category>met1.'m1.1'</category><cell>TOP</cell><visited>false</visited>
   <values><value>box: (0,0;0.1,0.2)</value></values></item>
  <item><tags/><category>met1.'m1.1'</category><cell>TOP</cell><visited>false</visited>
   <values><value>box: (1,1;1.1,1.2)</value></values></item>
  <item><tags>waived</tags><category>met1.'m1.2'</category><cell>TOP</cell><visited>true</visited>
   <comment>agreed</comment>
   <values><value>polygon: (2,2;3,2;3,2.5;2.5,2.5;2.5,3;2,3)</value></values></item>
  <item><tags/><category>via</category><cell>TOP</cell><visited>false</visited>
   <values><value>edge: (4,4;5,4)</value></values></item>
  <item><tags/><category>via</category><cell/><visited>false</visited>
   <values><value>text: 'a message'</value></values></item>
 </items>
</report-database>
"#;

#[test]
fn an_import_counts_every_category_and_compares_unchanged_with_itself() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("drc.xml");
    fs::write(&db, DATABASE).unwrap();
    let run = dir.path().join("run.jsonl");

    let r = rectilis(&[
        "results",
        "import",
        s(&db),
        "--out",
        s(&run),
        "--dbu",
        "1nm",
        "--json",
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let report = r.json();
    assert_eq!(report["findings"], 4);
    assert_eq!(report["reviews"], 1);
    assert_eq!(report["without_geometry"], 1);
    assert_eq!(
        report["categories"],
        json!([
            {"path": ["met1"], "findings": 0, "without_geometry": 0},
            {"path": ["met1", "m1.1"], "findings": 2, "without_geometry": 0},
            {"path": ["met1", "m1.2"], "findings": 1, "without_geometry": 0},
            {"path": ["via"], "findings": 1, "without_geometry": 1},
        ])
    );
    let review = dir.path().join("run.review.jsonl");
    assert_eq!(report["review"], s(&review));
    let lines = fs::read_to_string(&review).unwrap();
    assert_eq!(lines.lines().count(), 1);
    assert!(lines.contains("\"flag\":\"waived\"") && lines.contains("\"note\":\"agreed\""));

    let c = rectilis(&["compare", s(&run), s(&run), "--json"]);
    assert_eq!(c.code, 0, "{}", c.stderr);
    let places = &c.json()["places"];
    assert_eq!(places["unchanged"], 4);
    assert_eq!(places["new"], 0);
    assert_eq!(places["changed"], 0);
    assert_eq!(places["fixed"], 0);
}

#[test]
fn export_then_import_gives_the_same_findings_and_review_to_the_byte() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("drc.xml");
    fs::write(&db, DATABASE).unwrap();
    let run = dir.path().join("run.jsonl");
    let back = dir.path().join("back.xml");
    let again = dir.path().join("again.jsonl");
    for args in [
        vec![
            "results",
            "import",
            s(&db),
            "--out",
            s(&run),
            "--dbu",
            "0.001um",
        ],
        vec![
            "results",
            "export",
            s(&run),
            "--out",
            s(&back),
            "--dbu",
            "1nm",
            "--top",
            "TOP",
        ],
        vec![
            "results",
            "import",
            s(&back),
            "--out",
            s(&again),
            "--dbu",
            "1nm",
        ],
    ] {
        let r = rectilis(&args);
        assert_eq!(r.code, 0, "{args:?}: {}", r.stderr);
    }
    assert_eq!(fs::read(&again).unwrap(), fs::read(&run).unwrap());
    assert_eq!(
        fs::read(dir.path().join("again.review.jsonl")).unwrap(),
        fs::read(dir.path().join("run.review.jsonl")).unwrap()
    );
}

#[test]
fn a_file_that_is_not_a_report_database_is_refused_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run.jsonl");
    for (text, code) in [
        (
            "<?xml version=\"1.0\"?><!DOCTYPE r [<!ENTITY a \"a\">]><report-database/>",
            "invalid_input",
        ),
        ("<other/>", "invalid_input"),
        (
            "<report-database><items><item><category>a</category><values><value>box: (0.0005,0;1,1)</value></values></item></items></report-database>",
            "invalid_input",
        ),
    ] {
        let db = dir.path().join("bad.xml");
        fs::write(&db, text).unwrap();
        let r = rectilis(&[
            "results",
            "import",
            s(&db),
            "--out",
            s(&run),
            "--dbu",
            "1nm",
            "--json",
        ]);
        assert_eq!(r.code, 2, "{text}: {}", r.stdout);
        assert_eq!(r.json()["code"], code);
        assert!(!run.exists());
    }
    // A database unit that is not a length is the caller's mistake.
    let db = dir.path().join("drc.xml");
    fs::write(&db, DATABASE).unwrap();
    let r = rectilis(&[
        "results",
        "import",
        s(&db),
        "--out",
        s(&run),
        "--dbu",
        "0.001",
    ]);
    assert_eq!(r.code, 1, "{}", r.stderr);
    // And the output is not written over a layout's index or a file of another kind.
    fs::write(&run, "not findings\n").unwrap();
    let r = rectilis(&[
        "results",
        "import",
        s(&db),
        "--out",
        s(&run),
        "--dbu",
        "1nm",
        "--json",
    ]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(fs::read_to_string(&run).unwrap(), "not findings\n");
}

/// A second import beside a review keeps it: the reader's lines stay, the database's flags are
/// added only for findings the review does not hold, and the report says how many reviews were
/// kept and how many of them are findings of the new run.
#[test]
fn a_second_import_keeps_the_review_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("drc.xml");
    fs::write(&db, DATABASE).unwrap();
    let run = dir.path().join("run.jsonl");
    let import = || {
        let r = rectilis(&[
            "results",
            "import",
            s(&db),
            "--out",
            s(&run),
            "--dbu",
            "1nm",
            "--json",
        ]);
        assert_eq!(r.code, 0, "{}", r.stderr);
        r.json()
    };
    import();
    let review = dir.path().join("run.review.jsonl");
    // The reader marks the first finding important, and un-waives the waived one; and one line is
    // of a finding no run of these checks reports.
    let mut text = fs::read_to_string(&review).unwrap();
    for line in [
        json!({"flag": "important", "category": ["met1"], "rule": "m1.1",
               "piece": [[[0, 0], [100, 0], [100, 200], [0, 200]]], "note": "mine"}),
        json!({"flag": "visited", "category": ["met1"], "rule": "m1.2",
               "piece": [[[2000, 2000], [3000, 2000], [3000, 2500], [2500, 2500], [2500, 3000],
                          [2000, 3000]]]}),
        json!({"flag": "waived", "rule": "gone", "piece": [[[9, 9], [10, 9], [10, 10], [9, 10]]]}),
    ] {
        text.push_str(&format!("{line}\n"));
    }
    fs::write(&review, &text).unwrap();

    let report = import();
    assert_eq!(
        fs::read_to_string(&review).unwrap(),
        text,
        "nothing added or lost"
    );
    assert_eq!(report["review_kept"], 3);
    assert_eq!(report["review_matching"], 2);
    assert_eq!(report["reviews_added"], 0);
    let reviews = rectilis_index::findings::read_reviews(&review).unwrap();
    let flags: Vec<(&str, &str)> = reviews
        .iter()
        .map(|r| (r.finding.rule.as_str(), r.flag.name()))
        .collect();
    assert_eq!(
        flags,
        [
            ("m1.2", "visited"),
            ("m1.1", "important"),
            ("gone", "waived")
        ]
    );

    // A review that does not read stops the import, and the findings are not written.
    fs::write(&review, "{\"flag\":\n{}\n").unwrap();
    fs::remove_file(&run).unwrap();
    let r = rectilis(&[
        "results",
        "import",
        s(&db),
        "--out",
        s(&run),
        "--dbu",
        "1nm",
        "--json",
    ]);
    assert_ne!(r.code, 0);
    assert!(!run.exists());
}

/// `compare` counts per category, rule and cell: the same rule name under two categories and in
/// two cells is three rows, each counting its own places once, and the groups file and the text
/// name the category and the cell, so places whose boxes coincide can be told apart.
#[test]
fn compare_counts_and_names_each_place_by_category_rule_and_cell() {
    let dir = tempfile::tempdir().unwrap();
    let line = |category: &str, cell: Option<&str>| {
        let mut v = json!({
            "category": [category],
            "rule": "m1.1",
            "piece": [[[0, 0], [10, 0], [10, 10], [0, 10]]],
        });
        if let Some(cell) = cell {
            v["cell"] = json!(cell);
        }
        format!("{v}\n")
    };
    let before = dir.path().join("before.jsonl");
    let after = dir.path().join("after.jsonl");
    fs::write(
        &before,
        [
            line("met1", None),
            line("met2", None),
            line("met1", Some("INV")),
        ]
        .concat(),
    )
    .unwrap();
    fs::write(&after, [line("met1", None), line("met2", None)].concat()).unwrap();
    let groups = dir.path().join("places.jsonl");
    let r = rectilis(&[
        "compare",
        s(&before),
        s(&after),
        "--groups",
        s(&groups),
        "--json",
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let report = r.json();
    let rows = report["by_rule"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    let total: u64 = rows
        .iter()
        .map(|row| {
            ["new", "changed", "fixed", "unchanged"]
                .iter()
                .map(|k| row[k].as_u64().unwrap())
                .sum::<u64>()
        })
        .sum();
    assert_eq!(total, 3, "each place counted once");
    let fixed: Vec<&Value> = rows.iter().filter(|r| r["fixed"] == 1).collect();
    assert_eq!(fixed.len(), 1);
    assert_eq!(fixed[0]["cell"], "INV");
    assert_eq!(fixed[0]["category"], json!(["met1"]));

    let places: Vec<Value> = fs::read_to_string(&groups)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let mut named: Vec<(Value, Value, &str)> = places
        .iter()
        .map(|p| {
            (
                p["category"].clone(),
                p["cell"].clone(),
                p["change"].as_str().unwrap(),
            )
        })
        .collect();
    named.sort_by_key(|n| format!("{n:?}"));
    assert_eq!(
        named,
        vec![
            (json!(["met1"]), Value::Null, "unchanged"),
            (json!(["met1"]), json!("INV"), "fixed"),
            (json!(["met2"]), Value::Null, "unchanged"),
        ]
    );

    let r = rectilis(&["compare", s(&before), s(&after), "--all"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains("fixed: met1 > m1.1 in INV at"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("unchanged: met2 > m1.1 at"),
        "{}",
        r.stdout
    );
}
