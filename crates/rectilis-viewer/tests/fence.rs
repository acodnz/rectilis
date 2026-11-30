// SPDX-License-Identifier: MIT OR Apache-2.0
//! The dependency fence: the viewer is a client of the query API, and its dependencies are
//! permissively licensed.
use std::path::{Path, PathBuf};
use std::process::Command;

fn manifest_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    manifest_dir().join("../..")
}

fn cargo() -> Command {
    Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
}

#[test]
fn viewer_depends_on_query_api_only() {
    let out = cargo()
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--offline",
        ])
        .current_dir(workspace_root())
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let packages = meta["packages"].as_array().unwrap();
    let members: Vec<&str> = packages
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    let viewer = packages
        .iter()
        .find(|p| p["name"] == "rectilis-viewer")
        .expect("rectilis-viewer is a workspace member");
    let mut found = Vec::new();
    for dep in viewer["dependencies"].as_array().unwrap() {
        let name = dep["name"].as_str().unwrap();
        let kind = dep["kind"].as_str().unwrap_or("normal");
        if !members.contains(&name) {
            continue;
        }
        found.push((
            name.to_owned(),
            kind.to_owned(),
            dep["optional"].as_bool().unwrap(),
        ));
    }
    for (name, kind, optional) in &found {
        match (name.as_str(), kind.as_str()) {
            ("rectilis-geom" | "rectilis-index", "normal") => {}
            // The counting allocator, only under the `count-heap` feature.
            ("rectilis-heap", "normal") => assert!(optional, "rectilis-heap must be optional"),
            // Test support may come from the fixtures crate.
            ("rectilis-fixtures", "dev") => {}
            _ => panic!("rectilis-viewer must not depend on {name} ({kind})"),
        }
    }
    for need in ["rectilis-geom", "rectilis-index"] {
        assert!(
            found.iter().any(|(n, k, _)| n == need && k == "normal"),
            "missing {need}"
        );
    }
}

/// Items of `rectilis-index` that exist for its own tests and tools, not for a client.
const HIDDEN: [&str; 5] = [
    "index::source::",
    "scan_count",
    "hash_count",
    "spill_inflations",
    "tile_peak",
];

#[test]
fn viewer_uses_no_hidden_index_items() {
    let mut stack = vec![manifest_dir().join("src")];
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read src") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                for (n, line) in text.lines().enumerate() {
                    for item in HIDDEN {
                        assert!(
                            !line.contains(item),
                            "{}:{} uses `{item}`, which is not part of the query API",
                            path.display(),
                            n + 1
                        );
                    }
                }
            }
        }
    }
    assert!(files > 0);
}

#[test]
fn licences_are_permissive() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipped: no python3");
        return;
    }
    let out = Command::new("python3")
        .arg("-I")
        .arg(workspace_root().join("scripts/check-licences.py"))
        .env(
            "CARGO_BIN",
            std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()),
        )
        .current_dir(workspace_root())
        .output()
        .expect("run check-licences.py");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
