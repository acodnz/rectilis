// SPDX-License-Identifier: MIT OR Apache-2.0
//! Where the downloaded external fixtures live, and which files the tests use. Depends on `std` only:
//! `crates/rectilis-gds/tests/external.rs` includes this file with `#[path]` so both test suites
//! resolve the directory by the same rule as `scripts/fetch-fixtures.sh`.
//!
//! The directory is `$RECTILIS_FIXTURES_DIR` if set and non-empty, otherwise
//! `${XDG_CACHE_HOME:-$HOME/.cache}/rectilis/fixtures`. Nothing is downloaded into the repository.
//! A relative value of either variable is rejected (it would mean different directories for the
//! script and the tests).
//!
//! The tests use only the files listed in `fixtures/external-manifest/*.sha256`
//! (`<fixtures dir>/<manifest stem>/<path>`), never a directory glob. They do NOT check content
//! hashes: they trust `scripts/fetch-fixtures.sh` for integrity, so re-run it after any manual
//! change to the cache.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// The external fixtures directory (it may not exist yet). Panics with a clear message when
/// `RECTILIS_FIXTURES_DIR` or `XDG_CACHE_HOME` is set to a relative path, or `HOME` is needed and
/// empty.
pub fn external_fixtures_dir() -> PathBuf {
    let set = |name: &str| {
        let dir = env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)?;
        assert!(
            dir.is_absolute(),
            "{name} must be an absolute path, not {}",
            dir.display()
        );
        Some(dir)
    };
    if let Some(dir) = set("RECTILIS_FIXTURES_DIR") {
        return dir;
    }
    let cache = set("XDG_CACHE_HOME").unwrap_or_else(|| {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .expect("HOME is empty and neither RECTILIS_FIXTURES_DIR nor XDG_CACHE_HOME is set");
        home.join(".cache")
    });
    cache.join("rectilis").join("fixtures")
}

/// The files the committed manifests in `manifest_dir` list, split into those present under
/// `root` and those missing, each sorted. A manifest `<name>.sha256` entry `<hash>  <path>`
/// maps to `root/<name>/<path>`.
pub fn manifest_files(manifest_dir: &Path, root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut manifests: Vec<PathBuf> = fs::read_dir(manifest_dir)
        .unwrap_or_else(|e| panic!("{}: {e}", manifest_dir.display()))
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "sha256"))
        .collect();
    manifests.sort();
    let (mut present, mut missing) = (Vec::new(), Vec::new());
    for manifest in manifests {
        let name = manifest.file_stem().expect("manifest name");
        let text =
            fs::read_to_string(&manifest).unwrap_or_else(|e| panic!("{}: {e}", manifest.display()));
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (_, path) = line
                .split_once(char::is_whitespace)
                .unwrap_or_else(|| panic!("{}: bad line {line:?}", manifest.display()));
            let file = root.join(name).join(path.trim());
            if file.is_file() {
                present.push(file);
            } else {
                missing.push(file);
            }
        }
    }
    present.sort();
    missing.sort();
    (present, missing)
}
