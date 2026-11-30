// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis apply` on a real layout: the Caravel user project of `FIXTURES.md`, and the sky130
//! standard cells it is built from. Each operation is held to what it promises by `rectilis diff`,
//! which reads both layouts flat and so does not care how the hierarchy was written. Skipped, and
//! said so, when the fixture is not in the external fixtures directory.
//!
//! On the whole of Caravel the five run in a release build only, which the release stage of the
//! checks runs: through a debug build they take over an hour, most of it comparing a flattened die
//! region by region. `a_slice_of_caravel_keeps_all_five_promises` runs the same five checks in
//! every build on a corner of Caravel that `rectilis clip` cuts out, merged with a few of the
//! standard cells it places, in seconds once the slice is made.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_index::build::IndexOptions;
use rectilis_index::fingerprint::fingerprints;
use rectilis_index::{Index, open_or_build};
use serde_json::Value;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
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

fn fixtures() -> PathBuf {
    rectilis_fixtures::external_dir::external_fixtures_dir()
}

fn caravel() -> Option<PathBuf> {
    let gds = fixtures().join("caravel_user_project/gds/user_proj_example.gds");
    if gds.exists() {
        Some(gds)
    } else {
        eprintln!("skipping: Caravel is not in the external fixtures directory");
        None
    }
}

/// A scratch folder that also keeps every index, so nothing is written beside a fixture.
struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Scratch {
        Scratch {
            dir: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn indexes(&self) -> String {
        s(&self.path("indexes")).to_string()
    }

    /// Runs `rectilis` with the scratch folder's index folder.
    fn run(&self, args: &[&str]) -> Run {
        let dir = self.indexes();
        let mut all = vec!["--quiet", "--index-dir", &dir];
        all.extend_from_slice(args);
        rectilis(&all)
    }

    /// Writes `recipe` and runs it, failing the test unless it worked; the report.
    fn apply(&self, name: &str, recipe: &Value) -> Value {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec_pretty(recipe).unwrap()).unwrap();
        let run = self.run(&["--json", "apply", s(&path)]);
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        serde_json::from_str(&run.stdout).unwrap()
    }

    /// `rectilis diff` of the two, with `extra` options; its exit code and report.
    fn diff(&self, first: &Path, second: &Path, extra: &[&str]) -> (i32, Value) {
        let mut args = vec!["--json", "diff", s(first), s(second)];
        args.extend_from_slice(extra);
        let run = self.run(&args);
        assert!(
            run.code == 0 || run.code == 4,
            "diff failed: {} {}",
            run.stdout,
            run.stderr
        );
        (run.code, serde_json::from_str(&run.stdout).unwrap())
    }

    fn open(&self, layout: &Path) -> Index {
        let options = IndexOptions::default();
        let index = Path::new(&self.indexes()).join(format!(
            "{}.rctidx",
            layout.file_name().unwrap().to_string_lossy()
        ));
        open_or_build(layout, Some(&index), &options, &mut |_| {})
            .unwrap()
            .0
    }
}

/// The difference is empty and the comparison was of everything.
fn assert_empty(code: i32, report: &Value, what: &str) {
    assert_eq!(code, 0, "{what}: {report}");
    assert_eq!(report["area"], 0, "{what}: {report}");
    assert_eq!(report["complete"], true, "{what}: {report}");
}

fn names(index: &Index) -> BTreeSet<String> {
    index
        .cells()
        .filter(|c| !index.cell(*c).unwrap().ghost)
        .map(|c| index.cell(c).unwrap().name.to_string())
        .collect()
}

/// (1) A prefix on every cell name leaves the geometry as it was, and every cell is there under
/// its new name.
fn prefixed_draws_the_same(t: &Scratch, gds: &Path) {
    let out = t.path("prefixed.gds");
    let report = t.apply(
        "prefix.json",
        &serde_json::json!({
            "inputs": [{ "path": gds }],
            "ops": [{ "op": "rename_cells", "prefix": "P_" }],
            "output": { "path": out },
        }),
    );
    let (code, diff) = t.diff(gds, &out, &[]);
    assert_empty(code, &diff, "prefixed");
    let (before, after) = (names(&t.open(gds)), names(&t.open(&out)));
    assert_eq!(report["cells"].as_u64().unwrap() as usize, before.len());
    let expected: BTreeSet<String> = before.iter().map(|n| format!("P_{n}")).collect();
    assert_eq!(after, expected);
}

/// (2) Flattened to one cell, the layout draws the same.
fn flattened_draws_the_same(t: &Scratch, gds: &Path) {
    let out = t.path("flat.oas");
    let report = t.apply(
        "flatten.json",
        &serde_json::json!({
            "inputs": [{ "path": gds }],
            "ops": [{ "op": "flatten" }],
            "output": { "path": out },
        }),
    );
    assert_eq!(report["cells"], 1, "{report}");
    assert_eq!(names(&t.open(&out)).len(), 1);
    let (code, diff) = t.diff(gds, &out, &[]);
    assert_empty(code, &diff, "flattened");
}

/// (3) Layer 68/20 moved to 168/20 compares empty through the same map, and not without it.
fn moved_layer_compares_empty_through_the_map(t: &Scratch, gds: &Path) {
    let out = t.path("moved.gds");
    let map = serde_json::json!({ "map": { "68/20": "168/20" } });
    t.apply(
        "map.json",
        &serde_json::json!({
            "inputs": [{ "path": gds }],
            "ops": [{ "op": "map_layers", "map": map["map"] }],
            "output": { "path": out },
        }),
    );
    let (code, diff) = t.diff(gds, &out, &["--first-map", &map.to_string()]);
    assert_empty(code, &diff, "through the map");
    let (code, diff) = t.diff(gds, &out, &["--layers", "68/20,168/20"]);
    assert_eq!(code, 4, "the move went unseen without the map: {diff}");
}

/// (4) GDSII to OASIS and back: no difference, and the same statistics.
fn round_trip_is_the_same_layout(t: &Scratch, gds: &Path) {
    let oas = t.path("through.oas");
    let back = t.path("back.gds");
    for (from, to, name) in [(gds, &oas, "to-oasis.json"), (&oas, &back, "to-gds.json")] {
        t.apply(
            name,
            &serde_json::json!({ "inputs": [{ "path": from }], "output": { "path": to } }),
        );
    }
    let (code, diff) = t.diff(gds, &back, &[]);
    assert_empty(code, &diff, "round trip");
    let (code, diff) = t.diff(gds, &oas, &[]);
    assert_empty(code, &diff, "as OASIS");
    let stats = |p: &Path| {
        let run = t.run(&["--json", "stats", s(p)]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        let mut v: Value = serde_json::from_str(&run.stdout).unwrap();
        // What is of the file, not the layout.
        for field in ["path", "file", "index", "elapsed_ms", "peak_rss_bytes"] {
            if let Some(o) = v.as_object_mut() {
                o.remove(field);
            }
        }
        v
    };
    assert_eq!(stats(gds), stats(&back));
}

/// The standard cell files of the library that `chip` places, in name order: all of them, or the
/// first `most`.
fn library_cells(chip: &Index, most: usize) -> Option<Vec<PathBuf>> {
    let library = fixtures().join("sky130_fd_sc_hd/cells");
    if !library.exists() {
        eprintln!("skipping: the sky130 standard cells are not in the external fixtures directory");
        return None;
    }
    let used = names(chip);
    let mut cells: Vec<PathBuf> = Vec::new();
    for family in fs::read_dir(&library).unwrap() {
        for file in fs::read_dir(family.unwrap().path()).unwrap() {
            let path = file.unwrap().path();
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            if path.extension().is_some_and(|e| e == "gds") && used.contains(&stem) {
                cells.push(path);
            }
        }
    }
    cells.sort();
    cells.truncate(most);
    Some(cells)
}

/// (5) Merged with standard cells it places, from the library's own files: no cell is written
/// twice. A library cell with the content the layout already has is one cell; one with other
/// content is kept under another name and reported.
fn merged_with_its_cells_duplicates_nothing(t: &Scratch, gds: &Path, cells: &[PathBuf], top: &str) {
    let chip = t.open(gds);
    let used = names(&chip);
    let mut inputs = vec![serde_json::json!({ "path": gds })];
    inputs.extend(cells.iter().map(|c| serde_json::json!({ "path": c })));
    let out = t.path("merged.oas");
    let report = t.apply(
        "merge.json",
        &serde_json::json!({ "inputs": inputs, "output": { "path": out } }),
    );
    let merged = report["merged"].as_array().unwrap().len();
    let renamed = report["renamed"].as_array().unwrap().len();
    eprintln!(
        "{} library files: {merged} cells one with the layout's, {renamed} renamed",
        cells.len()
    );
    let written = t.open(&out);
    let out_names = names(&written);
    // Every cell of the layout is there, and only a renamed library cell is added.
    assert!(used.is_subset(&out_names));
    assert_eq!(out_names.len(), used.len() + renamed);
    // No two written cells hold the same content unless they did in the layout already.
    let count = |index: &Index| {
        let prints = fingerprints(index).unwrap();
        let mut by: BTreeMap<u128, usize> = BTreeMap::new();
        for c in index.cells().filter(|c| !index.cell(*c).unwrap().ghost) {
            *by.entry(prints[&c]).or_default() += 1;
        }
        by.values()
            .filter(|n| **n > 1)
            .map(|n| n - 1)
            .sum::<usize>()
    };
    assert_eq!(count(&written), count(&chip), "a cell was written twice");
    // And the top draws as the layout does.
    let (code, diff) = t.diff(gds, &out, &["--top", top]);
    assert_empty(code, &diff, "merged");
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "Caravel through a debug build takes over an hour; run it with --release"
)]
fn caravel_with_every_cell_prefixed_draws_the_same() {
    let Some(gds) = caravel() else { return };
    prefixed_draws_the_same(&Scratch::new(), &gds);
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "Caravel through a debug build takes over an hour; run it with --release"
)]
fn caravel_flattened_is_one_cell_that_draws_the_same() {
    let Some(gds) = caravel() else { return };
    flattened_draws_the_same(&Scratch::new(), &gds);
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "Caravel through a debug build takes over an hour; run it with --release"
)]
fn caravel_with_a_layer_moved_compares_empty_through_the_same_map() {
    let Some(gds) = caravel() else { return };
    moved_layer_compares_empty_through_the_map(&Scratch::new(), &gds);
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "Caravel through a debug build takes over an hour; run it with --release"
)]
fn caravel_through_oasis_and_back_is_the_same_layout() {
    let Some(gds) = caravel() else { return };
    round_trip_is_the_same_layout(&Scratch::new(), &gds);
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "Caravel through a debug build takes over an hour; run it with --release"
)]
fn caravel_merged_with_its_standard_cells_duplicates_nothing() {
    let Some(gds) = caravel() else { return };
    let t = Scratch::new();
    let Some(cells) = library_cells(&t.open(&gds), usize::MAX) else {
        return;
    };
    assert!(
        cells.len() > 10,
        "Caravel places only {} library cells",
        cells.len()
    );
    merged_with_its_cells_duplicates_nothing(&t, &gds, &cells, "user_proj_example");
}

/// The corner of Caravel the slice is cut from, in database units.
const SLICE: &str = "1260000,20000,1280000,40000";

/// A corner of Caravel cut out by `rectilis clip`, with the standard cells placed whole inside it
/// copied as they are: made once into the build's scratch folder, since the cut builds Caravel's
/// index, and kept for the next run.
fn caravel_slice() -> Option<PathBuf> {
    let gds = caravel()?;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("caravel-slice");
    let slice = dir.join("slice.gds");
    if !slice.exists() {
        fs::create_dir_all(&dir).unwrap();
        let partial = dir.join("slice-partial.gds");
        let indexes = s(&dir.join("indexes")).to_string();
        let run = rectilis(&[
            "--quiet",
            "--index-dir",
            &indexes,
            "--overwrite",
            "clip",
            s(&gds),
            "--box",
            SLICE,
            "-o",
            s(&partial),
        ]);
        assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
        fs::rename(&partial, &slice).unwrap();
    }
    Some(slice)
}

/// The five promises on a slice of Caravel, in every build.
#[test]
fn a_slice_of_caravel_keeps_all_five_promises() {
    let Some(slice) = caravel_slice() else { return };
    let t = Scratch::new();
    let chip = t.open(&slice);
    assert!(names(&chip).len() > 5, "the slice holds too few cells");
    prefixed_draws_the_same(&t, &slice);
    flattened_draws_the_same(&t, &slice);
    moved_layer_compares_empty_through_the_map(&t, &slice);
    round_trip_is_the_same_layout(&t, &slice);
    let Some(cells) = library_cells(&chip, 4) else {
        return;
    };
    assert_eq!(
        cells.len(),
        4,
        "the slice places fewer than four library cells"
    );
    merged_with_its_cells_duplicates_nothing(&t, &slice, &cells, "user_proj_example");
}

/// A clip in a recipe of a 2000 by 2000 array, four million copies, writes what `rectilis clip`
/// writes, byte for byte, in the memory `rectilis clip` takes: the copies inside the box stay one
/// array, and only the copies that meet the box are visited.
#[test]
fn a_recipe_clip_of_a_large_array_takes_what_the_clip_command_takes() {
    use rectilis_gds::{Aref, Boundary, Element, Library, Structure};
    use rectilis_geom::Point;

    let square = |layer: u16, x: i64, y: i64, w: i64| {
        Element::Boundary(Boundary {
            layer,
            datatype: 0,
            points: vec![
                Point::new(x, y),
                Point::new(x + w, y),
                Point::new(x + w, y + w),
                Point::new(x, y + w),
            ],
            properties: vec![],
        })
    };
    let n = 2000;
    let lib = Library {
        name: "LIB".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "TOP".into(),
                elements: vec![
                    square(2, -30, -30, 10),
                    Element::Aref(Aref {
                        sname: "SQ".into(),
                        strans: Default::default(),
                        cols: n,
                        rows: n,
                        origin: Point::new(0, 0),
                        col_point: Point::new(20 * i64::from(n), 0),
                        row_point: Point::new(0, 20 * i64::from(n)),
                        properties: vec![],
                    }),
                ],
            },
            Structure {
                name: "SQ".into(),
                elements: vec![square(1, 0, 0, 10)],
            },
        ],
    };
    let t = Scratch::new();
    let input = t.path("array.gds");
    fs::write(&input, rectilis_fixtures::library_bytes(&lib).unwrap()).unwrap();
    for (name, bx) in [
        ("whole", [-100, -100, 50_000, 50_000]),
        ("corner", [0, 0, 5, 5]),
        ("edge", [5, -5, 50_000, 50_000]),
    ] {
        let ours = t.path(&format!("{name}-recipe.gds"));
        let theirs = t.path(&format!("{name}-clip.gds"));
        let report = t.apply(
            &format!("{name}.json"),
            &serde_json::json!({
                "inputs": [{ "path": input }],
                "ops": [{ "op": "clip", "boxes": [bx] }],
                "output": { "path": ours },
            }),
        );
        let b = format!("{},{},{},{}", bx[0], bx[1], bx[2], bx[3]);
        let run = t.run(&["--json", "clip", s(&input), "--box", &b, "-o", s(&theirs)]);
        assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
        let clip: Value = serde_json::from_str(&run.stdout).unwrap();
        assert!(
            fs::read(&ours).unwrap() == fs::read(&theirs).unwrap(),
            "{name}: {} bytes against {}",
            report["bytes_out"],
            clip["bytes_out"]
        );
        let (mine, its) = (
            report["peak_rss_bytes"].as_u64().unwrap(),
            clip["peak_rss_bytes"].as_u64().unwrap(),
        );
        eprintln!(
            "{name}: {} bytes; peak {mine} against {its}",
            report["bytes_out"]
        );
        assert!(
            mine <= its + (16 << 20),
            "{name}: the recipe peaked at {mine} bytes, rectilis clip at {its}"
        );
    }
}
