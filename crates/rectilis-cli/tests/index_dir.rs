// SPDX-License-Identifier: MIT OR Apache-2.0
//! `--index-dir` and `$RECTILIS_INDEX_DIR`: every index a command reads kept in one directory,
//! and nothing written beside a layout.
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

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

fn rectilis(args: &[&str], index_dir_var: Option<&str>) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rectilis"));
    command.args(args).env_remove("RECTILIS_INDEX_DIR");
    if let Some(dir) = index_dir_var {
        command.env("RECTILIS_INDEX_DIR", dir);
    }
    let out = command.output().expect("run rectilis");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// Writes `chip.oas` in `dir`: one cell TOP of one rectangle `width` wide on layer 1.
fn write_chip(dir: &Path, width: u64) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: vec![Cell {
            name: "TOP".into(),
            elements: vec![Element::Rectangle(Rectangle {
                layer: 1,
                datatype: 0,
                at: Point::new(0, 0),
                width,
                height: 100,
                repetition: None,
                properties: vec![],
            })],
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
    let path = dir.join("chip.oas");
    fs::write(&path, &bytes).unwrap();
    path
}

fn listing(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn indexes_in(dir: &Path) -> Vec<(String, SystemTime)> {
    let mut found: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".rctidx"))
        .map(|e| {
            (
                e.file_name().into_string().unwrap(),
                e.metadata().unwrap().modified().unwrap(),
            )
        })
        .collect();
    found.sort();
    found
}

/// Two layouts of one file name in two folders, each of which must stay as it is.
struct Pair {
    _root: tempfile::TempDir,
    a: PathBuf,
    b: PathBuf,
    out: PathBuf,
    indexes: PathBuf,
}

impl Pair {
    fn new() -> Pair {
        let root = tempfile::tempdir().unwrap();
        let a = write_chip(&root.path().join("a"), 100);
        let b = write_chip(&root.path().join("b"), 120);
        let out = root.path().join("out");
        fs::create_dir(&out).unwrap();
        let indexes = root.path().join("indexes");
        Pair {
            a,
            b,
            out,
            indexes,
            _root: root,
        }
    }

    fn untouched(&self) {
        for layout in [&self.a, &self.b] {
            assert_eq!(
                listing(layout.parent().unwrap()),
                BTreeSet::from(["chip.oas".to_owned()]),
                "beside {}",
                layout.display()
            );
        }
    }

    /// `diff`, `view --against` and `render --view` of the document it wrote, each with `setting`
    /// in front of the command.
    fn run_all(&self, setting: &[&str], var: Option<&str>) {
        let with = |args: &[&str]| {
            let mut all = setting.to_vec();
            all.extend_from_slice(args);
            rectilis(&all, var)
        };
        let diff = with(&["--json", "--quiet", "diff", s(&self.a), s(&self.b)]);
        assert_eq!(diff.code, 4, "{}{}", diff.stdout, diff.stderr);
        assert!(diff.json().get("error").is_none(), "{}", diff.stdout);
        self.untouched();
        let doc = self.out.join("review.json");
        let view = with(&[
            "--json",
            "--quiet",
            "view",
            s(&self.a),
            "--against",
            s(&self.b),
            "--box",
            "0,0,200,200",
            "--out",
            s(&doc),
        ]);
        assert_eq!(view.code, 0, "{}", view.stderr);
        self.untouched();
        let png = self.out.join("review.png");
        let render = with(&[
            "--json",
            "--quiet",
            "render",
            "--view",
            s(&doc),
            "--png",
            s(&png),
            "--width",
            "64",
        ]);
        assert_eq!(render.code, 0, "{}", render.stderr);
        assert_eq!(
            render.json()["difference"]["pieces"],
            1,
            "{}",
            render.stdout
        );
        self.untouched();
    }
}

/// What the index of `layout` in `--index-dir` reports: built or reused, and why.
fn index_report(setting: &[&str], var: Option<&str>, layout: &Path) -> Value {
    let mut args = setting.to_vec();
    args.extend_from_slice(&["--json", "--quiet", "index", s(layout)]);
    let run = rectilis(&args, var);
    assert_eq!(run.code, 0, "{}", run.stderr);
    run.json()
}

fn holds_both_layouts(setting: &[&str], var: Option<&str>, pair: &Pair) {
    pair.run_all(setting, var);
    let first = indexes_in(&pair.indexes);
    assert_eq!(first.len(), 2, "{first:?}");
    assert_ne!(first[0].0, first[1].0);
    assert!(
        first
            .iter()
            .all(|(name, _)| name.ends_with("-chip.oas.rctidx"))
    );

    pair.run_all(setting, var);
    assert_eq!(indexes_in(&pair.indexes), first, "a second run reuses both");
    for layout in [&pair.a, &pair.b] {
        let v = index_report(setting, var, layout);
        assert_eq!(v["built"], false, "{v}");
        assert!(
            v["index_path"]
                .as_str()
                .unwrap()
                .starts_with(s(&pair.indexes)),
            "{v}"
        );
    }

    write_chip(pair.b.parent().unwrap(), 140);
    let v = index_report(setting, var, &pair.b);
    assert_eq!(v["built"], true, "{v}");
    assert!(v["reason"].as_str().unwrap().contains("Stale"), "{v}");
    pair.untouched();
    assert_eq!(indexes_in(&pair.indexes).len(), 2);
}

#[test]
fn the_option_keeps_both_layouts_indexes_in_the_directory() {
    let pair = Pair::new();
    let dir = pair.indexes.clone();
    holds_both_layouts(&["--index-dir", s(&dir)], None, &pair);
}

#[test]
fn the_variable_keeps_both_layouts_indexes_in_the_directory() {
    let pair = Pair::new();
    let dir = pair.indexes.clone();
    holds_both_layouts(&[], Some(s(&dir)), &pair);
}

#[test]
fn the_option_wins_over_the_variable() {
    let pair = Pair::new();
    let elsewhere = pair.out.join("elsewhere");
    let v = index_report(
        &["--index-dir", s(&pair.indexes)],
        Some(s(&elsewhere)),
        &pair.a,
    );
    assert!(
        v["index_path"]
            .as_str()
            .unwrap()
            .starts_with(s(&pair.indexes)),
        "{v}"
    );
    assert!(!elsewhere.exists());
}

#[test]
fn a_relative_variable_is_refused_and_writes_nothing() {
    let pair = Pair::new();
    let run = rectilis(&["--json", "index", s(&pair.a)], Some("relative/indexes"));
    assert_eq!(run.code, 1, "{}", run.stdout);
    let v = run.json();
    assert_eq!(v["code"], "invalid_argument", "{v}");
    assert_eq!(
        v["error"], "RECTILIS_INDEX_DIR must be an absolute path",
        "{v}"
    );
    pair.untouched();
}

/// `info` writes nothing, but it reads the index the variable names, so a variable no command
/// could use is refused there too rather than answered as no index at all.
#[test]
fn info_refuses_a_relative_variable_as_every_command_does() {
    let pair = Pair::new();
    let run = rectilis(&["--json", "info", s(&pair.a)], Some("relative/indexes"));
    assert_eq!(run.code, 1, "{}", run.stdout);
    let v = run.json();
    assert_eq!(v["code"], "invalid_argument", "{v}");
    assert_eq!(
        v["error"], "RECTILIS_INDEX_DIR must be an absolute path",
        "{v}"
    );
    pair.untouched();
}

#[test]
fn index_and_index_dir_together_are_a_usage_error() {
    let pair = Pair::new();
    let one = pair.out.join("one.rctidx");
    let run = rectilis(
        &[
            "--json",
            "--index",
            s(&one),
            "--index-dir",
            s(&pair.indexes),
            "index",
            s(&pair.a),
        ],
        None,
    );
    assert_eq!(run.code, 1, "{}", run.stdout);
    assert!(run.stdout.contains("--index-dir"), "{}", run.stdout);
    pair.untouched();
}

#[test]
fn without_the_setting_each_index_is_beside_its_layout() {
    let pair = Pair::new();
    let diff = rectilis(&["--json", "--quiet", "diff", s(&pair.a), s(&pair.b)], None);
    assert_eq!(diff.code, 4, "{}", diff.stderr);
    for layout in [&pair.a, &pair.b] {
        assert!(
            listing(layout.parent().unwrap()).contains("chip.oas.rctidx"),
            "beside {}",
            layout.display()
        );
    }
    assert!(!pair.indexes.exists());
}
