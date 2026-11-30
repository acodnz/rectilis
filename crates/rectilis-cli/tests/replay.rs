// SPDX-License-Identifier: MIT OR Apache-2.0
//! `RECTILIS_RECORD` and `rectilis replay`: a session of calls recorded as they were typed runs
//! again to the same bytes; an input that changed since is reported as that, an output that
//! differs is reported with the call that printed or wrote it, and calls recorded at once each
//! keep a line of their own.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Boundary, Element, Library, Structure};
use rectilis_geom::Point;
use serde_json::Value;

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

fn rectilis(cwd: &Path, record: Option<&Path>, index_dir: &Path, args: &[&str]) -> Run {
    let mut c = Command::new(env!("CARGO_BIN_EXE_rectilis"));
    c.args(args)
        .current_dir(cwd)
        .env("RECTILIS_INDEX_DIR", index_dir)
        .env_remove("RECTILIS_RECORD");
    if let Some(r) = record {
        c.env("RECTILIS_RECORD", r);
    }
    let out = c.output().expect("run rectilis");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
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

/// A 200 x 200 layout of three layers at `path`; `moved` moves one corner of one shape.
fn layout(path: &Path, moved: bool) {
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".to_string(),
            elements: vec![
                rect(1, 0, 0, 100, if moved { 101 } else { 100 }),
                rect(1, 104, 0, 150, 100),
                rect(2, 50, 50, 150, 150),
                rect(3, 195, 195, 200, 200),
            ],
        }],
    };
    fs::write(path, library_bytes(&lib).expect("serialise")).expect("write");
}

/// The calls of the session every test starts from, as an agent types them: each command once,
/// some with `--json` and some as text, one that fails, one that finds a difference.
const CALLS: &[&[&str]] = &[
    &["info", "a.gds", "--json"],
    &["index", "a.gds", "--json", "--quiet"],
    &["info", "a.gds"],
    &["stats", "a.gds", "--json"],
    &[
        "view",
        "a.gds",
        "--box",
        "0,0,160,160",
        "--out",
        "v.json",
        "--json",
    ],
    &[
        "render",
        "--view",
        "v.json",
        "--png",
        "out/v.png",
        "--width",
        "64",
        "--json",
    ],
    &["render", "a.gds", "--png", "whole.png", "--width", "64"],
    &[
        "render",
        "a.gds",
        "--box",
        "0,0,200,200",
        "--png",
        "part.png",
        "--width",
        "64",
    ],
    &["diff", "a.gds", "b.gds", "--json", "--findings", "d.jsonl"],
    &[
        "check",
        "a.gds",
        "--space",
        "1/0:10dbu",
        "--findings",
        "f.jsonl",
        "--json",
    ],
    &["compare", "f.jsonl", "f.jsonl", "--json"],
    &["info", "missing.gds", "--json"],
];

struct Session {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    index_dir: PathBuf,
    file: PathBuf,
}

/// Records [`CALLS`] in a fresh folder, checking that recording changed nothing a call printed.
fn recorded() -> Session {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap().join("work");
    let index_dir = dir.with_file_name("index");
    fs::create_dir_all(dir.join("out")).unwrap();
    layout(&dir.join("a.gds"), false);
    layout(&dir.join("b.gds"), true);
    let file = dir.join("session.jsonl");
    for args in CALLS {
        let run = rectilis(&dir, Some(&file), &index_dir, args);
        if args[0] == "view" {
            let again = rectilis(&dir, None, &index_dir, args);
            assert_eq!(
                run.stdout, again.stdout,
                "recording changed what view printed"
            );
        }
        let expected = match args[1] {
            _ if args[0] == "diff" || args[0] == "check" => 4,
            "missing.gds" => 3,
            _ if args.contains(&"whole.png") => 1,
            _ => 0,
        };
        assert_eq!(run.code, expected, "{args:?}: {}{}", run.stdout, run.stderr);
    }
    Session {
        _tmp: tmp,
        dir,
        index_dir,
        file,
    }
}

fn replay(s: &Session) -> (i32, Value) {
    let run = rectilis(
        &s.dir,
        None,
        &s.index_dir,
        &["replay", "session.jsonl", "--json"],
    );
    let report = run.json();
    (run.code, report)
}

fn lines(s: &Session) -> Vec<Value> {
    fs::read_to_string(&s.file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).expect("a line is one JSON object"))
        .collect()
}

#[test]
fn a_recorded_session_replays_to_the_same_bytes() {
    let s = recorded();
    let calls = lines(&s);
    assert_eq!(calls.len(), CALLS.len());
    for (call, args) in calls.iter().zip(CALLS) {
        assert_eq!(call["args"], serde_json::json!(args));
        assert_eq!(call["cwd"], ".");
    }
    assert_eq!(calls[5]["writes"][0]["path"], "out/v.png");
    assert!(calls[5]["writes"][0]["content_hash"].is_string());
    assert_eq!(calls[2]["reads"][0]["indexed"], true);

    let (code, report) = replay(&s);
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(report["reproduced"], CALLS.len());
    assert!(report["first_difference"].is_null());
    assert!(!s.dir.join("out/v.png.replay").exists());
}

#[test]
fn a_changed_input_is_reported_as_one() {
    let s = recorded();
    layout(&s.dir.join("b.gds"), false);
    let (code, report) = replay(&s);
    assert_eq!(code, 4, "{report:#}");
    let first = &report["first_difference"];
    assert_eq!(first["call"], 9, "{report:#}");
    assert_eq!(first["status"], "input_changed");
    assert_eq!(first["differences"][0]["what"], "read");
    assert_eq!(first["differences"][0]["path"], "b.gds");
    assert_eq!(report["reproduced"], CALLS.len() - 1, "{report:#}");
}

/// Writes the session back with `edit` applied to call `n`, counted from 1.
fn edit(s: &Session, n: usize, edit: impl FnOnce(&mut Value)) {
    let mut calls = lines(s);
    edit(&mut calls[n - 1]);
    let text: String = calls.iter().map(|c| format!("{c}\n")).collect();
    fs::write(&s.file, text).unwrap();
}

#[test]
fn a_different_output_names_the_call() {
    let s = recorded();
    let wrong = "xxh3-128-chunked:00000000000000000000000000000000";
    edit(&s, 4, |c| c["stdout"]["content_hash"] = wrong.into());
    edit(&s, 6, |c| c["writes"][0]["content_hash"] = wrong.into());
    let (code, report) = replay(&s);
    assert_eq!(code, 4, "{report:#}");
    let first = &report["first_difference"];
    assert_eq!(first["call"], 4);
    assert_eq!(first["status"], "differs");
    assert_eq!(first["differences"][0]["what"], "stdout");
    assert_eq!(first["differences"][0]["recorded"]["content_hash"], wrong);
    let sixth = &report["results"][5];
    assert_eq!(sixth["status"], "differs", "{report:#}");
    assert_eq!(sixth["differences"][0]["what"], "written");
    assert_eq!(sixth["differences"][0]["path"], "out/v.png");
    assert_eq!(report["reproduced"], CALLS.len() - 2);
}

#[test]
fn a_different_exit_code_is_reported() {
    let s = recorded();
    edit(&s, 9, |c| c["exit"] = 0.into());
    let (_, report) = replay(&s);
    let d = &report["first_difference"];
    assert_eq!(d["call"], 9);
    assert_eq!(d["differences"][0]["what"], "exit");
    assert_eq!(d["differences"][0]["replayed"], 4);
}

#[test]
fn a_call_that_writes_outside_the_session_is_not_replayed() {
    let s = recorded();
    let outside = s.dir.with_file_name("elsewhere.png");
    let outside = outside.to_str().unwrap();
    let file = s.dir.join("session.jsonl");
    let args = [
        "render",
        "a.gds",
        "--box",
        "0,0,200,200",
        "--png",
        outside,
        "--width",
        "16",
        "--json",
    ];
    let run = rectilis(&s.dir, Some(&file), &s.index_dir, &args);
    assert_eq!(run.code, 0, "{}{}", run.stdout, run.stderr);
    let before = fs::read(outside).unwrap();
    fs::remove_file(outside).unwrap();
    let (code, report) = replay(&s);
    assert_eq!(code, 4);
    let last = &report["first_difference"];
    assert_eq!(last["call"], CALLS.len() + 1);
    assert_eq!(last["status"], "not_replayable");
    assert!(!Path::new(outside).exists(), "replay wrote over {outside}");
    assert!(!before.is_empty());
}

#[test]
fn calls_recorded_at_once_keep_a_line_each() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let index_dir = dir.join("index");
    layout(&dir.join("a.gds"), false);
    let file = dir.join("session.jsonl");
    assert_eq!(
        rectilis(&dir, None, &index_dir, &["index", "a.gds"]).code,
        0
    );
    let n = 16;
    let children: Vec<_> = (0..n)
        .map(|i| {
            Command::new(env!("CARGO_BIN_EXE_rectilis"))
                .args([
                    "view",
                    "a.gds",
                    "--box",
                    &format!("0,0,{},100", 100 + i),
                    "--json",
                ])
                .current_dir(&dir)
                .env("RECTILIS_INDEX_DIR", &index_dir)
                .env("RECTILIS_RECORD", &file)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    let text = fs::read_to_string(&file).unwrap();
    let mut boxes: Vec<String> = text
        .lines()
        .map(|l| {
            let call: Value = serde_json::from_str(l).expect("a whole line");
            call["args"][3].as_str().unwrap().to_owned()
        })
        .collect();
    boxes.sort();
    let mut expected: Vec<String> = (0..n).map(|i| format!("0,0,{},100", 100 + i)).collect();
    expected.sort();
    assert_eq!(boxes, expected);
    let run = rectilis(
        &dir,
        None,
        &index_dir,
        &["replay", "session.jsonl", "--json"],
    );
    assert_eq!(run.code, 0, "{}", run.stdout);
}

#[test]
fn a_session_line_that_is_not_a_call_is_refused_with_its_number() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("s.jsonl");
    fs::write(&file, "\n{\"rectilis_session\":1,\"args\":[]}\n").unwrap();
    let run = rectilis(
        tmp.path(),
        None,
        tmp.path(),
        &["replay", "s.jsonl", "--json"],
    );
    assert_eq!(run.code, 2);
    let e = run.json();
    assert_eq!(e["code"], "invalid_input");
    assert!(e["error"].as_str().unwrap().contains("line 2"), "{e}");
}

/// A file a call reads is copied into the replay's folder, and a later call that writes the same
/// file in place writes replay's copy, not the session's.
#[test]
fn replay_leaves_a_file_it_read_as_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap().join("work");
    let index_dir = dir.with_file_name("index");
    fs::create_dir_all(&dir).unwrap();
    layout(&dir.join("a.gds"), false);
    let check = |rule: &str, record: Option<&Path>| {
        let args = [
            "check",
            "a.gds",
            "--space",
            rule,
            "--findings",
            "f.jsonl",
            "--json",
        ];
        rectilis(&dir, record, &index_dir, &args)
    };
    assert_eq!(check("1/0:10dbu", None).code, 4);
    let before = fs::read(dir.join("f.jsonl")).unwrap();
    let file = dir.join("session.jsonl");
    let compare = ["compare", "f.jsonl", "f.jsonl", "--json"];
    assert_eq!(rectilis(&dir, Some(&file), &index_dir, &compare).code, 0);
    assert_eq!(check("1/0:3dbu", Some(&file)).code, 0);
    fs::write(dir.join("f.jsonl"), &before).unwrap();

    let (code, report) = {
        let run = rectilis(
            &dir,
            None,
            &index_dir,
            &["replay", "session.jsonl", "--json"],
        );
        (run.code, run.json())
    };
    assert_eq!(code, 0, "{report:#}");
    assert_eq!(
        fs::read(dir.join("f.jsonl")).unwrap(),
        before,
        "replay wrote into the session's f.jsonl"
    );
}

/// An index named by its full path is outside the session's folder, and building it would write
/// there.
#[test]
fn a_call_with_an_index_outside_the_session_is_not_replayed() {
    let s = recorded();
    let elsewhere = s.dir.with_file_name("elsewhere-index");
    let args = [
        "index",
        "a.gds",
        "--index-dir",
        elsewhere.to_str().unwrap(),
        "--json",
        "--quiet",
    ];
    assert_eq!(rectilis(&s.dir, Some(&s.file), &s.index_dir, &args).code, 0);
    fs::remove_dir_all(&elsewhere).unwrap();
    let (code, report) = replay(&s);
    assert_eq!(code, 4);
    assert_eq!(report["first_difference"]["call"], CALLS.len() + 1);
    assert_eq!(report["first_difference"]["status"], "not_replayable");
    assert!(
        !elsewhere.exists(),
        "replay built an index in {elsewhere:?}"
    );
}

/// A hand-edited path that climbs out of the session's folder is refused before anything runs.
#[test]
fn a_path_out_of_the_session_by_dots_is_refused() {
    let s = recorded();
    edit(&s, 1, |c| c["reads"][0]["path"] = "../a.gds".into());
    fs::copy(s.dir.join("a.gds"), s.dir.with_file_name("a.gds")).unwrap();
    let out = s.dir.with_file_name("replayed");
    let run = rectilis(
        &s.dir,
        None,
        &s.index_dir,
        &[
            "replay",
            "session.jsonl",
            "--json",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(run.json()["error"].as_str().unwrap().contains("line 1"));
    assert!(
        !out.exists(),
        "replay made its folder before reading the whole session"
    );
}

/// What reads a recorded call's output stops early: the call meets a closed stdout, as it would
/// unrecorded, and is not recorded, since what it printed was cut off.
#[test]
fn a_call_whose_reader_stops_ends_as_it_would_unrecorded() {
    use std::io::Read;
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".to_string(),
            elements: (0..4000).map(|i| rect(i, 0, 0, 5, 5)).collect(),
        }],
    };
    fs::write(dir.join("a.gds"), library_bytes(&lib).unwrap()).unwrap();
    let file = dir.join("session.jsonl");
    let run = |record: bool| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rectilis"));
        c.args(["stats", "a.gds", "--quiet"])
            .current_dir(&dir)
            .env("RECTILIS_INDEX_DIR", dir.join("index"))
            .env_remove("RECTILIS_RECORD")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        if record {
            c.env("RECTILIS_RECORD", &file);
        }
        let mut child = c.spawn().unwrap();
        let mut first = [0u8; 1];
        child.stdout.take().unwrap().read_exact(&mut first).unwrap();
        child.wait().unwrap().code()
    };
    let alone = run(false);
    assert_ne!(
        alone,
        Some(0),
        "stats printed too little to meet a closed pipe"
    );
    assert_eq!(run(true), alone);
    assert!(
        !file.exists(),
        "a cut-off call was recorded: {alone:?} {}",
        fs::read_to_string(&file).unwrap()
    );
}

/// Records `info notes.gds`, then `check a.gds` writing its findings to `findings`, in `dir`;
/// runs `restore` to put `notes.gds` back as it was, since the findings were written in its place;
/// and replays the session into a fresh folder.
fn notes_then_findings(
    dir: &Path,
    findings: &str,
    between: &dyn Fn(),
    restore: &dyn Fn(),
) -> Value {
    let index_dir = dir.with_file_name("index");
    let file = dir.join("session.jsonl");
    layout(&dir.join("a.gds"), false);
    let calls: [&[&str]; 2] = [
        &["info", "notes.gds", "--json"],
        &[
            "check",
            "a.gds",
            "--space",
            "1/0:10dbu",
            "--findings",
            findings,
            "--json",
        ],
    ];
    for (i, args) in calls.into_iter().enumerate() {
        if i == 1 {
            between();
        }
        let run = rectilis(dir, Some(&file), &index_dir, args);
        assert!(
            run.code == 0 || run.code == 4,
            "{}{}",
            run.stdout,
            run.stderr
        );
    }
    restore();
    let out = dir.with_file_name("replayed");
    let run = rectilis(
        dir,
        None,
        &index_dir,
        &[
            "replay",
            "session.jsonl",
            "--json",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    run.json()
}

/// On a file system that ignores case, `NOTES.GDS` is the file `notes.gds` an earlier call read,
/// and writing it must reach replay's own copy, not the session's. The layout is away while the
/// findings are recorded, since findings are never written over a layout, and is back before the
/// replay.
#[test]
fn a_write_to_a_read_by_another_spelling_leaves_the_session_as_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap().join("work");
    fs::create_dir_all(&dir).unwrap();
    layout(&dir.join("notes.gds"), true);
    let before = fs::read(dir.join("notes.gds")).unwrap();
    let notes = dir.join("notes.gds");
    let report = notes_then_findings(
        &dir,
        "NOTES.GDS",
        &|| fs::remove_file(&notes).unwrap(),
        &|| layout(&notes, true),
    );
    assert_eq!(report["calls"], 2, "{report:#}");
    assert_eq!(
        fs::read(dir.join("notes.gds")).unwrap(),
        before,
        "replay wrote into the session's notes.gds: {report:#}"
    );
}

/// A file of the session's folder that is a symbolic link is read through, and what a call writes
/// at its name stays in replay's folder rather than reaching the file it points to.
#[cfg(unix)]
#[test]
fn a_write_to_a_read_that_is_a_symbolic_link_stays_in_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let dir = root.join("work");
    fs::create_dir_all(&dir).unwrap();
    let outside = root.join("precious.gds");
    layout(&outside, true);
    std::os::unix::fs::symlink(&outside, dir.join("notes.gds")).unwrap();
    let before = fs::read(&outside).unwrap();
    for findings in ["notes.gds", "NOTES.GDS"] {
        let link = dir.join("notes.gds");
        let report = notes_then_findings(&dir, findings, &|| {}, &|| {
            assert_eq!(fs::read(&outside).unwrap(), before, "{findings} reached it");
            fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&outside, &link).unwrap();
        });
        assert_eq!(report["calls"], 2, "{report:#}");
        assert_eq!(
            fs::read(&outside).unwrap(),
            before,
            "replay of a write to {findings} reached {outside:?}: {report:#}"
        );
        fs::remove_dir_all(root.join("replayed")).unwrap();
        fs::remove_file(dir.join("session.jsonl")).unwrap();
    }
}

/// No name in replay's folder is taken for its own use: a file the session read under any name
/// is left as it was, whatever a later call writes.
#[test]
fn every_file_the_session_read_is_left_as_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap().join("work");
    let index_dir = dir.with_file_name("index");
    fs::create_dir_all(&dir).unwrap();
    layout(&dir.join("a.gds"), false);
    let check = |rule: &str, findings: &str, record: Option<&Path>| {
        let args = [
            "check",
            "a.gds",
            "--space",
            rule,
            "--findings",
            findings,
            "--json",
        ];
        rectilis(&dir, record, &index_dir, &args).code
    };
    let other = "f.jsonl.rectilis-replay";
    assert_eq!(check("1/0:10dbu", "f.jsonl", None), 4);
    assert_eq!(check("1/0:5dbu", other, None), 4);
    let before = fs::read(dir.join(other)).unwrap();
    let first = fs::read(dir.join("f.jsonl")).unwrap();
    assert_ne!(before, first);
    let file = dir.join("session.jsonl");
    let compare = ["compare", "f.jsonl", other, "--json"];
    assert_eq!(rectilis(&dir, Some(&file), &index_dir, &compare).code, 4);
    assert_eq!(check("1/0:3dbu", "f.jsonl", Some(&file)), 0);
    fs::write(dir.join("f.jsonl"), &first).unwrap();
    let run = rectilis(
        &dir,
        None,
        &index_dir,
        &["replay", "session.jsonl", "--json"],
    );
    assert_eq!(
        fs::read(dir.join(other)).unwrap(),
        before,
        "replay wrote into the session's {other}: {}",
        run.stdout
    );
    assert_eq!(run.code, 0, "{}", run.stdout);
}

/// A recorded call is never a replay, which writes temporary folders of its own and the folder
/// its `--out` names, wherever that is; a session edited to hold one does not run it.
#[test]
fn a_replay_in_a_session_is_not_replayed() {
    let s = recorded();
    let planted = s.dir.with_file_name("planted");
    edit(&s, 1, |c| {
        c["args"] = serde_json::json!(["replay", "session.jsonl", "--out", planted]);
    });
    let (code, report) = replay(&s);
    assert_eq!(code, 4);
    assert_eq!(
        report["results"][0]["status"], "not_replayable",
        "{report:#}"
    );
    assert!(!planted.exists(), "a replayed replay wrote {planted:?}");
}

/// An empty `RECTILIS_INDEX_DIR` is as good as unset, which would put the index of a layout
/// named by its full path beside it, outside the session's folder.
#[test]
fn an_empty_index_folder_leaves_a_layout_outside_alone() {
    let s = recorded();
    let outside = s.dir.with_file_name("outside");
    fs::create_dir_all(&outside).unwrap();
    let chip = outside.join("chip.gds");
    layout(&chip, false);
    let args = ["index", chip.to_str().unwrap(), "--json", "--quiet"];
    assert_eq!(rectilis(&s.dir, Some(&s.file), &s.index_dir, &args).code, 0);
    edit(&s, CALLS.len() + 1, |c| {
        c["env"]["RECTILIS_INDEX_DIR"] = "".into();
    });
    let (_, report) = replay(&s);
    let left: Vec<_> = fs::read_dir(&outside)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["chip.gds"], "{report:#}");
}

/// A call cut off as its line was written loses only itself: the next call recorded keeps a line
/// of its own, and replay names the cut-off line rather than passing over it.
#[test]
fn a_line_cut_off_loses_only_itself_and_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let index_dir = dir.join("index");
    layout(&dir.join("a.gds"), false);
    let file = dir.join("s.jsonl");
    let info = ["info", "a.gds", "--json"];
    assert_eq!(rectilis(&dir, Some(&file), &index_dir, &info).code, 0);
    let whole = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{whole}{}", &whole[..whole.len() / 2])).unwrap();
    assert_eq!(rectilis(&dir, Some(&file), &index_dir, &info).code, 0);
    let text = fs::read_to_string(&file).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(
        lines[2],
        whole.trim_end(),
        "the call after the cut-off one was lost"
    );
    let run = rectilis(&dir, None, &index_dir, &["replay", "s.jsonl", "--json"]);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(run.json()["error"].as_str().unwrap().contains("line 2"));
}
