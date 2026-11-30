// SPDX-License-Identifier: MIT OR Apache-2.0
//! Runs the `rectilis` binary on fixtures written into a temporary directory.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::{cases, library_bytes, oasis_bytes, oasis_cases};
use serde_json::{Value, json};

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
    rectilis_with(args, |_| {})
}

fn rectilis_with(args: &[&str], setup: impl FnOnce(&mut Command)) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rectilis"));
    command.args(args);
    setup(&mut command);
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

fn write_gds(dir: &Path, case: &str) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == case)
        .unwrap_or_else(|| panic!("no case {case}"));
    let path = dir.join(format!("{}.gds", case.name));
    fs::write(&path, library_bytes(&case.library).expect("serialise")).expect("write");
    path
}

fn oasis_case_bytes(case: &str) -> Vec<u8> {
    let case = oasis_cases()
        .into_iter()
        .find(|c| c.name == case)
        .unwrap_or_else(|| panic!("no oasis case {case}"));
    oasis_bytes(&case).expect("serialise")
}

fn layer(layers: &Value, layer: u64, datatype: u64) -> &Value {
    layers
        .as_array()
        .expect("layers array")
        .iter()
        .find(|l| l["layer"] == layer && l["datatype"] == datatype && l["text"] == false)
        .unwrap_or_else(|| panic!("no layer {layer}/{datatype} in {layers}"))
}

#[test]
fn index_builds_then_reuses() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let first = rectilis(&["--json", "index", s(&gds)]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    let v = first.json();
    assert_eq!(v["built"], true);
    assert!(v["elapsed_ms"].is_u64());
    if cfg!(unix) {
        assert!(v["peak_rss_bytes"].is_u64(), "{v}");
    }
    let second = rectilis(&["--json", "index", s(&gds)]);
    assert_eq!(second.code, 0, "{}", second.stderr);
    let v = second.json();
    assert_eq!(v["built"], false);
    assert_eq!(v["reason"], "Fresh");
    // The text form is one line per field.
    let text = rectilis(&["index", s(&gds)]);
    assert_eq!(text.code, 0);
    assert!(text.stdout.contains("built: false"), "{}", text.stdout);
    assert!(text.stdout.contains("cells: 2"), "{}", text.stdout);
}

#[test]
fn info_without_index_reports_features() {
    let dir = tempfile::tempdir().unwrap();
    let oas = dir.path().join("strict.oas");
    fs::write(&oas, oasis_case_bytes("strict_cblock")).unwrap();
    let before = fs::read_dir(dir.path()).unwrap().count();
    let run = rectilis(&["--json", "info", s(&oas)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["format"], "oasis");
    assert_eq!(v["strict"], true);
    assert_eq!(v["gzip"], false);
    assert!(v["index"].is_null(), "{v}");
    assert!(v["bytes"].as_u64().unwrap() > 0);
    assert!(v["meters_per_dbu"].as_f64().unwrap() > 0.0);
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        before,
        "info must not create files"
    );

    assert_eq!(rectilis(&["index", s(&oas)]).code, 0);
    let v = rectilis(&["--json", "info", s(&oas)]).json();
    assert_eq!(v["index"]["fresh"], true, "{v}");
    assert!(v["index"]["cblock"].is_boolean(), "{v}");
    assert!(v["index"]["cells"].as_u64().unwrap() >= 1);

    let gds = write_gds(dir.path(), "aref_grid");
    let v = rectilis(&["--json", "info", s(&gds)]).json();
    assert_eq!(v["format"], "gdsii");
    assert_eq!(v["library_name"], "AREF_GRID");
    assert!(v["index"].is_null());
}

#[test]
fn info_on_gzip_warns() {
    let dir = tempfile::tempdir().unwrap();
    let gz = dir.path().join("zipped.oas.gz");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&oasis_case_bytes("names_inline")).unwrap();
    fs::write(&gz, enc.finish().unwrap()).unwrap();
    let run = rectilis(&["--json", "info", s(&gz)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let message = "gzip-wrapped: no random access; indexing inflates the whole file";
    assert!(run.stderr.contains(message), "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["gzip"], true);
    assert_eq!(v["warnings"][0], message);
    let quiet = rectilis(&["--quiet", "--json", "info", s(&gz)]);
    assert!(quiet.stderr.is_empty(), "{}", quiet.stderr);
}

#[test]
fn gzip_gds_opens_as_the_stream_it_wraps() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let gz = dir.path().join("zipped.gds.gz");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&fs::read(&gds).unwrap()).unwrap();
    fs::write(&gz, enc.finish().unwrap()).unwrap();

    let run = rectilis(&["--json", "info", s(&gz)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    let plain = rectilis(&["--json", "info", s(&gds)]).json();
    assert_eq!(v["format"], "gdsii");
    assert_eq!(v["gzip"], true);
    assert_eq!(v["library_name"], plain["library_name"]);
    assert_eq!(v["meters_per_dbu"], plain["meters_per_dbu"]);
    assert_eq!(
        v["warnings"][0],
        "gzip-wrapped: no random access; indexing inflates the whole file"
    );

    let mut zipped = rectilis(&["--json", "stats", s(&gz)]).json();
    let mut unzipped = rectilis(&["--json", "stats", s(&gds)]).json();
    for v in [&mut zipped, &mut unzipped] {
        v.as_object_mut().unwrap().remove("path");
    }
    assert_eq!(zipped, unzipped);
}

#[test]
fn stats_layers_match_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let run = rectilis(&["--json", "stats", s(&gds)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["file"]["cells"], 2);
    assert_eq!(v["file"]["instances"], 5);
    let top = &v["tops"][0];
    assert_eq!(top["name"], "TOP");
    assert_eq!(top["hierarchy_depth"], 1);
    assert_eq!(layer(&top["layers"], 1, 0)["expanded"], 48);

    let gds = write_gds(dir.path(), "deep_hierarchy");
    let v = rectilis(&["--json", "stats", s(&gds)]).json();
    assert_eq!(v["file"]["cells"], 40);
    assert_eq!(v["file"]["instances"], 39);
    let top = &v["tops"][0];
    assert_eq!(top["name"], "L00");
    assert_eq!(top["hierarchy_depth"], 39);
    let layers = top["layers"].as_array().unwrap();
    assert_eq!(layers.len(), 40);
    assert!(layers.iter().all(|l| l["expanded"] == 1), "{layers:?}");
}

#[test]
fn stats_json_lists_layer_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut case = oasis_cases()
        .into_iter()
        .find(|c| c.name == "rect_square_and_plain")
        .expect("an oasis case");
    case.library.layer_names = vec![
        rectilis_oasis::LayerName {
            name: "M1".into(),
            text: false,
            layers: (1, 1),
            types: (0, u64::MAX),
        },
        rectilis_oasis::LayerName {
            name: "LBL".into(),
            text: true,
            layers: (5, 9),
            types: (0, 3),
        },
    ];
    let path = dir.path().join("named.oas");
    fs::write(&path, oasis_bytes(&case).expect("serialise")).unwrap();
    let run = rectilis(&["--json", "stats", s(&path)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let names = &run.json()["file"]["layer_names"];
    assert_eq!(names.as_array().map(Vec::len), Some(2), "{names}");
    assert_eq!(names[0]["name"], "M1");
    assert_eq!(names[0]["text"], false);
    assert_eq!(names[0]["layers"], serde_json::json!([1, 1]));
    assert_eq!(names[0]["datatypes"], serde_json::json!([0, u64::MAX]));
    assert_eq!(names[1]["name"], "LBL");
    assert_eq!(names[1]["text"], true);

    // GDSII has none.
    let gds = write_gds(dir.path(), "aref_grid");
    let v = rectilis(&["--json", "stats", s(&gds)]).json();
    assert_eq!(v["file"]["layer_names"], serde_json::json!([]));
}

#[test]
fn stats_top_selection() {
    let dir = tempfile::tempdir().unwrap();
    let mut case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let mut other = case.library.structures[0].clone();
    other.name = "OTHER".to_string();
    case.library.structures.push(other);
    let gds = dir.path().join("two_tops.gds");
    fs::write(&gds, library_bytes(&case.library).unwrap()).unwrap();

    let v = rectilis(&["--json", "stats", s(&gds)]).json();
    assert_eq!(v["tops"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(v["file"]["tops"].as_array().unwrap().len(), 2);

    let v = rectilis(&["--json", "stats", s(&gds), "--top", "TOP"]).json();
    let tops = v["tops"].as_array().unwrap();
    assert_eq!(tops.len(), 1);
    assert_eq!(tops[0]["name"], "TOP");
    assert_eq!(v["file"]["tops"].as_array().unwrap().len(), 2);
}

#[test]
fn unknown_top_is_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let run = rectilis(&["stats", s(&gds), "--top", "NOPE"]);
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("error: unknown cell"), "{}", run.stderr);
    assert!(run.stderr.contains("NOPE"), "{}", run.stderr);
    let run = rectilis(&["--json", "stats", s(&gds), "--top", "NOPE"]);
    assert_eq!(run.code, 1);
    assert!(run.json()["error"].as_str().unwrap().contains("NOPE"));
}

/// Under `--json` a failure says which it is by a code, and repeats the exit code beside it, so
/// a caller that has only the object can sort it as the shell does. The message stays where it
/// was. A failure that is not a limit carries no `limit`.
#[test]
fn a_failure_carries_its_code_and_its_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let bad = dir.path().join("bad.gds");
    fs::write(&bad, b"this is not a layout file at all").unwrap();
    let missing = dir.path().join("missing.gds");
    let cases: [(&[&str], &str, i32); 4] = [
        (
            &["--json", "stats", s(&gds), "--top", "NOPE"],
            "unknown_cell",
            1,
        ),
        (&["--json", "index", s(&bad)], "unsupported", 2),
        (&["--json", "index", s(&missing)], "io", 3),
        (&["--json", "index"], "invalid_argument", 1),
    ];
    for (args, code, exit) in cases {
        let run = rectilis(args);
        let json = run.json();
        assert_eq!(run.code, exit, "{args:?}: {}", run.stdout);
        assert_eq!(json["code"], code, "{args:?}: {json}");
        assert_eq!(json["exit_code"], exit, "{args:?}: {json}");
        assert!(json["error"].is_string(), "{args:?}: {json}");
        assert!(json.get("limit").is_none(), "{args:?}: {json}");
    }
}

/// A command line that does not parse says what is wrong in its JSON message, not only the line
/// that introduces it: a caller reading `error` learns which argument is missing or unknown.
#[test]
fn a_parse_failure_names_what_is_wrong() {
    let run = rectilis(&["--json", "index"]);
    let message = run.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains("<FILE>"), "{message}");
    assert!(!message.contains("Usage:"), "{message}");
    let run = rectilis(&["--json", "index", "--no-such-option"]);
    let message = run.json()["error"].as_str().unwrap().to_string();
    assert!(message.contains("--no-such-option"), "{message}");
}

/// A limit only the command line has, the least memory budget it takes and the size of an image,
/// is data as well as prose: the value the limit had, what the request needed and, where raising
/// the budget is the remedy, the budget to pass.
#[test]
fn a_limit_of_the_command_line_is_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let png = dir.path().join("out.png");
    let mib = 1u64 << 20;
    let cases: [(&[&str], &str, Value); 3] = [
        (
            &["--json", "--memory-budget", "1000", "index", s(&gds)],
            "memory_budget_too_small",
            json!({"name": "memory_budget", "limit": 1000, "need": 64 * mib,
                   "need_at_least": false, "suggested": 64 * mib}),
        ),
        (
            &[
                "--json",
                "render",
                s(&gds),
                "--box",
                "0,0,100,100",
                "--png",
                s(&png),
                "--width",
                "40000",
            ],
            "invalid_argument",
            json!({"name": "image_side", "limit": 32_768, "need": 40_000, "need_at_least": false}),
        ),
        (
            &[
                "--json",
                "--memory-budget",
                "67108864",
                "render",
                s(&gds),
                "--box",
                "0,0,100,100",
                "--png",
                s(&png),
                "--width",
                "4096",
                "--height",
                "4096",
            ],
            "memory_budget_too_small",
            json!({"name": "image_bytes", "limit": 64 * mib, "need": 4096 * 4096 * 8,
                   "need_at_least": false}),
        ),
    ];
    for (args, code, limit) in cases {
        let run = rectilis(args);
        let json = run.json();
        assert_eq!(run.code, 1, "{args:?}: {json}");
        assert_eq!(json["code"], code, "{args:?}: {json}");
        assert_eq!(json["limit"], limit, "{args:?}: {json}");
    }
    assert!(!png.exists());
}

#[test]
fn bad_file_is_exit_2_with_json_error() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.gds");
    fs::write(&bad, b"this is not a layout file at all").unwrap();
    let run = rectilis(&["--json", "index", s(&bad)]);
    assert_eq!(run.code, 2, "{}", run.stderr);
    assert!(run.json()["error"].is_string(), "{}", run.stdout);
    let run = rectilis(&["info", s(&bad)]);
    assert_eq!(run.code, 2);
    assert!(run.stderr.starts_with("error: "), "{}", run.stderr);

    let missing = dir.path().join("missing.gds");
    assert_eq!(rectilis(&["index", s(&missing)]).code, 3);
}

#[test]
fn usage_error_is_json_under_json_flag() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let out = dir.path().join("out.gds");
    let (gds, out) = (s(&gds), s(&out));
    // A usage error is one JSON object on stdout under --json.
    let run = rectilis(&[
        "--json", "clip", gds, "--top", "NOPE", "--box", "0,0,5,5", "-o", out,
    ]);
    assert_eq!(run.code, 1);
    assert!(run.json()["error"].as_str().unwrap().contains("NOPE"));
}

#[test]
fn usage_errors_are_exit_1() {
    assert_eq!(rectilis(&[]).code, 1);
    assert_eq!(
        rectilis(&["clip", "x.gds", "--box", "0,0,0,5", "-o", "y"]).code,
        1
    );
    assert_eq!(rectilis(&["--help"]).code, 0);
}

#[test]
fn info_reports_why_an_index_is_not_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    assert_eq!(rectilis(&["index", s(&gds)]).code, 0);
    let fresh = rectilis(&["--json", "info", s(&gds)]).json();
    assert_eq!(fresh["index"]["fresh"], true);
    assert!(fresh["index"]["reason"].is_null());
    assert!(fresh["index"]["ghost_count"].is_u64(), "{fresh}");
    // Same name, different content.
    let other = cases().into_iter().find(|c| c.name == "deep_hierarchy");
    fs::write(&gds, library_bytes(&other.unwrap().library).unwrap()).unwrap();
    let run = rectilis(&["--json", "info", s(&gds)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v = run.json();
    assert_eq!(v["index"]["fresh"], false, "{v}");
    assert!(
        v["index"]["reason"].as_str().unwrap().contains("Stale"),
        "{v}"
    );
    assert!(v["index"]["cells"].is_null());
}

#[test]
fn info_text_form_for_gdsii() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let run = rectilis(&["info", s(&gds)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    for line in [
        "format: gdsii",
        "library_name: AREF_GRID",
        "index: -",
        "strict: -",
    ] {
        assert!(
            run.stdout.lines().any(|l| l == line),
            "{line}: {}",
            run.stdout
        );
    }
}

#[test]
fn stats_names_ghost_count() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let v = rectilis(&["--json", "stats", s(&gds)]).json();
    assert_eq!(v["file"]["ghost_count"], 0, "{v}");
    assert!(v["file"].get("ghost_cells").is_none());
}

#[test]
fn clap_errors_are_json_with_json_flag() {
    let run = rectilis(&["--json", "index"]);
    assert_eq!(run.code, 1);
    assert!(run.json()["error"].is_string(), "{}", run.stdout);
    let run = rectilis(&["index", "--json", "--bogus", "x"]);
    assert_eq!(run.code, 1);
    assert!(run.json()["error"].is_string(), "{}", run.stdout);
}

#[test]
fn io_errors_name_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.gds");
    for cmd in ["info", "index", "stats"] {
        let run = rectilis(&[cmd, s(&missing)]);
        assert_eq!(run.code, 3, "{cmd}");
        assert!(run.stderr.contains("missing.gds"), "{cmd}: {}", run.stderr);
    }
}

#[test]
fn unreadable_source_leaves_no_lock_file() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.gds");
    assert_eq!(rectilis(&["index", s(&missing)]).code, 3);
    let sub = dir.path().join("sub.gds");
    fs::create_dir(&sub).unwrap();
    assert_eq!(rectilis(&["index", s(&sub)]).code, 3);
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn tiny_memory_budget_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let run = rectilis(&["--memory-budget", "1000", "index", s(&gds)]);
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("memory budget"), "{}", run.stderr);
    assert_eq!(
        rectilis(&["--memory-budget", "67108864", "index", s(&gds)]).code,
        0
    );
}

#[test]
fn background_accepts_both_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    for ok in ["000000", "#000000", "FFaa00"] {
        let run = rectilis(&["render", s(&gds), "--background", ok]);
        assert!(run.stderr.contains("render needs"), "{ok}: {}", run.stderr);
    }
    for bad in ["12", "#gggggg", "0000000"] {
        let run = rectilis(&["render", s(&gds), "--background", bad]);
        assert_eq!(run.code, 1);
        assert!(
            !run.stderr.contains("render needs"),
            "{bad}: {}",
            run.stderr
        );
    }
}

#[test]
fn info_without_any_cache_directory_means_no_index() {
    let dir = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    let run = rectilis_with(&["--json", "info", s(&gds)], |c| {
        for k in [
            "HOME",
            "XDG_CACHE_HOME",
            "RECTILIS_CACHE_DIR",
            "LOCALAPPDATA",
        ] {
            c.env_remove(k);
        }
    });
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.json()["index"].is_null());
}

#[cfg(unix)]
#[test]
fn info_prefers_a_fresh_cache_index_over_a_stale_sidecar() {
    use std::os::unix::fs::PermissionsExt;
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let gds = write_gds(dir.path(), "aref_grid");
    fs::write(dir.path().join("aref_grid.gds.rctidx"), b"stale junk").unwrap();
    let _restore = Restore(dir.path().to_owned());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    // Root (as in the Linux container gate) writes through the mode, so the sidecar place stays
    // writable and this case cannot be set up.
    let probe = dir.path().join("probe");
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        // libtest shows this only with --nocapture, like the repo's other skip-and-return tests.
        eprintln!("skipped: a read-only directory is still writable here (running as root)");
        return;
    }
    let env = |c: &mut Command| {
        c.env("RECTILIS_CACHE_DIR", cache.path());
    };
    let built = rectilis_with(&["--json", "index", s(&gds)], env);
    assert_eq!(built.code, 0, "{}", built.stderr);
    let v = rectilis_with(&["--json", "info", s(&gds)], env).json();
    assert_eq!(v["index"]["fresh"], true, "{v}");
    assert!(
        v["index"]["path"]
            .as_str()
            .unwrap()
            .starts_with(s(cache.path())),
        "{v}"
    );
}
