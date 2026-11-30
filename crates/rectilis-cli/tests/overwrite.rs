// SPDX-License-Identifier: MIT OR Apache-2.0
//! No command writes over a file it reads: a layout, the second layout, an index, a view, a list
//! or a findings file named as an output is refused before anything is read, through a hard link
//! and another letter case as well as by its own name, and the file is left as it was.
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

fn rectilis(index_dir: &Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .env("RECTILIS_INDEX_DIR", index_dir)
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

/// A one-cell layout with a square on layer 1 whose far corner is at `size`.
fn layout(dir: &Path, name: &str, size: i64) -> PathBuf {
    let p = Point::new;
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".to_string(),
            elements: vec![Element::Boundary(Boundary {
                layer: 1,
                datatype: 0,
                points: vec![p(0, 0), p(size, 0), p(size, size), p(0, size)],
                properties: vec![],
            })],
        }],
    };
    let path = dir.join(name);
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

struct Setup {
    _dir: tempfile::TempDir,
    root: PathBuf,
    index_dir: PathBuf,
    first: PathBuf,
    second: PathBuf,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonical");
    let index_dir = root.join("idx");
    fs::create_dir(&index_dir).expect("index dir");
    let first = layout(&root, "a.gds", 100);
    let second = layout(&root, "b.gds", 120);
    Setup {
        _dir: dir,
        root,
        index_dir,
        first,
        second,
    }
}

impl Setup {
    fn run(&self, args: &[&str]) -> Run {
        rectilis(&self.index_dir, args)
    }

    /// The index `layout` has in the index folder, which the run before built.
    fn index_of(&self, layout: &Path) -> PathBuf {
        let name = format!("-{}.rctidx", layout.file_name().unwrap().to_str().unwrap());
        fs::read_dir(&self.index_dir)
            .expect("index dir")
            .map(|e| e.expect("entry").path())
            .find(|p| p.to_str().unwrap().ends_with(&name))
            .unwrap_or_else(|| panic!("no index of {}", layout.display()))
    }

    fn view_against(&self) -> PathBuf {
        let view = self.root.join("v.json");
        let run = self.run(&[
            "view",
            s(&self.first),
            "--against",
            s(&self.second),
            "--box",
            "0,0,100,100",
            "--out",
            s(&view),
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        view
    }
}

/// Runs `args`, which name `kept` as an output, and holds that the run is refused as
/// `invalid_argument` naming the file, and that `kept` holds the bytes it held before.
fn refused(set: &Setup, args: &[&str], kept: &Path) {
    let before = fs::read(kept).expect("read before");
    let mut with_json = vec!["--json"];
    with_json.extend_from_slice(args);
    let run = set.run(&with_json);
    assert_eq!(run.code, 1, "{args:?}: {} {}", run.stdout, run.stderr);
    let report: Value = serde_json::from_str(&run.stdout).expect("json");
    assert_eq!(report["code"], "invalid_argument", "{report}");
    assert!(
        report["error"]
            .as_str()
            .is_some_and(|e| e.contains("would overwrite")),
        "{report}"
    );
    assert_eq!(fs::read(kept).expect("read after"), before, "{args:?}");
}

#[test]
fn render_of_a_view_writes_over_none_of_the_files_it_names() {
    let set = setup();
    let view = set.view_against();
    let second_index = set.index_of(&set.second);
    for kept in [&set.second, &view, &second_index, &set.first] {
        refused(
            &set,
            &[
                "render",
                "--view",
                s(&view),
                "--png",
                s(kept),
                "--width",
                "8",
            ],
            kept,
        );
    }
}

#[test]
fn a_findings_file_is_not_written_over_the_index_it_reads() {
    let set = setup();
    let run = set.run(&["index", s(&set.first)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let index = set.index_of(&set.first);
    let (a, b) = (s(&set.first), s(&set.second));
    refused(&set, &["diff", a, b, "--findings", s(&index)], &index);
    refused(&set, &["diff", a, b, "--findings", b], &set.second);
    refused(
        &set,
        &["check", a, "--space", "1/0:5dbu", "--findings", s(&index)],
        &index,
    );
}

#[test]
fn view_index_and_compare_do_not_write_over_their_input() {
    let set = setup();
    let a = s(&set.first);
    refused(&set, &["view", a, "--out", a], &set.first);
    refused(&set, &["--index", a, "index", a], &set.first);
    refused(&set, &["--index", a, "stats", a], &set.first);
    let before = set.root.join("before.jsonl");
    let after = set.root.join("after.jsonl");
    for (layout, out) in [(&set.first, &before), (&set.second, &after)] {
        let run = set.run(&[
            "check",
            s(layout),
            "--width",
            "1/0:110dbu",
            "--findings",
            s(out),
        ]);
        assert!(run.code == 0 || run.code == 4, "{}", run.stderr);
    }
    refused(
        &set,
        &["compare", s(&before), s(&after), "--groups", s(&before)],
        &before,
    );
}

#[cfg(unix)]
#[test]
fn another_name_for_an_input_is_the_input() {
    let set = setup();
    let link = set.root.join("link.gds");
    fs::hard_link(&set.second, &link).expect("hard link");
    let view = set.view_against();
    refused(
        &set,
        &[
            "render",
            "--view",
            s(&view),
            "--png",
            s(&link),
            "--width",
            "8",
        ],
        &set.second,
    );
    let symlink = set.root.join("sym.gds");
    std::os::unix::fs::symlink(&set.first, &symlink).expect("symlink");
    refused(
        &set,
        &["view", s(&symlink), "--out", s(&set.first)],
        &set.first,
    );
    let upper = set.root.join("B.GDS");
    if upper.exists() {
        refused(
            &set,
            &[
                "render",
                "--view",
                s(&view),
                "--png",
                s(&upper),
                "--width",
                "8",
            ],
            &set.second,
        );
    }
}

/// Two outputs of one run may not name one file, since the second would replace the first.
#[test]
fn two_outputs_may_not_share_a_file() {
    let set = setup();
    let out = set.root.join("v.views.json");
    let run = set.run(&[
        "view",
        s(&set.first),
        "--box",
        "0,0,10,10",
        "--out",
        s(&out),
        "--add",
        s(&out),
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(!out.exists());
}

/// What is not an alias is not refused: a layout compared with itself shares its index, and a
/// list added to is the list written.
#[test]
fn a_file_read_twice_or_added_to_is_not_refused() {
    let set = setup();
    let a = s(&set.first);
    let run = set.run(&["diff", a, a]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let list = set.root.join("l.views.json");
    for _ in 0..2 {
        let run = set.run(&["view", a, "--box", "0,0,10,10", "--add", s(&list)]);
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
}

/// Findings an earlier run left, which a run may write over.
const EARLIER_FINDINGS: &str = "{\"rule\":\"width 1/0:110\",\"piece\":[]}\n";
/// Groups an earlier run left, which a run may write over.
const EARLIER_GROUPS: &str = "{\"rule\":\"width 1/0:110\",\"change\":\"new\"}\n";

/// A findings or groups file is written beside its path and renamed into place, so a file that
/// shares the old one's inode - a mapping of it, or a hard link - keeps the bytes it had.
#[cfg(unix)]
#[test]
fn an_output_replaces_its_path_and_not_the_file_there() {
    let set = setup();
    let a = s(&set.first);
    let findings = set.root.join("f.jsonl");
    let kept = set.root.join("kept.jsonl");
    fs::write(&kept, EARLIER_FINDINGS).expect("write");
    fs::hard_link(&kept, &findings).expect("hard link");
    let run = set.run(&[
        "check",
        a,
        "--width",
        "1/0:110dbu",
        "--findings",
        s(&findings),
    ]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(fs::read_to_string(&kept).unwrap(), EARLIER_FINDINGS);
    assert!(fs::read_to_string(&findings).unwrap().contains("width"));
    let groups = set.root.join("g.jsonl");
    let kept_groups = set.root.join("kept-groups.jsonl");
    fs::write(&kept_groups, EARLIER_GROUPS).expect("write");
    fs::hard_link(&kept_groups, &groups).expect("hard link");
    let run = set.run(&[
        "compare",
        s(&findings),
        s(&findings),
        "--groups",
        s(&groups),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(fs::read_to_string(&kept_groups).unwrap(), EARLIER_GROUPS);
    let leftovers: Vec<_> = fs::read_dir(&set.root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".rectilis-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// A check that fails at a later rule leaves the findings file as it was before the run, not
/// holding the lines of the rules before it as if they were the whole answer.
#[test]
fn a_check_that_fails_leaves_the_findings_file_as_it_was() {
    let set = setup();
    let p = Point::new;
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".to_string(),
            elements: vec![
                Element::Boundary(Boundary {
                    layer: 1,
                    datatype: 0,
                    points: vec![p(0, 0), p(10, 0), p(10, 10), p(0, 10)],
                    properties: vec![],
                }),
                Element::Boundary(Boundary {
                    layer: 5,
                    datatype: 0,
                    points: vec![p(0, 0), p(100, 0), p(0, 70)],
                    properties: vec![],
                }),
            ],
        }],
    };
    let file = set.root.join("slanted.gds");
    fs::write(&file, library_bytes(&lib).expect("serialise")).expect("write");
    let findings = set.root.join("f.jsonl");
    fs::write(&findings, EARLIER_FINDINGS).expect("write");
    let run = set.run(&[
        "check",
        s(&file),
        "--width",
        "1/0:30dbu",
        "--area",
        "5/0:100000dbu2",
        "--findings",
        s(&findings),
    ]);
    assert_eq!(run.code, 2, "{} {}", run.stdout, run.stderr);
    assert_eq!(fs::read_to_string(&findings).unwrap(), EARLIER_FINDINGS);
    let leftovers: Vec<_> = fs::read_dir(&set.root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".rectilis-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// A findings, groups or picture file may be a device or a pipe: it is written to as it is, since
/// a file renamed into its place would replace it, and `/dev` lets no file be made beside it.
#[cfg(unix)]
#[test]
fn an_output_to_a_device_is_written_to_the_device() {
    let set = setup();
    let a = s(&set.first);
    let check = |out: &str| {
        set.run(&[
            "--json",
            "check",
            a,
            "--width",
            "1/0:110dbu",
            "--findings",
            out,
        ])
    };
    let run = check("/dev/null");
    assert_eq!(run.code, 4, "{} {}", run.stdout, run.stderr);
    let run = check("/dev/stdout");
    assert_eq!(run.code, 4, "{} {}", run.stdout, run.stderr);
    assert!(
        run.stdout.lines().any(|l| l.contains("\"width\"")) && run.stdout.lines().count() > 1,
        "{}",
        run.stdout
    );
    let findings = set.root.join("f.jsonl");
    let run = check(s(&findings));
    assert_eq!(run.code, 4, "{}", run.stderr);
    let f = s(&findings);
    let run = set.run(&["compare", f, f, "--groups", "/dev/null"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let run = set.run(&[
        "render",
        a,
        "--box",
        "0,0,10,10",
        "--png",
        "/dev/null",
        "--width",
        "8",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
}

/// A findings file named by a link replaces the link, and the file the link names, which the
/// caller did not name, is left as it was.
#[cfg(unix)]
#[test]
fn an_output_named_by_a_link_replaces_the_link_and_not_its_file() {
    let set = setup();
    let real = set.root.join("real.jsonl");
    fs::write(&real, "an earlier run\n").expect("write");
    let link = set.root.join("link.jsonl");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let run = set.run(&[
        "check",
        s(&set.first),
        "--width",
        "1/0:110dbu",
        "--findings",
        s(&link),
    ]);
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert!(!fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(fs::read_to_string(&link).unwrap().contains("width"));
    assert_eq!(fs::read_to_string(&real).unwrap(), "an earlier run\n");
}

fn recorded(set: &Setup, session: &Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .env("RECTILIS_INDEX_DIR", &set.index_dir)
        .env("RECTILIS_RECORD", session)
        .output()
        .expect("run rectilis");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// The session `RECTILIS_RECORD` names is a file every recorded call writes, so it is held to the
/// rule the call's own outputs are: a session that names a file the call reads or writes is
/// refused before the call runs, and both files are left as they were.
#[test]
fn a_session_may_not_name_a_file_the_call_reads_or_writes() {
    let set = setup();
    let a = s(&set.first);
    let before = fs::read(&set.first).unwrap();
    let run = recorded(&set, &set.first, &["--json", "info", a]);
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    let report: Value = serde_json::from_str(&run.stdout).expect("json");
    assert_eq!(report["code"], "invalid_argument", "{report}");
    assert_eq!(fs::read(&set.first).unwrap(), before);

    let session = set.root.join("s.jsonl");
    let run = recorded(&set, &session, &["info", a]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let kept = fs::read(&session).unwrap();
    let run = recorded(
        &set,
        &session,
        &[
            "--json",
            "view",
            a,
            "--box",
            "0,0,10,10",
            "--out",
            s(&session),
        ],
    );
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    let report: Value = serde_json::from_str(&run.stdout).expect("json");
    assert_eq!(report["code"], "invalid_argument", "{report}");
    assert_eq!(fs::read(&session).unwrap(), kept);
}

/// An index is built over a file at its path only when that file is an index or is empty: an
/// `--index` that names a layout, or anything else, is refused and the file is left as it was.
#[test]
fn an_index_is_not_built_over_a_file_that_is_not_one() {
    let set = setup();
    let a = s(&set.first);
    let before = fs::read(&set.second).unwrap();
    for command in ["stats", "index"] {
        let run = set.run(&["--json", "--index", s(&set.second), command, a]);
        assert_eq!(run.code, 1, "{command}: {} {}", run.stdout, run.stderr);
        let report: Value = serde_json::from_str(&run.stdout).expect("json");
        assert_eq!(report["code"], "invalid_argument", "{report}");
        assert!(
            report["error"]
                .as_str()
                .is_some_and(|e| e.contains("not an index")),
            "{report}"
        );
        assert_eq!(fs::read(&set.second).unwrap(), before);
    }
    let empty = set.root.join("empty.rctidx");
    fs::write(&empty, b"").unwrap();
    let run = set.run(&["--index", s(&empty), "stats", a]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let run = set.run(&["--index", s(&empty), "index", "--force", a]);
    assert_eq!(run.code, 0, "{}", run.stderr);
}

/// Whether `dir` is on a file system that ignores letter case.
fn ignores_case(dir: &Path) -> bool {
    let probe = dir.join("case-probe");
    fs::write(&probe, b"").unwrap();
    let ignores = dir.join("CASE-PROBE").exists();
    fs::remove_file(&probe).unwrap();
    ignores
}

/// Two outputs that are not there yet, named in two letter cases, are one file where the folder
/// ignores case, and two where it does not: refused in the first case before anything is written,
/// written both in the second. An index path made from a layout's name is held the same way.
#[test]
fn two_new_outputs_in_two_letter_cases_are_one_file_where_case_is_ignored() {
    let set = setup();
    let ignores = ignores_case(&set.root);
    let (a, b) = (s(&set.first), s(&set.second));
    let out = set.root.join("n2.oas");
    let findings = set.root.join("N2.OAS");
    let list = set.root.join("vo.json");
    let add = set.root.join("VO.json");
    let runs = [
        set.run(&[
            "--json",
            "diff",
            a,
            b,
            "--out",
            s(&out),
            "--findings",
            s(&findings),
        ]),
        set.run(&[
            "--json",
            "view",
            a,
            "--box",
            "0,0,10,10",
            "--out",
            s(&list),
            "--add",
            s(&add),
        ]),
    ];
    let cache = set.root.join("cache");
    let nd = set.root.join("nd");
    fs::create_dir(&nd).unwrap();
    let p = layout(&nd, "p.gds", 100);
    let q = layout(&nd, "q.gds", 120);
    let beside = nd.join("Q.GDS.RCTIDX");
    let out_nd = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["--json", "diff", s(&p), s(&q), "--findings", s(&beside)])
        .env_remove("RECTILIS_INDEX_DIR")
        .env("RECTILIS_CACHE_DIR", &cache)
        .output()
        .expect("run rectilis");
    let third = Run {
        code: out_nd.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out_nd.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out_nd.stderr).into_owned(),
    };
    for run in runs.iter().chain([&third]) {
        if ignores {
            assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
            let report: Value = serde_json::from_str(&run.stdout).expect("json");
            assert_eq!(report["code"], "invalid_argument", "{report}");
        } else {
            assert!(
                run.code == 0 || run.code == 4,
                "{} {}",
                run.stdout,
                run.stderr
            );
        }
    }
    if ignores {
        for p in [&out, &list, &beside] {
            assert!(!p.exists(), "{}", p.display());
        }
    } else {
        for p in [&out, &findings, &list, &add, &beside] {
            assert!(p.exists(), "{}", p.display());
        }
    }
}

/// Runs `script` in `sh` with `dir` as its folder and `$R` naming rectilis, so a test can open a
/// file descriptor on a file the way a shell does.
#[cfg(unix)]
fn shell(set: &Setup, script: &str) -> Run {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(&set.root)
        .env("R", env!("CARGO_BIN_EXE_rectilis"))
        .env("RECTILIS_INDEX_DIR", &set.index_dir)
        .output()
        .expect("run sh");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// `/dev/fd/N` and `/dev/stdout` name the file the descriptor has open, whatever a look at the
/// path says of it, so an output there on the layout the call reads is refused and the layout is
/// left as it was.
#[cfg(unix)]
#[test]
fn an_output_through_a_file_descriptor_is_the_file_it_has_open() {
    let set = setup();
    let before = fs::read(&set.first).unwrap();
    for script in [
        r#""$R" --json render a.gds --box 0,0,10,10 --width 8 --png /dev/fd/3 3<>a.gds"#,
        r#""$R" --json check a.gds --width 1/0:110dbu --findings /dev/fd/3 3<>a.gds"#,
        r#""$R" --json view a.gds --box 0,0,10,10 --out /dev/fd/3 3<>a.gds"#,
        r#""$R" check a.gds --width 1/0:110dbu --findings /dev/stdout 1<>a.gds"#,
    ] {
        let run = shell(&set, script);
        assert_eq!(run.code, 1, "{script}: {} {}", run.stdout, run.stderr);
        assert_eq!(fs::read(&set.first).unwrap(), before, "{script}");
    }
}

/// `/dev/stdout` sent to a regular file by the shell is written to as it is: a view, findings and
/// a picture all land in that file.
#[cfg(unix)]
#[test]
fn an_output_to_stdout_sent_to_a_file_lands_in_the_file() {
    let set = setup();
    for (script, out, starts) in [
        (
            r#""$R" view a.gds --box 0,0,10,10 --out /dev/stdout --quiet > v.json"#,
            "v.json",
            &b"{"[..],
        ),
        (
            r#""$R" check a.gds --width 1/0:110dbu --findings /dev/stdout --quiet > f.jsonl"#,
            "f.jsonl",
            b"{",
        ),
        (
            r#""$R" render a.gds --box 0,0,10,10 --width 8 --png /dev/stdout --quiet > p.png"#,
            "p.png",
            b"\x89PNG",
        ),
    ] {
        let run = shell(&set, script);
        assert!(run.code == 0 || run.code == 4, "{script}: {}", run.stderr);
        let bytes = fs::read(set.root.join(out)).unwrap();
        assert!(bytes.starts_with(starts), "{script}: {bytes:?}");
    }
}

/// A path is checked as the system opens it, and written as it was given: a session named
/// through a link and `..` is the file in the folder the link leads to, not the layout of the
/// same name beside the link, which is left as it was.
#[cfg(unix)]
#[test]
fn a_session_through_a_link_and_up_is_written_where_the_system_puts_it() {
    let set = setup();
    fs::create_dir_all(set.root.join("d/e")).unwrap();
    std::os::unix::fs::symlink(set.root.join("d/e"), set.root.join("link")).unwrap();
    let before = fs::read(&set.first).unwrap();
    let session = set.root.join("link/../a.gds");
    let run = recorded(&set, &session, &["info", s(&set.first)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(fs::read(&set.first).unwrap(), before);
    let written = fs::read_to_string(set.root.join("d/a.gds")).unwrap();
    assert!(written.starts_with("{\"rectilis_session\""), "{written}");
}

/// The record of an index's last check is written beside the index, so a layout at that name is
/// refused as the index's own file, building or only reading, and is left as it was.
#[test]
fn a_layout_named_as_the_record_beside_its_index_is_kept() {
    let set = setup();
    let layout = set.root.join("foo.verified");
    fs::copy(&set.second, &layout).unwrap();
    let before = fs::read(&layout).unwrap();
    let index = set.root.join("foo");
    for command in ["index", "info"] {
        let run = set.run(&["--json", "--index", s(&index), command, s(&layout)]);
        assert_eq!(run.code, 1, "{command}: {} {}", run.stdout, run.stderr);
        let report: Value = serde_json::from_str(&run.stdout).expect("json");
        assert_eq!(report["code"], "invalid_argument", "{report}");
        assert_eq!(fs::read(&layout).unwrap(), before, "{command}");
    }
}

/// An output writes over a file only when the file is empty or holds what the output writes, so
/// a path that names a layout the call does not read - typed, or through a link - is refused,
/// and the layout is left as it was. The same output over its own kind is written.
#[test]
fn an_output_does_not_replace_a_file_of_another_kind() {
    let set = setup();
    let (a, b) = (s(&set.first), s(&set.second));
    let before = fs::read(&set.second).unwrap();
    let kept = |args: &[&str]| {
        let mut with_json = vec!["--json"];
        with_json.extend_from_slice(args);
        let run = set.run(&with_json);
        assert_eq!(run.code, 1, "{args:?}: {} {}", run.stdout, run.stderr);
        let report: Value = serde_json::from_str(&run.stdout).expect("json");
        assert_eq!(report["code"], "invalid_argument", "{report}");
        assert_eq!(fs::read(&set.second).unwrap(), before, "{args:?}");
    };
    kept(&["view", a, "--box", "0,0,10,10", "--out", b]);
    kept(&["view", a, "--box", "0,0,10,10", "--add", b]);
    kept(&[
        "render",
        a,
        "--box",
        "0,0,10,10",
        "--width",
        "8",
        "--png",
        b,
    ]);
    kept(&["check", a, "--width", "1/0:110dbu", "--findings", b]);
    #[cfg(unix)]
    {
        let link = set.root.join("L.json");
        std::os::unix::fs::symlink(&set.second, &link).unwrap();
        kept(&["view", a, "--box", "0,0,10,10", "--out", s(&link)]);
    }
    let lock = set.root.join(".b.gds.lock");
    assert!(!lock.exists(), "a refused --add left {}", lock.display());

    let view = set.root.join("v.json");
    for _ in 0..2 {
        let run = set.run(&["view", a, "--box", "0,0,10,10", "--out", s(&view)]);
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
    let run = set.run(&["--overwrite", "clip", a, "--box", "0,0,50,50", "--out", b]);
    assert_eq!(run.code, 0, "{}", run.stderr);
}

/// The session a call is appended to must be empty or a session: one that names a layout the
/// call does not read is refused before the call runs, and the layout is left as it was.
#[test]
fn a_session_is_appended_only_to_a_session() {
    let set = setup();
    let before = fs::read(&set.second).unwrap();
    let run = recorded(&set, &set.second, &["--json", "info", s(&set.first)]);
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    let report: Value = serde_json::from_str(&run.stdout).expect("json");
    assert_eq!(report["code"], "invalid_argument", "{report}");
    assert_eq!(fs::read(&set.second).unwrap(), before);
}

/// A pipe named as the index is refused at once rather than opened, which would wait for a
/// writer that never comes.
#[cfg(unix)]
#[test]
fn an_index_named_as_a_pipe_is_refused_without_waiting() {
    let set = setup();
    let run = shell(
        &set,
        r#"mkfifo p || exit 8; "$R" --json index a.gds --index p & pid=$!; i=0
           while kill -0 $pid 2>/dev/null && [ $i -lt 100 ]; do sleep 0.1; i=$((i+1)); done
           if kill -0 $pid 2>/dev/null; then kill $pid; echo hung; exit 9; fi; wait $pid"#,
    );
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    assert!(run.stdout.contains("invalid_argument"), "{}", run.stdout);
}

/// The session `RECTILIS_RECORD` names is held to its kind whether or not the call parses: a
/// call with an option missing, `--version` and a command that is not one are recorded like any
/// call, so with a layout as the session each is refused, the layout keeps its bytes and no lock
/// is made beside it. A session path that ends in a separator is refused the same way.
#[test]
fn a_session_is_not_added_to_a_layout_by_a_call_that_does_not_parse() {
    let set = setup();
    let a = s(&set.first);
    let before = fs::read(&set.second).unwrap();
    let slashed = PathBuf::from(format!("{}/", set.second.display()));
    for (session, args) in [
        (&set.second, &["clip", a, "--quiet"][..]),
        (&set.second, &["--version"][..]),
        (&set.second, &["bogus"][..]),
        (&slashed, &["info", a][..]),
    ] {
        let run = recorded(&set, session, args);
        assert_eq!(run.code, 1, "{args:?}: {} {}", run.stdout, run.stderr);
        assert!(run.stderr.contains("RECTILIS_RECORD"), "{}", run.stderr);
        assert_eq!(fs::read(&set.second).unwrap(), before, "{args:?}");
        assert!(!set.root.join(".b.gds.lock").exists(), "{args:?}");
    }
}

/// A session whose first call was cut off as it was written is still a session: the next call is
/// added after the cut line, which is the only one lost.
#[test]
fn a_session_whose_first_line_was_cut_is_added_to() {
    let set = setup();
    let session = set.root.join("s.jsonl");
    let run = recorded(&set, &session, &["--json", "info", s(&set.first)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let whole = fs::read(&session).unwrap();
    fs::write(&session, &whole[..100]).unwrap();
    let run = recorded(&set, &session, &["--json", "info", s(&set.first)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(!run.stderr.contains("not recorded"), "{}", run.stderr);
    let text = fs::read_to_string(&session).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[1].starts_with("{\"rectilis_session\""), "{text}");
}

/// Whether a path is written in place is asked of what it opens, never of how it is spelt: a
/// path that starts `/dev/..`, and on Linux one through `/proc/self/cwd`, names the layout in the
/// working folder, and a picture, findings or a view there is refused as over any layout.
#[cfg(unix)]
#[test]
fn a_path_spelt_through_dev_is_held_to_the_kind_of_the_file_there() {
    let set = setup();
    let a = s(&set.first);
    let before = fs::read(&set.second).unwrap();
    let mut spellings = vec![format!("/dev/..{}", set.second.display())];
    if cfg!(target_os = "linux") {
        spellings.push("/proc/self/cwd/b.gds".to_owned());
    }
    for b in &spellings {
        for args in [
            &[
                "render",
                a,
                "--box",
                "0,0,10,10",
                "--width",
                "8",
                "--png",
                b,
            ][..],
            &["check", a, "--width", "1/0:110dbu", "--findings", b][..],
            &["view", a, "--box", "0,0,10,10", "--out", b][..],
        ] {
            let mut with_json = vec!["--json"];
            with_json.extend_from_slice(args);
            let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
                .args(&with_json)
                .current_dir(&set.root)
                .env("RECTILIS_INDEX_DIR", &set.index_dir)
                .output()
                .expect("run rectilis");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {stdout}");
            assert!(stdout.contains("is a layout"), "{args:?}: {stdout}");
            assert_eq!(fs::read(&set.second).unwrap(), before, "{args:?}");
        }
    }
}

/// The kind of the file at an output's path is asked again at the rename, after the work: a
/// layout put at the path while the call waits on its input, a pipe that is fed only once the
/// call has asked what it is, is kept, whether the output is groups or a layout, and the
/// temporary file is removed.
#[cfg(unix)]
#[test]
fn a_file_put_at_an_output_while_the_call_works_is_kept() {
    let set = setup();
    let run = set.run(&[
        "check",
        s(&set.first),
        "--width",
        "1/0:110dbu",
        "--findings",
        s(&set.root.join("f.jsonl")),
    ]);
    assert!(run.code == 0 || run.code == 4, "{}", run.stderr);
    for (call, feed) in [
        (r#""$R" compare m f.jsonl --groups o.out"#, "cat f.jsonl"),
        (
            r#""$R" clip a.gds --box 0,0,50,50 --out o.gds --layers M1 --layer-map m"#,
            "echo 'M1 1/0'",
        ),
    ] {
        let out = if call.contains("o.gds") {
            "o.gds"
        } else {
            "o.out"
        };
        let script = format!(
            r#"rm -f m; mkfifo m || exit 8; {call} --json > run.json & pid=$!
               {{ sleep 1; cp b.gds {out}; {feed}; }} > m 2>/dev/null < /dev/null & w=$!
               wait $pid; code=$?; kill $w 2>/dev/null; exit $code"#
        );
        let run = shell(&set, &script);
        let report = fs::read_to_string(set.root.join("run.json")).unwrap();
        assert_eq!(run.code, 1, "{call}: {report} {}", run.stderr);
        assert!(report.contains("invalid_argument"), "{call}: {report}");
        assert_eq!(
            fs::read(set.root.join(out)).unwrap(),
            fs::read(&set.second).unwrap(),
            "{call}"
        );
        let left: Vec<_> = fs::read_dir(&set.root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".rectilis-"))
            .collect();
        assert!(left.is_empty(), "{call}: {left:?}");
    }
}

/// A layout output replaces a layout already at its path only when the call says so with
/// `--overwrite`; without it the call is refused naming the file and the option, and the layout
/// keeps its bytes. An empty file is written over either way.
#[test]
fn a_layout_output_replaces_a_layout_only_with_overwrite() {
    let set = setup();
    let (a, b) = (s(&set.first), s(&set.second));
    let before = fs::read(&set.second).unwrap();
    let clip = |extra: &[&str], out: &str| {
        let mut args = vec!["--json"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["clip", a, "--box", "0,0,50,50", "--out", out]);
        set.run(&args)
    };
    let run = clip(&[], b);
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    let report: Value = serde_json::from_str(&run.stdout).expect("json");
    assert_eq!(report["code"], "invalid_argument", "{report}");
    let says = report["error"].as_str().unwrap();
    assert!(says.contains("--overwrite") && says.contains(b), "{says}");
    assert_eq!(fs::read(&set.second).unwrap(), before);
    let empty = set.root.join("e.gds");
    fs::write(&empty, b"").unwrap();
    assert_eq!(clip(&[], s(&empty)).code, 0);
    assert_eq!(clip(&[], s(&empty)).code, 1);
    let run = clip(&["--overwrite"], b);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_ne!(fs::read(&set.second).unwrap(), before);
}

/// Two outputs that are not there yet, named in two Unicode forms of one name, are one file where
/// the folder takes them for one, as a Mac's does, and two where it does not.
#[test]
fn two_new_outputs_in_two_unicode_forms_are_one_file_where_the_folder_says_so() {
    let set = setup();
    let (composed, decomposed) = ("caf\u{e9}.gds", "cafe\u{301}.gds");
    let probe = set.root.join(composed);
    fs::write(&probe, b"").unwrap();
    let one = set.root.join(decomposed).exists();
    fs::remove_file(&probe).unwrap();
    let run = set.run(&[
        "--json",
        "diff",
        s(&set.first),
        s(&set.second),
        "--out",
        s(&set.root.join(composed)),
        "--out-inner",
        s(&set.root.join(decomposed)),
        "--octilinear",
    ]);
    if one {
        assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
        assert!(run.stdout.contains("would overwrite"), "{}", run.stdout);
        assert!(!set.root.join(composed).exists());
    } else {
        assert!(run.code == 0 || run.code == 4, "{}", run.stderr);
    }
}

/// A path no file can be written at is refused as `invalid_argument` naming the option that gave
/// it, before any work and with nothing left behind: an output ending in a separator, a list
/// added to at one, and an index folder that is a file.
#[test]
fn a_path_that_cannot_be_a_file_is_refused_by_the_option_that_gave_it() {
    let set = setup();
    let (a, b) = (s(&set.first), s(&set.second));
    let slashed = format!("{b}/");
    let before = fs::read(&set.second).unwrap();
    for (args, option) in [
        (
            &["clip", a, "--box", "0,0,50,50", "--out", &slashed][..],
            "--out",
        ),
        (
            &["render", a, "--box", "0,0,10,10", "--png", &slashed][..],
            "--png",
        ),
        (
            &[
                "view",
                a,
                "--box",
                "0,0,10,10",
                "--add",
                &slashed,
                "--name",
                "x",
            ][..],
            "--add",
        ),
        (&["--index-dir", b, "stats", a][..], "--index-dir"),
    ] {
        let mut with_json = vec!["--json"];
        with_json.extend_from_slice(args);
        let run = set.run(&with_json);
        assert_eq!(run.code, 1, "{args:?}: {} {}", run.stdout, run.stderr);
        let report: Value = serde_json::from_str(&run.stdout).expect("json");
        assert_eq!(report["code"], "invalid_argument", "{report}");
        let says = report["error"].as_str().unwrap();
        assert!(
            says.starts_with(option) && says.contains(b),
            "{args:?}: {says}"
        );
        assert_eq!(fs::read(&set.second).unwrap(), before, "{args:?}");
        assert!(!set.root.join(".b.gds.lock").exists(), "{args:?}");
    }
}

/// Findings that an editor saved with a byte-order mark or a blank line first are still findings,
/// and the next check writes over them.
#[test]
fn findings_with_a_mark_or_a_blank_line_first_are_written_over() {
    let set = setup();
    let findings = set.root.join("f.jsonl");
    let check = || {
        set.run(&[
            "check",
            s(&set.first),
            "--width",
            "1/0:110dbu",
            "--findings",
            s(&findings),
        ])
    };
    let run = check();
    assert!(run.code == 0 || run.code == 4, "{}", run.stderr);
    let written = fs::read(&findings).unwrap();
    for first in [&b"\xef\xbb\xbf"[..], b"\n"] {
        fs::write(&findings, [first, &written].concat()).unwrap();
        let run = check();
        assert!(run.code == 0 || run.code == 4, "{first:?}: {}", run.stderr);
        assert_eq!(fs::read(&findings).unwrap(), written);
    }
}
