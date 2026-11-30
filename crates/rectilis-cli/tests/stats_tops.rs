// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis stats` on a library whose cells are all top cells: the report is streamed, so memory
//! does not grow with the number of tops (it was about 1.8 KB for each).
#![cfg(unix)]
// The peak RSS of one child comes from `wait4`, the only way to read it for that child alone while
// other tests run in the same process.
#![allow(unsafe_code)]
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Library, Structure};

const TOPS: usize = 300_000;

fn s(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// Runs `rectilis args` with stdout to `out`; returns the exit code and the child's peak RSS.
fn run_measured(args: &[&str], out: &Path) -> (i32, u64) {
    let child = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .stdout(fs::File::create(out).unwrap())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn rectilis");
    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: `usage` is plain data that `wait4` fills in, and `pid` is our own unreaped child;
    // `child` is forgotten so that std does not wait for it a second time.
    let (status, usage) = unsafe {
        let mut status = 0;
        let mut usage: libc::rusage = std::mem::zeroed();
        assert_eq!(libc::wait4(pid, &mut status, 0, &mut usage), pid);
        (status, usage)
    };
    std::mem::forget(child);
    let max = u64::try_from(usage.ru_maxrss).unwrap();
    let bytes = if cfg!(target_os = "macos") {
        max
    } else {
        max * 1024
    };
    (libc::WEXITSTATUS(status), bytes)
}

#[test]
fn stats_of_many_top_cells_is_streamed() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library {
        name: "TOPS".to_string(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: (0..TOPS)
            .map(|i| Structure {
                name: format!("C{i:07}"),
                elements: Vec::new(),
            })
            .collect(),
    };
    let gds = dir.path().join("tops.gds");
    fs::write(&gds, library_bytes(&lib).unwrap()).unwrap();
    drop(lib);
    let idx = dir.path().join("tops.rctidx");
    // Build the index first, so that the measured run only reads it.
    let (code, _) = run_measured(
        &["--quiet", "--index", s(&idx), "index", s(&gds)],
        &dir.path().join("index.out"),
    );
    assert_eq!(code, 0);
    // Both runs are measured before either output is read. On Linux a spawned child shares its
    // parent's address space until it execs, and the kernel records the parent's peak RSS as the
    // child's at that moment, so the child's `ru_maxrss` is at least this process's own peak: an
    // output parsed into a tree here (300,000 tops as `serde_json::Value`) would be charged to the
    // next child.
    let outs: Vec<(bool, std::path::PathBuf)> = [true, false]
        .into_iter()
        .map(|json| {
            let out = dir
                .path()
                .join(if json { "stats.json" } else { "stats.txt" });
            let mut args = vec!["--quiet", "--index", s(&idx)];
            if json {
                args.push("--json");
            }
            args.extend(["stats", s(&gds)]);
            let (code, peak) = run_measured(&args, &out);
            assert_eq!(code, 0);
            eprintln!(
                "json={json}: peak RSS {peak}, output {} bytes",
                fs::metadata(&out).unwrap().len()
            );
            // Held per top before: 1.8 KB, 540 MB for these.
            assert!(
                peak < 160 << 20,
                "json={json}: peak RSS {peak} for {TOPS} tops"
            );
            (json, out)
        })
        .collect();
    for (json, out) in outs {
        let text = fs::read_to_string(&out).unwrap();
        if json {
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(v["file"]["cells"], TOPS);
            assert_eq!(v["file"]["tops"].as_array().unwrap().len(), TOPS);
            assert_eq!(v["tops"].as_array().unwrap().len(), TOPS);
            assert_eq!(v["tops"][TOPS - 1]["name"], format!("C{:07}", TOPS - 1));
        } else {
            assert!(text.contains(&format!("tops[{}].name: C{:07}", TOPS - 1, TOPS - 1)));
        }
    }
}

/// The error for a layout with several top cells names the first ten and the total.
#[test]
fn several_tops_error_lists_ten_names_and_the_count() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library {
        name: "TOPS".to_string(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures: (0..25)
            .map(|i| Structure {
                name: format!("C{i:02}"),
                elements: Vec::new(),
            })
            .collect(),
    };
    let gds = dir.path().join("tops25.gds");
    fs::write(&gds, library_bytes(&lib).unwrap()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["clip", s(&gds), "--box", "0,0,10,10", "-o"])
        .arg(dir.path().join("o.oas"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("25 in all; the first 10"), "{err}");
    assert!(err.contains("C09") && !err.contains("C10"), "{err}");
}
