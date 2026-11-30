// SPDX-License-Identifier: MIT OR Apache-2.0
//! Parses the pinned real designs in the external fixtures directory (`$RECTILIS_FIXTURES_DIR`, else
//! `${XDG_CACHE_HOME:-$HOME/.cache}/rectilis/fixtures`; see FIXTURES.md), checks that the scanner and
//! the parser agree, flattens every top structure, and prints throughput. Skipped with a message
//! naming the directory when nothing has been fetched (run `scripts/fetch-fixtures.sh`).

use std::fs;
use std::time::Instant;

use rectilis_gds::{FlattenOptions, flatten, parse_library, scan_structures, top_structures};

use rectilis_fixtures::external_dir;

#[test]
fn external_designs_parse_scan_and_flatten() {
    let root = external_dir::external_fixtures_dir();
    let manifests =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/external-manifest");
    let (mut files, missing) = external_dir::manifest_files(&manifests, &root);
    // The manifests list a layer properties file too, which is not a layout.
    files.retain(|p| p.extension().is_some_and(|e| e == "gds"));
    for m in &missing {
        println!("warning: manifest entry missing, skipped: {}", m.display());
    }
    if files.is_empty() {
        println!(
            "external fixtures skipped: no manifest-listed files under {} (run scripts/fetch-fixtures.sh)",
            root.display()
        );
        return;
    }
    // Files at least this large are timed and reported one by one; the many small cells are
    // reported together, since a few KB per file says little about throughput.
    const LARGE: usize = 10_000_000;
    let mut small = Tally::default();
    let (mut tops, mut polygons) = (0, 0);
    for path in &files {
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let name = path.display();
        let t = Instant::now();
        let lib = parse_library(&bytes).unwrap_or_else(|e| panic!("{name}: parse: {e}"));
        let parse_secs = t.elapsed().as_secs_f64();
        let t = Instant::now();
        let (header, spans) =
            scan_structures(&bytes).unwrap_or_else(|e| panic!("{name}: scan: {e}"));
        let scan_secs = t.elapsed().as_secs_f64();

        assert_eq!(header.name, lib.name, "{name}: library name");
        assert_eq!(header.meters_per_dbu, lib.meters_per_dbu, "{name}: units");
        let scanned: Vec<&str> = spans.iter().map(|s| s.name.as_str()).collect();
        let parsed: Vec<&str> = lib.structures.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(scanned, parsed, "{name}: structure names");

        let mut file_polygons = 0;
        let t = Instant::now();
        for top in top_structures(&lib) {
            let flat = flatten(&lib, &top, &FlattenOptions::default())
                .unwrap_or_else(|e| panic!("{name}: flatten {top}: {e}"));
            tops += 1;
            file_polygons += flat.shapes.values().map(Vec::len).sum::<usize>();
        }
        let flatten_secs = t.elapsed().as_secs_f64();
        polygons += file_polygons;

        let mb = bytes.len() as f64 / 1e6;
        if bytes.len() >= LARGE {
            println!(
                "{name}: {mb:.2} MB, {} structures, {file_polygons} flattened polygons",
                lib.structures.len()
            );
            println!("  parse:   {:.1} MB/s ({parse_secs:.3} s)", mb / parse_secs);
            println!("  scan:    {:.1} MB/s ({scan_secs:.3} s)", mb / scan_secs);
            println!("  flatten: {flatten_secs:.3} s");
        } else {
            small.add(bytes.len(), parse_secs, scan_secs);
        }
    }
    println!(
        "{} files; {tops} top structures, {polygons} flattened polygons",
        files.len()
    );
    if small.files > 0 {
        let mb = small.bytes as f64 / 1e6;
        println!("small files: {} files, {mb:.2} MB", small.files);
        println!(
            "  parse: {:.1} MB/s ({:.3} s)",
            mb / small.parse,
            small.parse
        );
        println!("  scan:  {:.1} MB/s ({:.3} s)", mb / small.scan, small.scan);
    }
}

#[derive(Default)]
struct Tally {
    files: usize,
    bytes: usize,
    parse: f64,
    scan: f64,
}

impl Tally {
    fn add(&mut self, bytes: usize, parse: f64, scan: f64) {
        self.files += 1;
        self.bytes += bytes;
        self.parse += parse;
        self.scan += scan;
    }
}
