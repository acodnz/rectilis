// SPDX-License-Identifier: MIT OR Apache-2.0
//! Repeated shapes (Task 19) are an opt-in form of the query; the CLI does not ask for it, so its
//! outputs on layouts full of repeated shapes are byte for byte what they were before the form
//! existed. The digests were taken on main 6bdb7df, and re-taken when `stats` began to report
//! `file.properties`: over three of the four layouts (all but `instancing`), the nine renders and
//! nine clips were byte-identical before and after, and each stats report differed by that one
//! field, `"properties": 0`, and nothing else.
use std::fs;
use std::path::Path;
use std::process::Command;

use rectilis_fixtures::{OasisFixtureCase, instancing_case, oasis_cases};
use rectilis_oasis::write_oasis;

fn rectilis(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .output()
        .expect("run rectilis");
    (
        out.status.code().expect("exit code"),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// FNV-1a, 64 bits: stable across toolchains, unlike the standard library's hasher.
fn fnv(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
}

fn layouts() -> Vec<OasisFixtureCase> {
    let mut v: Vec<_> = oasis_cases()
        .into_iter()
        .filter(|c| c.name.contains("repetitions") || c.name == "modal_heavy")
        .collect();
    v.push(instancing_case());
    v
}

/// What `render`, `clip` and `stats` produce for each layout: the PNG bytes, the clipped file's
/// bytes and the statistics, for a whole view and a window.
fn outputs(dir: &Path) -> (u64, Vec<&'static str>) {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut done = Vec::new();
    for case in layouts() {
        let path = dir.join(format!("{}.oas", case.name));
        let mut bytes = Vec::new();
        if write_oasis(&case.library, &case.options, &mut bytes).is_err() {
            // Some cases are written for the reader's refusals; they are not layouts to render.
            continue;
        }
        fs::write(&path, &bytes).unwrap();
        fnv(&mut h, case.name.as_bytes());
        done.push(case.name);
        for (k, b) in [
            "-50000,-30000,130000,40000",
            "100,-200,2600,2900",
            "-6000,-6000,9000,9000",
        ]
        .into_iter()
        .enumerate()
        {
            let png = dir.join(format!("{}-{k}.png", case.name));
            let (code, _, err) = rectilis(&[
                "render",
                s(&path),
                "--box",
                b,
                "--png",
                s(&png),
                "--width",
                "300",
            ]);
            assert_eq!(code, 0, "render {}: {err}", case.name);
            fnv(&mut h, &fs::read(&png).unwrap());
            let out = dir.join(format!("{}-{k}-clip.oas", case.name));
            let (code, _, err) =
                rectilis(&["--overwrite", "clip", s(&path), "--box", b, "-o", s(&out)]);
            assert_eq!(code, 0, "clip {}: {err}", case.name);
            fnv(&mut h, &fs::read(&out).unwrap());
        }
        let (code, stats, err) = rectilis(&["--json", "stats", s(&path)]);
        assert_eq!(code, 0, "stats {}: {err}", case.name);
        fnv(&mut h, stats.as_bytes());
    }
    (h, done)
}

#[test]
fn repeated_shapes_leave_render_clip_and_stats_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let (a, done) = outputs(dir.path());
    assert_eq!(
        done,
        [
            "repetitions_all_types_on_placements",
            "repetitions_all_types_on_geometry",
            "modal_heavy",
            "instancing"
        ]
    );
    assert_eq!(
        a,
        outputs(dir.path()).0,
        "the outputs are not deterministic"
    );
    assert_eq!(
        a, 1_830_554_467_429_729_545,
        "render, clip or stats output changed"
    );
}
