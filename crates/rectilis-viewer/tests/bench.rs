// SPDX-License-Identifier: MIT OR Apache-2.0
//! The benchmark mode (Task 21): the script format, and a headless run of the real binary on a
//! small file. The benchmark itself (`bench/view.sh`) runs on the large files and is not a test.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_viewer::bench::{Script, Step};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

// ---------------------------------------------------------------------------------------
// The script.
// ---------------------------------------------------------------------------------------

#[test]
fn bench_script_parses() {
    let text = fs::read_to_string(workspace_root().join("bench/view-sweep.json")).unwrap();
    let script = Script::parse(&text).unwrap();
    let steps = script.expanded();

    // 1. Fit, then settle.
    assert!(matches!(steps[0], Step::Fit { .. }), "{:?}", steps[0]);
    assert!(matches!(steps[1], Step::Settle { .. }), "{:?}", steps[1]);

    // 2. Fourteen zooms in, each x2 over ten frames and then a settle.
    let zooms_in: Vec<_> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Zoom { factor, frames, .. } if *factor > 1.0 => Some((*factor, *frames)),
            _ => None,
        })
        .collect();
    assert_eq!(zooms_in, vec![(2.0, 10); 14]);
    for (i, s) in steps.iter().enumerate() {
        if matches!(s, Step::Zoom { .. } | Step::Pan { .. }) {
            assert!(
                matches!(steps.get(i + 1), Some(Step::Settle { .. })),
                "every move is followed by a settle (step {i})"
            );
        }
    }

    // 3. Eight half-screen pans.
    let pans: Vec<_> = steps
        .iter()
        .filter_map(|s| match s {
            Step::Pan { x, y, .. } => Some((*x, *y)),
            _ => None,
        })
        .collect();
    assert_eq!(pans.len(), 8);
    for (x, y) in &pans {
        assert_eq!(x.abs().max(y.abs()), 0.5, "a half-screen pan: {x}, {y}");
        assert_eq!(x.abs().min(y.abs()), 0.0, "along one axis: {x}, {y}");
    }

    // 4. Zoom back out: the zooms multiply to 1, and the last move is a zoom out.
    let product: f64 = steps
        .iter()
        .filter_map(|s| match s {
            Step::Zoom { factor, .. } => Some(*factor),
            _ => None,
        })
        .product();
    assert!((product - 1.0).abs() < 1e-9, "zooms multiply to {product}");
    let last_move = steps
        .iter()
        .rev()
        .find(|s| matches!(s, Step::Zoom { .. } | Step::Pan { .. }))
        .unwrap();
    assert!(matches!(last_move, Step::Zoom { factor, .. } if *factor < 1.0));
    assert!(matches!(steps.last(), Some(Step::Settle { .. })));

    // Every step kind of the format parses, nested repeats expand, and errors are refused.
    let all = Script::parse(
        r#"{"steps": [
            {"wait_ready": {"timeout_s": 5}},
            {"fit": {}},
            {"window": {"rect": [0, 0, 100, 50]}},
            {"window": {"fraction": [0.25, 0.25, 0.75, 0.75]}},
            {"repeat": {"times": 2, "steps": [{"pan": {"x": -0.5, "y": 0, "frames": 3}}, {"settle": {"timeout_s": 2}}]}},
            {"zoom": {"factor": 2, "frames": 1, "about": "content"}},
            {"wait": {"seconds": 0.5}},
            {"snap": {}},
            {"close": {"phase": "tiles"}}
        ]}"#,
    )
    .unwrap();
    assert_eq!(all.expanded().len(), 12);
    assert!(matches!(all.expanded()[11], Step::Close { .. }));
    for bad in [
        r#"{"steps": [{"spin": {}}]}"#,
        r#"{"steps": [{"zoom": {"factor": 0, "frames": 10}}]}"#,
        r#"{"steps": [{"zoom": {"factor": 2, "frames": 0}}]}"#,
        r#"{"steps": [{"zoom": {"factor": 2, "frames": 1, "about": "elsewhere"}}]}"#,
        r#"{"steps": [{"pan": {"x": "NaN", "y": 0, "frames": 1}}]}"#,
        r#"{"steps": [{"window": {"rect": [10, 0, 0, 5]}}]}"#,
        r#"{"steps": [{"window": {}}]}"#,
        r#"{"steps": [{"close": {"phase": "lunch"}}]}"#,
        r#"{"steps": [{"close": {}}, {"fit": {}}]}"#,
        r#"{"steps": [{"settle": {"timeout_s": -1}}]}"#,
        r#"{"steps": [{"repeat": {"times": 0, "steps": [{"fit": {}}]}}]}"#,
        r#"{"steps": [{"fit": {"extra": 1}}]}"#,
        r#"{"steps": []}"#,
    ] {
        assert!(Script::parse(bad).is_err(), "accepted {bad}");
    }
}

// ---------------------------------------------------------------------------------------
// A run of the binary.
// ---------------------------------------------------------------------------------------

/// The exit status of `rectilis-view --bench` when there is no GPU adapter.
const NO_ADAPTER: i32 = 3;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// A strict OASIS file of hierarchical copies of a small design.
fn small_file(dir: &Path) -> PathBuf {
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("a fixture case");
    let seed = dir.join("seed.gds");
    fs::write(&seed, library_bytes(&case.library).unwrap()).unwrap();
    let out = dir.join("small.oas");
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: 1 << 20,
            mode: LargeMode::Hierarchical,
            seed: 21,
            fill: false,
        },
    )
    .unwrap();
    out
}

fn number(v: &serde_json::Value, key: &str) -> f64 {
    v[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{key} is not a number in {v}"))
}

#[test]
fn bench_runs_on_small_fixture() {
    let dir = scratch();
    let file = small_file(dir.path());
    let script = dir.path().join("script.json");
    fs::write(
        &script,
        r#"{"steps": [
            {"fit": {}},
            {"wait_ready": {}},
            {"settle": {}},
            {"repeat": {"times": 3, "steps": [{"zoom": {"factor": 2, "frames": 4}}, {"settle": {}}]}},
            {"pan": {"x": 0.5, "y": 0, "frames": 3}},
            {"settle": {}},
            {"snap": {}},
            {"zoom": {"factor": 0.125, "frames": 6}},
            {"settle": {}}
        ]}"#,
    )
    .unwrap();
    let json = dir.path().join("out.json");
    let budget: u64 = 1 << 30;
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(&json)
        .args(["--size", "640x480", "--threads", "2"])
        .args(["--memory-budget", &budget.to_string()])
        // Cold: the index goes to the scratch directory and is built during the run.
        .arg("--index")
        .arg(dir.path().join("small.rctidx"))
        .arg(&file)
        .env("RECTILIS_COUNT_HEAP", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(NO_ADAPTER) {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found: {stderr}"
        );
        eprintln!("skipped: no wgpu adapter");
        return;
    }
    assert!(out.status.success(), "{:?}: {stderr}", out.status);
    let r: serde_json::Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();

    assert_eq!(r["mode"], "headless");
    assert_eq!(r["ok"], true, "{r}");
    // The timeline, in milliseconds from the open.
    for key in [
        "open_ms",
        "tops_outlined_ms",
        "tops_decoded_ms",
        "first_complete_ms",
        "ready_ms",
        "close_ms",
    ] {
        assert!(number(&r, key) >= 0.0, "{key}");
    }
    assert!(number(&r, "open_ms") <= number(&r, "first_complete_ms"));
    assert!(number(&r, "ready_ms") <= number(&r, "first_complete_ms"));
    assert!(number(&r, "tops_outlined_ms") <= number(&r, "first_complete_ms"));
    assert!(number(&r, "tops_outlined_ms") <= number(&r, "tops_outlined_complete_ms"));
    assert!(number(&r, "tops_at_outline") >= 1.0);
    assert_eq!(
        r["frame_ms_warmup"]["count"], 3,
        "the first frames are counted apart"
    );
    assert!(number(&r, "tops_decoded_ms") <= number(&r, "first_complete_ms"));
    assert_eq!(r["built"], true, "a cold open builds the index");

    // Frames and settles.
    let frames = &r["frame_ms"];
    for key in ["p50", "p95", "p99", "max"] {
        assert!(number(frames, key) > 0.0, "frame_ms.{key}");
    }
    assert!(number(frames, "p50") <= number(frames, "max"));
    let settles = r["settles"].as_array().unwrap();
    assert_eq!(settles.len(), 6, "{settles:?}");
    assert!(
        settles.iter().all(|s| s["timed_out"] == false),
        "{settles:?}"
    );
    assert!(
        settles
            .iter()
            .all(|s| s["idle_timed_out"] == false && number(s, "idle_ms") >= number(s, "ms")),
        "the view is complete no later than the scheduler is idle: {settles:?}"
    );
    let settle = &r["settle_ms"];
    for key in ["p50", "p95", "max"] {
        assert!(number(settle, key) >= 0.0, "settle_ms.{key}");
    }
    assert!(
        settles
            .windows(2)
            .filter(|w| w[1]["label"] == "zoom_in")
            .all(|w| w[1]["level"].as_i64() < w[0]["level"].as_i64()),
        "zooming in goes to finer levels: {settles:?}"
    );

    // What was drawn, and that it was drawn: a readback of the settled view is not blank.
    assert!(number(&r, "tiles") > 0.0);
    assert_eq!(number(&r, "failed"), 0.0);
    assert_eq!(number(&r, "scene_failed"), 0.0);
    assert_eq!(r["renderer_errors"].as_array().unwrap().len(), 0, "{r}");
    assert!(number(&r, "callback_frames") >= number(frames, "count"));
    let nonblank = r["nonblank_px"].as_array().unwrap();
    assert!(!nonblank.is_empty());
    assert!(
        nonblank.iter().all(|n| n.as_u64() > Some(0)),
        "{nonblank:?}"
    );

    // The snap, answered.
    let snaps = r["snaps"].as_array().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0]["answered"], true, "{snaps:?}");

    // The threads.
    let threads = &r["threads"];
    assert_eq!(number(threads, "build"), 2.0);
    assert_eq!(number(threads, "prepass"), 2.0);
    assert!(number(threads, "scheduler") >= 1.0);

    // The live heap, counted only with the feature.
    if cfg!(feature = "count-heap") {
        let peak = number(&r, "peak_live_heap");
        assert!(peak > 0.0 && peak <= budget as f64, "peak_live_heap {peak}");
    } else {
        assert!(r["peak_live_heap"].is_null(), "{r}");
    }
}

/// Decodes a recorded frame: its size and its RGB bytes.
fn read_png(path: &Path) -> ([u32; 2], Vec<u8>) {
    let decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgb, "{}", path.display());
    buf.truncate(info.buffer_size());
    ([info.width, info.height], buf)
}

/// `--record` writes each frame that drew something new, and only those, as a PNG of the whole
/// window, with a manifest that puts every picture at its frame and its time; the last picture
/// holds the settled view the report read back.
#[test]
fn bench_records_the_frames_that_changed() {
    let dir = scratch();
    let file = small_file(dir.path());
    let script = dir.path().join("script.json");
    fs::write(
        &script,
        r#"{"steps": [
            {"fit": {}},
            {"wait_ready": {}},
            {"settle": {}},
            {"wait": {"seconds": 0.3}},
            {"zoom": {"factor": 4, "frames": 6}},
            {"settle": {}},
            {"wait": {"seconds": 0.3}}
        ]}"#,
    )
    .unwrap();
    let json = dir.path().join("out.json");
    let rec = dir.path().join("frames");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(&json)
        .arg("--record")
        .arg(&rec)
        .args(["--size", "320x200", "--threads", "2"])
        .arg("--index")
        .arg(dir.path().join("small.rctidx"))
        .arg(&file)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(NO_ADAPTER) {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found: {stderr}"
        );
        eprintln!("skipped: no wgpu adapter");
        return;
    }
    assert!(out.status.success(), "{:?}: {stderr}", out.status);
    let r: serde_json::Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let m: serde_json::Value =
        serde_json::from_slice(&fs::read(rec.join("frames.json")).unwrap()).unwrap();
    assert_eq!(m["size"], serde_json::json!([320, 200]));
    let frames = m["frames"].as_array().unwrap();

    // Every frame drawn is seen, the report's count; the 0.6 s of waiting on a settled view
    // (about 36 frames) draws nothing new, so far fewer are written.
    let drawn = m["frames_drawn"].as_u64().unwrap();
    assert_eq!(drawn, r["frames"].as_u64().unwrap(), "{m}");
    assert!(frames.len() >= 3, "{m}");
    assert!(
        (frames.len() as u64) + 30 <= drawn,
        "{} of {drawn}",
        frames.len()
    );
    let record = &r["record"];
    assert_eq!(record["frames_drawn"].as_u64(), Some(drawn));
    assert_eq!(record["frames_written"].as_u64(), Some(frames.len() as u64));
    assert_eq!(record["readback_ms"]["count"].as_u64(), Some(drawn));
    assert!(record["error"].is_null(), "{record}");

    // The folder holds the pictures the manifest names and nothing else, in order of frame and
    // time, each the whole window and each unlike the one before it.
    let mut names: Vec<String> = fs::read_dir(&rec)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != "frames.json")
        .collect();
    names.sort();
    let listed: Vec<&str> = frames.iter().map(|f| f["file"].as_str().unwrap()).collect();
    assert_eq!(names, listed);
    let mut before: Option<Vec<u8>> = None;
    for w in frames.windows(2) {
        assert!(w[0]["frame"].as_u64() < w[1]["frame"].as_u64(), "{w:?}");
        assert!(number(&w[0], "ms") < number(&w[1], "ms"), "{w:?}");
    }
    assert!(number(&frames[0], "ms") >= 0.0);
    assert!(frames.last().unwrap()["frame"].as_u64() < Some(drawn));
    for f in frames {
        let (size, rgb) = read_png(&rec.join(f["file"].as_str().unwrap()));
        assert_eq!(size, [320, 200]);
        if let Some(b) = &before {
            assert_ne!(b, &rgb, "{} is the picture before it again", f["file"]);
        }
        before = Some(rgb);
    }

    // The last picture is the settled view: at least the layout pixels the report read back
    // from the canvas differ from the canvas's background.
    let last = before.unwrap();
    let bg = rectilis_viewer::app::BACKGROUND;
    let not_bg = last.as_chunks::<3>().0.iter().filter(|p| **p != bg).count() as u64;
    let drawn_px = r["nonblank_px"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .as_u64()
        .unwrap();
    assert!(drawn_px > 0);
    assert!(
        not_bg >= drawn_px,
        "{not_bg} pixels drawn, {drawn_px} read back"
    );

    // A folder that already holds something is refused before the run, and so is a window.
    let again = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(dir.path().join("again.json"))
        .arg("--record")
        .arg(&rec)
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(again.status.code(), Some(1), "{again:?}");
    assert!(!dir.path().join("again.json").exists());
    let window = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(dir.path().join("again.json"))
        .arg("--bench-window")
        .arg("--record")
        .arg(dir.path().join("new"))
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(window.status.code(), Some(1), "{window:?}");
    assert!(!dir.path().join("new").exists());
}

#[test]
fn bench_refuses_a_bad_script() {
    let dir = scratch();
    let script = dir.path().join("bad.json");
    fs::write(&script, r#"{"steps": [{"spin": {}}]}"#).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(dir.path().join("out.json"))
        .arg(dir.path().join("missing.oas"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!dir.path().join("out.json").exists());
}

/// The report is an output, held to the rule `rectilis` holds its outputs to: a `--json` that
/// names the layout, by its name or a link, or another file the run reads, is refused before the
/// run, and the file is left as it was.
#[test]
fn bench_does_not_write_its_report_over_a_file_it_reads() {
    let dir = scratch();
    let file = small_file(dir.path());
    let script = dir.path().join("script.json");
    fs::write(&script, r#"{"steps": [{"fit": {}}]}"#).unwrap();
    let mut names = vec![file.clone(), script.clone()];
    #[cfg(unix)]
    {
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        names.push(link);
    }
    let before = fs::read(&file).unwrap();
    for json in names {
        let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
            .arg("--bench")
            .arg(&script)
            .arg("--json")
            .arg(&json)
            .args(["--size", "640x480", "--threads", "2"])
            .arg("--index")
            .arg(dir.path().join("small.rctidx"))
            .arg(&file)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{}: {stderr}", json.display());
        assert!(stderr.contains("--json would overwrite"), "{stderr}");
    }
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(
        fs::read_to_string(&script).unwrap(),
        r#"{"steps": [{"fit": {}}]}"#
    );
}

/// The files the report is held to are every file the run reads, the second layout's index among
/// them, and a file the run does not read is written over only when it is a report: a layout
/// named as `--json`, by its own name or through `/dev/..`, and a path ending in a separator are
/// refused before the run, and the layout is left as it was.
#[test]
fn bench_holds_its_report_to_every_index_and_to_its_own_kind() {
    let dir = scratch();
    let file = small_file(dir.path());
    let other = dir.path().join("other.oas");
    fs::copy(&file, &other).unwrap();
    let kept = dir.path().join("kept.oas");
    fs::copy(&file, &kept).unwrap();
    let script = dir.path().join("script.json");
    fs::write(&script, r#"{"steps": [{"fit": {}}]}"#).unwrap();
    let before = fs::read(&kept).unwrap();
    let mut against_index = other.clone().into_os_string();
    against_index.push(".rctidx");
    let mut paths = vec![
        (PathBuf::from(against_index), "--json would overwrite"),
        (kept.clone(), "is a layout, not a benchmark report"),
        (
            PathBuf::from(format!("{}/", kept.display())),
            "names a folder, not a file",
        ),
    ];
    if cfg!(unix) {
        let up = PathBuf::from(format!("/dev/..{}", kept.display()));
        paths.push((up, "is a layout, not a benchmark report"));
    }
    for (json, says) in paths {
        let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
            .arg("--bench")
            .arg(&script)
            .arg("--json")
            .arg(&json)
            .args(["--size", "640x480", "--threads", "2"])
            .arg("--index")
            .arg(dir.path().join("small.rctidx"))
            .arg("--against")
            .arg(&other)
            .arg(&file)
            .env_remove("RECTILIS_INDEX_DIR")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{}: {stderr}", json.display());
        assert!(stderr.contains(says), "{stderr}");
    }
    assert_eq!(fs::read(&kept).unwrap(), before);
}

/// A report to `/dev/stdout` that the shell sent to a regular file lands in that file, and one
/// through a link to a layout replaces the link and leaves the layout as it was.
#[cfg(unix)]
#[test]
fn bench_writes_its_report_to_stdout_sent_to_a_file_and_replaces_a_link() {
    let dir = scratch();
    let file = small_file(dir.path());
    let kept = dir.path().join("kept.oas");
    fs::copy(&file, &kept).unwrap();
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&kept, &link).unwrap();
    let script = dir.path().join("script.json");
    fs::write(&script, r#"{"steps": [{"fit": {}}]}"#).unwrap();
    let report = dir.path().join("report.json");
    let before = fs::read(&kept).unwrap();
    for (json, stdout) in [
        (Path::new("/dev/stdout"), Some(&report)),
        (link.as_path(), None),
    ] {
        let mut run = Command::new(env!("CARGO_BIN_EXE_rectilis-view"));
        run.arg("--bench")
            .arg(&script)
            .arg("--json")
            .arg(json)
            .args(["--size", "640x480", "--threads", "2"])
            .arg("--index")
            .arg(dir.path().join("small.rctidx"))
            .arg(&file);
        if let Some(to) = stdout {
            run.stdout(fs::File::create(to).unwrap());
        }
        let out = run.output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.code() == Some(NO_ADAPTER) {
            assert!(
                std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
                "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found: {stderr}"
            );
            eprintln!("skipped: no wgpu adapter");
            return;
        }
        assert!(out.status.success(), "{}: {stderr}", json.display());
    }
    let r: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert!(!fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::read(&kept).unwrap(), before);
}

/// A layout that does not exist is the `io` class, as `rectilis` gives it (exit 3), not a usage
/// error: the viewer exits with the class of the failure's code in the one error table.
#[test]
fn bench_exits_with_the_command_lines_code_for_a_missing_layout() {
    let dir = scratch();
    let script = dir.path().join("ok.json");
    fs::write(&script, r#"{"steps": [{"close": {}}]}"#).unwrap();
    let missing = dir.path().join("missing.oas");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(dir.path().join("out.json"))
        .arg(&missing)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(!dir.path().join("out.json").exists());
}

/// The viewer's `W` answers with the core's own measure: run headless on a small layout, each
/// point's pairs (kind, layer, distance and both edges) and the layers it could not measure are
/// those `Index::measure_at` gives at that point on the index the run built.
#[test]
fn bench_measure_is_the_cores_measure() {
    use rectilis_geom::Point;
    use rectilis_index::model::LayerKey;
    use rectilis_index::pick::{MEASURE_REACH, MeasureAt, PairKind, Unmeasured};
    use rectilis_index::query::{LayerFilter, QueryOptions};
    use rectilis_index::{IndexOptions, open_or_build};

    let dir = scratch();
    let file = dir.path().join("named.oas");
    fs::write(&file, rectilis_fixtures::named_layers_oasis().unwrap()).unwrap();
    let index = dir.path().join("named.rctidx");
    // Inside TOP's own rectangle on 1/0, between two of LEAF's on 1/0, and inside one of them.
    let points: [[i64; 2]; 3] = [[-180, -190], [45, 10], [20, 10]];
    let steps: Vec<String> = points
        .iter()
        .map(|[x, y]| format!(r#"{{"measure": {{"at": [{x}, {y}]}}}}"#))
        .collect();
    let script = dir.path().join("script.json");
    fs::write(
        &script,
        format!(
            r#"{{"steps": [{{"fit": {{}}}}, {{"wait_ready": {{}}}}, {{"settle": {{}}}}, {}]}}"#,
            steps.join(", ")
        ),
    )
    .unwrap();
    let json = dir.path().join("out.json");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis-view"))
        .arg("--bench")
        .arg(&script)
        .arg("--json")
        .arg(&json)
        .args(["--size", "320x240", "--threads", "2"])
        .arg("--index")
        .arg(&index)
        .arg(&file)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() == Some(NO_ADAPTER) {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found: {stderr}"
        );
        eprintln!("skipped: no wgpu adapter");
        return;
    }
    assert!(out.status.success(), "{:?}: {stderr}", out.status);
    let r: serde_json::Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let measures = r["measures"].as_array().unwrap();
    assert_eq!(measures.len(), points.len(), "{measures:?}");

    let (idx, _) =
        open_or_build(&file, Some(&index), &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.cell_by_name("TOP").unwrap();
    let edge = |[a, b]: [Point; 2]| serde_json::json!([[a.x, a.y], [b.x, b.y]]);
    for (m, [x, y]) in measures.iter().zip(points) {
        assert_eq!(m["at"], serde_json::json!([x, y]));
        assert_eq!(m["timed_out"], false, "{m}");
        assert!(m["error"].is_null(), "{m}");
        let core = idx
            .measure_at(
                &MeasureAt {
                    top,
                    at: Point::new(x, y),
                    layers: LayerFilter::All,
                    depth: u32::MAX,
                    reach: MEASURE_REACH,
                    max_bytes: 1 << 30,
                },
                &QueryOptions::default(),
                Default::default(),
            )
            .unwrap();
        assert!(!core.pairs.is_empty(), "({x}, {y}) measures nothing");
        let pairs: Vec<serde_json::Value> = core
            .pairs
            .iter()
            .map(|p| {
                serde_json::json!({
                    "kind": match p.kind { PairKind::Width => "width", PairKind::Gap => "gap" },
                    "layer": p.layer.layer,
                    "datatype": p.layer.datatype,
                    "distance": p.distance,
                    "distance_um": rectilis_index::units::um_text(p.distance as f64, 1e-9),
                    "first": edge(p.first),
                    "second": edge(p.second),
                })
            })
            .collect();
        assert_eq!(m["pairs"], serde_json::json!(pairs), "at ({x}, {y})");
        let unmeasured: Vec<serde_json::Value> = core
            .unmeasured
            .iter()
            .map(|(k, why): &(LayerKey, Unmeasured)| {
                serde_json::json!({
                    "layer": k.layer,
                    "datatype": k.datatype,
                    "why": match why {
                        Unmeasured::OffAxis => "off_axis",
                        Unmeasured::BeyondReach => "beyond_reach",
                    },
                })
            })
            .collect();
        assert_eq!(
            m["unmeasured"],
            serde_json::json!(unmeasured),
            "at ({x}, {y})"
        );
    }
    // Inside TOP's own 40 x 30 rectangle the width on 1/0 is its short side.
    assert_eq!(measures[0]["pairs"][0]["kind"], "width");
    assert_eq!(measures[0]["pairs"][0]["distance"], 30);
}
