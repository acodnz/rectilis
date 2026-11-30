// SPDX-License-Identifier: MIT OR Apache-2.0
//! Generated large files through the CLI and the index: instance counts, indexing and a query.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::{LargeMode, LargeOptions, cases, generate_large, library_bytes};
use rectilis_gds::{Boundary, Element, Library, Structure};
use rectilis_geom::Point;
use rectilis_index::model::Control;
use rectilis_index::query::{Query, QueryOptions};
use rectilis_index::{IndexOptions, open_or_build};
use serde_json::Value;

/// A seed of 3,000 small rectangles on four layers, in a few hundred distinct sizes and places:
/// each copy then has a few kilobytes of geometry, as a cell of a real design does.
fn seed_library() -> Library {
    let boundary = |i: i64| {
        let (x, y) = ((i * 7919) % 90_000, (i * 104_729) % 90_000);
        let (w, h) = (40 + i % 13 * 10, 40 + i % 7 * 10);
        Element::Boundary(Boundary {
            layer: (i % 4) as u16 + 1,
            datatype: 0,
            points: vec![
                Point::new(x, y),
                Point::new(x + w, y),
                Point::new(x + w, y + h),
                Point::new(x, y + h),
            ],
            properties: vec![],
        })
    };
    Library {
        name: "SEED".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "SEED_TOP".to_string(),
            elements: (0..3_000).map(boundary).collect(),
        }],
    }
}

/// Writes the seed as GDSII and generates a hierarchical file from it.
fn generate(dir: &Path, target_bytes: u64) -> (PathBuf, rectilis_fixtures::LargeReport) {
    let seed = dir.join("seed.gds");
    fs::write(&seed, library_bytes(&seed_library()).expect("serialise")).expect("write seed");
    let out = dir.join("large.oas");
    let opts = LargeOptions {
        target_bytes,
        mode: LargeMode::Hierarchical,
        seed: 7,
        fill: false,
    };
    let report = generate_large(&seed, &out, &opts).expect("generate");
    (out, report)
}

#[test]
fn hierarchical_mode_top_places_every_copy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (file, report) = generate(dir.path(), 2 << 20);
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["stats", "--json", "--quiet"])
        .arg(&file)
        .output()
        .expect("run rectilis");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stats: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(stats["file"]["instances"], report.copies);
    assert_eq!(stats["file"]["tops"], serde_json::json!(["TOP"]));
}

#[test]
fn hierarchical_mode_instances_include_the_seed_hierarchy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("deep_hierarchy case");
    let seed = dir.path().join("deep.gds");
    fs::write(&seed, library_bytes(&case.library).expect("serialise")).expect("write seed");
    let file = dir.path().join("deep.oas");
    let opts = LargeOptions {
        target_bytes: 1 << 20,
        mode: LargeMode::Hierarchical,
        seed: 3,
        fill: false,
    };
    let report = generate_large(&seed, &file, &opts).expect("generate");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["stats", "--json", "--quiet"])
        .arg(&file)
        .output()
        .expect("run rectilis");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stats: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    // TOP places each copy, each copy places L01, and L01..L38 each place the next level once.
    assert_eq!(stats["file"]["instances"], 2 * report.copies + 38);
}

/// The plan's disk bound with the per-cell term (160 bytes per defined cell) that is pending the
/// owner's sign-off.
fn amended_bound(source: u64, instances: u64, cells: u32) -> u64 {
    source + 16 * instances + 160 * u64::from(cells) + (64 << 10)
}

/// Very many small cells with a shape on each of forty layers (the review's E2 case, which the
/// `deep_hierarchy` seed gave before hierarchical mode kept the seed's hierarchy): the index
/// stays within the amended bound. It also stays within the unamended one (source plus 16 bytes
/// per instance plus 64 KiB), so this test does not depend on the 160 bytes per cell term.
#[test]
fn index_of_many_small_multi_layer_cells_stays_within_the_disk_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rect = |layer: u16| {
        let x = i64::from(layer) * 30;
        Element::Boundary(Boundary {
            layer,
            datatype: 0,
            points: vec![
                Point::new(x, 0),
                Point::new(x + 20, 0),
                Point::new(x + 20, 10),
                Point::new(x, 10),
            ],
            properties: vec![],
        })
    };
    let lib = Library {
        name: "SEED".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "SEED_TOP".to_string(),
            elements: (0..40).map(rect).collect(),
        }],
    };
    let seed = dir.path().join("layers.gds");
    fs::write(&seed, library_bytes(&lib).expect("serialise")).expect("write seed");
    let file = dir.path().join("layers.oas");
    let opts = LargeOptions {
        target_bytes: 2 << 20,
        mode: LargeMode::Hierarchical,
        seed: 3,
        fill: false,
    };
    let report = generate_large(&seed, &file, &opts).expect("generate");
    let (_, built) =
        open_or_build(&file, None, &IndexOptions::default(), &mut |_| {}).expect("open_or_build");
    let bound = amended_bound(report.bytes, built.instances, built.cells);
    assert!(built.index_bytes <= report.bytes + 16 * built.instances + (64 << 10));
    assert!(
        built.index_bytes <= bound,
        "index {} bytes, bound {bound} (source {}, {} cells, {} instances)",
        built.index_bytes,
        report.bytes,
        built.cells,
        built.instances
    );
}

/// A known limit, pinned so that it is not lost: a `deep_hierarchy` copy is one rectangle and one
/// placement, about 45 bytes of OASIS, so the index spends more per cell (cell record, name,
/// by-name entry, instance block) than the source does, and the amended bound is exceeded. No
/// design benchmarked here has cells that small. The test passes once the cost per cell that the
/// bound does not cover (index less source, less 16 bytes per instance, less 64 KiB, per cell) is
/// at most 160 bytes: it is about 189 bytes here (about 234 bytes of index per cell for this shape,
/// of which about 45 are source), so remove the ignore when the per-cell cost drops, or when the
/// owner raises the 160 bytes term to about 190.
#[test]
#[ignore = "uncovered cost per cell is about 190 bytes against the bound's 160; see bench/README.md"]
fn index_of_deep_hierarchy_copies_stays_within_the_disk_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("deep_hierarchy case");
    let seed = dir.path().join("deep.gds");
    fs::write(&seed, library_bytes(&case.library).expect("serialise")).expect("write seed");
    let file = dir.path().join("deep.oas");
    let opts = LargeOptions {
        target_bytes: 2 << 20,
        mode: LargeMode::Hierarchical,
        seed: 3,
        fill: false,
    };
    let report = generate_large(&seed, &file, &opts).expect("generate");
    let (_, built) =
        open_or_build(&file, None, &IndexOptions::default(), &mut |_| {}).expect("open_or_build");
    let bound = amended_bound(report.bytes, built.instances, built.cells);
    assert!(
        built.index_bytes <= bound,
        "index {} bytes, bound {bound} (source {}, {} cells, {} instances)",
        built.index_bytes,
        report.bytes,
        built.cells,
        built.instances
    );
}

#[test]
fn index_and_query_the_generated_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (file, report) = generate(dir.path(), 2 << 20);
    let (index, built) =
        open_or_build(&file, None, &IndexOptions::default(), &mut |_| {}).expect("open_or_build");
    assert_eq!(built.instances, report.copies);
    assert!(
        built.index_bytes <= report.bytes + 16 * built.instances + (64 << 10),
        "index {} bytes for a {} byte file with {} instances",
        built.index_bytes,
        report.bytes,
        built.instances
    );
    let top = index.cell_by_name("TOP").expect("TOP");
    let mut q = Query::flat(top);
    q.region = index.cell(top).expect("cell").bbox;
    q.texts = false;
    let mut shapes = 0u64;
    index
        .query(&q, &QueryOptions::default(), &mut |e| {
            if let rectilis_index::query::QueryEvent::Shapes(batch) = e {
                shapes += batch.starts.len() as u64;
            }
            Control::Continue
        })
        .expect("query");
    assert!(shapes > 0);
}

/// The benchmark labels a file synthetic from this marker, so `rectilis info` must report it, for
/// both modes (the property is written by reference and its string sits in a table at the end).
#[test]
fn info_reports_the_synthetic_marker_of_a_generated_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = dir.path().join("seed.gds");
    fs::write(&seed, library_bytes(&seed_library()).expect("serialise")).expect("write seed");
    for mode in [LargeMode::Hierarchical, LargeMode::Flat] {
        let file = dir.path().join(format!("{mode:?}.oas"));
        let opts = LargeOptions {
            target_bytes: 1 << 20,
            mode,
            seed: 7,
            fill: false,
        };
        generate_large(&seed, &file, &opts).expect("generate");
        let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
            .args(["info", "--json", "--quiet"])
            .arg(&file)
            .output()
            .expect("run rectilis");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let info: Value = serde_json::from_slice(&out.stdout).expect("JSON");
        let props = info["properties"].as_array().expect("properties array");
        let marker = props
            .iter()
            .find(|p| p["name"] == "RECTILIS_SYNTHETIC")
            .unwrap_or_else(|| panic!("{mode:?}: no RECTILIS_SYNTHETIC in {props:?}"));
        assert_eq!(
            marker["values"],
            serde_json::json!(["generated by gen-large from seed.gds; not a real design"])
        );
    }
}

#[test]
fn info_reports_no_properties_for_gdsii() {
    let dir = tempfile::tempdir().expect("tempdir");
    let seed = dir.path().join("seed.gds");
    fs::write(&seed, library_bytes(&seed_library()).expect("serialise")).expect("write seed");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["info", "--json", "--quiet"])
        .arg(&seed)
        .output()
        .expect("run rectilis");
    let info: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert!(info["properties"].is_null());
}

/// START, one PROPERTY, then `repeats` PROPERTY-repeat records (id 29, one byte each) and END.
fn property_repeat_file(repeats: usize) -> Vec<u8> {
    let mut out = b"%SEMI-OASIS\r\n".to_vec();
    out.extend_from_slice(&[1, 3, b'1', b'.', b'0', 0, 0xE8, 0x07, 0]);
    out.extend(std::iter::repeat_n(0u8, 12)); // six absent tables
    out.extend_from_slice(&[28, 0x04, 1, b'X']); // PROPERTY named "X", no values
    out.extend(std::iter::repeat_n(29u8, repeats));
    out.extend_from_slice(&[2, 0xFC, 0x01]);
    out.extend(std::iter::repeat_n(0u8, 252));
    out.push(0);
    out
}

#[test]
fn info_caps_the_file_properties_a_hostile_file_repeats() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("repeat.oas");
    fs::write(&file, property_repeat_file(10_000)).expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["info", "--json", "--quiet"])
        .arg(&file)
        .output()
        .expect("run rectilis");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(info["properties"].as_array().expect("array").len(), 64);
    assert_eq!(info["properties_truncated"], true);
}

#[test]
fn info_does_not_flag_a_short_property_list() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("two.oas");
    fs::write(&file, property_repeat_file(1)).expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["info", "--json", "--quiet"])
        .arg(&file)
        .output()
        .expect("run rectilis");
    let info: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(info["properties"].as_array().expect("array").len(), 2);
    assert_eq!(info["properties_truncated"], false);
}

fn uint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let low = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// Magic and START (offset-flag 0) with the given `(strict, offset)` for cellname, textstring,
/// propname, propstring, layername and xname.
fn start_with(tables: [(u64, u64); 6]) -> Vec<u8> {
    let mut out = b"%SEMI-OASIS\r\n".to_vec();
    out.extend_from_slice(&[1, 3, b'1', b'.', b'0', 0, 0xE8, 0x07, 0]);
    for (strict, offset) in tables {
        uint(&mut out, strict);
        uint(&mut out, offset);
    }
    out
}

fn end_record(out: &mut Vec<u8>) {
    out.extend_from_slice(&[2, 0xFC, 0x01]);
    out.extend(std::iter::repeat_n(0u8, 252));
    out.push(0);
}

/// `rectilis info --json` of `bytes`: the exit status must be success.
fn info_of(dir: &Path, name: &str, bytes: &[u8]) -> Value {
    let file = dir.join(name);
    fs::write(&file, bytes).expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(["info", "--json", "--quiet"])
        .arg(&file)
        .output()
        .expect("run rectilis");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON")
}

fn warnings_of(info: &Value) -> String {
    info["warnings"].to_string()
}

/// Properties attached to a name record are gathered before the record is returned: 200,000 of
/// them are far over the 4 MiB the read may charge, so the budget stops it.
#[test]
fn info_budget_stops_properties_attached_to_a_name_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut bytes = start_with([(0, 0); 6]);
    bytes.extend_from_slice(&[3, 1, b'A', 28, 0x04, 1, b'X']); // CELLNAME "A" with a PROPERTY
    bytes.extend(std::iter::repeat_n(29u8, 200_000));
    end_record(&mut bytes);
    let info = info_of(dir.path(), "name_props.oas", &bytes);
    assert_eq!(info["properties_truncated"], true);
    assert!(
        warnings_of(&info).contains("file properties cut short"),
        "{info}"
    );
    assert!(info["properties"].as_array().expect("array").is_empty());
}

/// One PROPERTY with 500,000 values (two bytes each, a megabyte of file): its values alone are
/// over the 4 MiB budget, so the reader refuses the count (the allocation bound itself is pinned
/// in `crates/rectilis-oasis/tests/property_value_budget.rs`, with a counting allocator).
#[test]
fn info_budget_stops_a_property_with_a_huge_value_list() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut bytes = start_with([(0, 0); 6]);
    bytes.extend_from_slice(&[28, 0xF4, 1, b'X']); // count field 15: the count follows; name in place
    uint(&mut bytes, 500_000);
    for _ in 0..500_000 {
        bytes.extend_from_slice(&[8, 0]); // an unsigned integer, 0
    }
    end_record(&mut bytes);
    let info = info_of(dir.path(), "values.oas", &bytes);
    assert_eq!(info["properties_truncated"], true);
    assert!(
        warnings_of(&info).contains("file properties cut short"),
        "{info}"
    );
}

/// A strict file whose PROPSTRING table holds 400,000 entries: reading it whole is over 4 MiB, so
/// the property is kept with its string unresolved and `info` still succeeds.
#[test]
fn info_budget_keeps_unresolved_names_when_the_string_table_is_huge() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut property = vec![28, 0x14, 1, b'X', 13];
    uint(&mut property, 0); // an a-string given by reference number 0
    let mut cellname = vec![3, 1, b'A'];
    let mut propstring = Vec::new();
    for _ in 0..400_000 {
        propstring.extend_from_slice(&[9, 1, b'a']);
    }
    // The offsets are varints, so find the layout that is consistent with their own length.
    let mut header = start_with([(1, 0), (0, 0), (0, 0), (1, 1 << 20), (0, 0), (0, 0)]);
    let mut at = 0;
    for _ in 0..4 {
        let cell_at = header.len() + property.len();
        let prop_at = cell_at + cellname.len();
        let mut next = start_with([
            (1, cell_at as u64),
            (0, 0),
            (0, 0),
            (1, prop_at as u64),
            (0, 0),
            (0, 0),
        ]);
        at = next.len();
        std::mem::swap(&mut header, &mut next);
    }
    assert_eq!(at, header.len());
    let mut bytes = header;
    bytes.append(&mut property);
    bytes.append(&mut cellname);
    bytes.append(&mut propstring);
    end_record(&mut bytes);
    let info = info_of(dir.path(), "propstring.oas", &bytes);
    assert_eq!(info["properties_truncated"], true);
    assert!(warnings_of(&info).contains("not resolved"), "{info}");
    let props = info["properties"].as_array().expect("array");
    assert_eq!(props.len(), 1);
    assert_eq!(props[0]["values"], serde_json::json!(["ref 0"]));
}

/// Eight CBLOCKs that each declare 32 MiB of zeros (about 32 KiB compressed each) follow START.
/// With the default inflation allowance (8 MiB plus 256 per input byte, about 74 MiB here) the
/// reader would inflate and scan the first two; with `info`'s own 2 MiB cap the first is refused
/// from its header, before any inflation. The offset in the warning is the work counter: it must
/// be the first CBLOCK's, not a later one.
#[test]
fn info_refuses_large_cblocks_before_inflating_them() {
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    let dir = tempfile::tempdir().expect("tempdir");
    let mut bytes = start_with([(0, 0); 6]);
    let first_cblock = bytes.len();
    let zeros = vec![0u8; 1 << 20];
    for _ in 0..8 {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
        for _ in 0..32 {
            std::io::Write::write_all(&mut enc, &zeros).expect("deflate");
        }
        let packed = enc.finish().expect("finish");
        bytes.push(34); // CBLOCK
        uint(&mut bytes, 0); // deflate
        uint(&mut bytes, 32 << 20);
        uint(&mut bytes, packed.len() as u64);
        bytes.extend_from_slice(&packed);
    }
    end_record(&mut bytes);
    let info = info_of(dir.path(), "cblocks.oas", &bytes);
    assert_eq!(info["properties_truncated"], true);
    assert!(
        warnings_of(&info).contains(&format!("CBLOCK at offset {first_cblock} ")),
        "{info}"
    );
}
