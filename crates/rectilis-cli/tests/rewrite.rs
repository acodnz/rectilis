// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis rewrite --strict` on fixtures written into a temporary directory.
use std::cell::Cell;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

use rectilis_fixtures::{Exactness, cases, library_bytes, oasis_bytes, oasis_cases};
use rectilis_gds::{FlatLayout, FlattenOptions, flatten, parse_library};
use rectilis_geom::Point;
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_oasis::{
    Cell as OasisCell, ConvertOptions, Element, NameRef, OasisStream, OasisStreamWriter, PropValue,
    Property, ReadOptions, Rectangle, SBoundingBox, StreamItem, StreamWriteOptions, parse_oasis,
    parse_s_bounding_box, probe, read_strict_tables, to_gds_library,
};
use serde_json::Value;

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

/// Rewrites `input` and returns the output bytes and the JSON report; the output of an earlier
/// rewrite of the same input is written over.
fn rewrite(dir: &Path, input: &Path, extra: &[&str]) -> (Vec<u8>, Value) {
    let out = dir.join(format!(
        "{}.out.oas",
        input.file_name().unwrap().to_string_lossy()
    ));
    let mut args = vec![
        "--json",
        "--overwrite",
        "rewrite",
        "--strict",
        s(input),
        "-o",
        s(&out),
    ];
    args.extend_from_slice(extra);
    let run = rectilis(&args);
    assert_eq!(run.code, 0, "{input:?}: {}{}", run.stdout, run.stderr);
    (fs::read(&out).expect("read output"), run.json())
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(bytes).unwrap();
    enc.finish().unwrap()
}

fn flat_of_oasis(bytes: &[u8], top: &str) -> FlatLayout {
    let lib = parse_oasis(bytes, &ReadOptions::default()).expect("parse oasis");
    let gds = to_gds_library(&lib, &ConvertOptions::default()).expect("convert");
    flatten(&gds, top, &FlattenOptions::default()).expect("flatten")
}

fn canonical(points: &[Point]) -> Vec<(i64, i64)> {
    let mut v: Vec<(i64, i64)> = points.iter().map(|p| (p.x, p.y)).collect();
    if v.len() > 1 && v.first() == v.last() {
        v.pop();
    }
    let area2: i128 = (0..v.len())
        .map(|i| {
            let (a, b) = (v[i], v[(i + 1) % v.len()]);
            i128::from(a.0) * i128::from(b.1) - i128::from(b.0) * i128::from(a.1)
        })
        .sum();
    if area2 < 0 {
        v.reverse();
    }
    if let Some(start) = (0..v.len()).min_by_key(|&i| v[i]) {
        v.rotate_left(start);
    }
    v
}

fn texts(f: &FlatLayout) -> Vec<(u16, u16, String, i64, i64)> {
    let mut t: Vec<_> = f
        .texts
        .iter()
        .map(|t| {
            (
                t.layer,
                t.texttype,
                t.string.clone(),
                t.origin.x,
                t.origin.y,
            )
        })
        .collect();
    t.sort();
    t
}

/// The first difference between two flat layouts under the exactness rule, if any.
fn difference(a: &FlatLayout, b: &FlatLayout, exactness: Exactness) -> Option<String> {
    if texts(a) != texts(b) {
        return Some(format!("texts differ: {:?} vs {:?}", texts(a), texts(b)));
    }
    let keys: std::collections::BTreeSet<_> = a.shapes.keys().chain(b.shapes.keys()).collect();
    let empty = Vec::new();
    for key in keys {
        let (pa, pb) = (
            a.shapes.get(key).unwrap_or(&empty),
            b.shapes.get(key).unwrap_or(&empty),
        );
        match exactness {
            Exactness::Exact => {
                let sorted = |p: &[rectilis_geom::Polygon]| {
                    let mut v: Vec<_> = p.iter().map(|p| canonical(&p.points)).collect();
                    v.sort();
                    v
                };
                if sorted(pa) != sorted(pb) {
                    return Some(format!("layer {key:?}: polygons differ"));
                }
            }
            Exactness::Approx => {
                let area: i128 = pa.iter().map(|p| p.area2().abs()).sum::<i128>()
                    - pb.iter().map(|p| p.area2().abs()).sum::<i128>();
                let perimeter: u128 = pa.iter().chain(pb).map(|p| p.perimeter2()).sum();
                if area.unsigned_abs() > 2 * perimeter {
                    return Some(format!("layer {key:?}: area differs by {area}"));
                }
                let bbox = |p: &[rectilis_geom::Polygon]| {
                    p.iter().filter_map(|p| p.bbox()).reduce(|x, y| x.union(&y))
                };
                match (bbox(pa), bbox(pb)) {
                    (None, None) => {}
                    (Some(x), Some(y)) => {
                        let close =
                            |p: Point, q: Point| (p.x - q.x).abs() <= 2 && (p.y - q.y).abs() <= 2;
                        if !close(x.min, y.min) || !close(x.max, y.max) {
                            return Some(format!("layer {key:?}: bounding boxes differ"));
                        }
                    }
                    _ => return Some(format!("layer {key:?}: present on one side only")),
                }
            }
        }
    }
    None
}

fn check_equal(
    name: &str,
    input: &Path,
    in_flat: &FlatLayout,
    top: &str,
    ex: Exactness,
    dir: &Path,
) {
    let (out, report) = rewrite(dir, input, &[]);
    let features = probe(&out, &ReadOptions::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(features.strict, "{name}: output is not strict");
    assert!(!features.gzip);
    let flat = flat_of_oasis(&out, top);
    if let Some(d) = difference(in_flat, &flat, ex) {
        panic!("{name}: {d}");
    }
    assert!(report["cells"].as_u64().unwrap() >= 1, "{name}: {report}");
    assert_eq!(report["bytes_out"].as_u64().unwrap(), out.len() as u64);
}

#[test]
fn output_is_strict_and_equal() {
    let dir = tempfile::tempdir().unwrap();
    let mut skipped: Vec<String> = Vec::new();
    for case in oasis_cases() {
        let bytes = oasis_bytes(&case).expect("serialise");
        let in_flat = flat_of_oasis(&bytes, &case.top);
        let as_written = dir.path().join(format!("{}.oas", case.name));
        fs::write(&as_written, &bytes).unwrap();
        check_equal(
            case.name,
            &as_written,
            &in_flat,
            &case.top,
            case.exactness,
            dir.path(),
        );

        let mut loose = case.options;
        loose.strict = false;
        loose.table_offsets_in_end = false;
        let mut variant = oasis_cases()
            .into_iter()
            .find(|c| c.name == case.name)
            .unwrap();
        variant.options = loose;
        match oasis_bytes(&variant) {
            Err(e) => skipped.push(format!("{}: {e}", case.name)),
            Ok(bytes) => {
                let path = dir.path().join(format!("{}.loose.oas", case.name));
                fs::write(&path, &bytes).unwrap();
                let name = format!("{} (non-strict)", case.name);
                check_equal(
                    &name,
                    &path,
                    &in_flat,
                    &case.top,
                    case.exactness,
                    dir.path(),
                );
            }
        }

        let zipped = dir.path().join(format!("{}.oas.gz", case.name));
        fs::write(&zipped, gzip(&bytes)).unwrap();
        let name = format!("{} (gzip)", case.name);
        check_equal(
            &name,
            &zipped,
            &in_flat,
            &case.top,
            case.exactness,
            dir.path(),
        );
    }
    assert!(
        skipped.is_empty(),
        "non-strict variants not written: {skipped:?}"
    );
    for case in cases() {
        if matches!(case.name, "strans_abs_flags" | "duplicate_structure_names") {
            continue;
        }
        let bytes = library_bytes(&case.library).expect("serialise");
        let lib = parse_library(&bytes).expect("parse gds");
        let in_flat = flatten(&lib, &case.top, &FlattenOptions::default()).expect("flatten");
        let path = dir.path().join(format!("{}.gds", case.name));
        fs::write(&path, &bytes).unwrap();
        check_equal(
            case.name,
            &path,
            &in_flat,
            &case.top,
            case.exactness,
            dir.path(),
        );
    }
}

fn prop(name: &str, v: u64, standard: bool) -> Property {
    Property {
        name: NameRef::Name(name.to_string()),
        values: vec![PropValue::UInt(v)],
        standard,
    }
}

#[test]
fn properties_survive() {
    use rectilis_oasis::{
        NameMode, OasisLibrary, Placement, Validation, WriteOptions, write_oasis,
    };
    let rect = Rectangle {
        layer: 1,
        datatype: 0,
        at: Point::new(0, 0),
        width: 10,
        height: 10,
        repetition: None,
        properties: vec![prop("RECT", 3, false)],
    };
    let place = Placement {
        cell: NameRef::Name("A".to_string()),
        at: Point::new(5, 5),
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition: None,
        properties: vec![prop("PLACE", 4, true)],
    };
    let library = OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells: vec![
            OasisCell {
                name: "TOP".to_string(),
                elements: vec![Element::Placement(place)],
                properties: vec![],
                name_properties: vec![],
            },
            OasisCell {
                name: "A".to_string(),
                elements: vec![Element::Rectangle(rect)],
                properties: vec![prop("CELL", 2, false)],
                name_properties: vec![prop("CELLNAME", 5, false)],
            },
        ],
        layer_names: vec![],
        properties: vec![prop("FILE", 1, false)],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let dir = tempfile::tempdir().unwrap();
    for (label, strict, names) in [
        ("strict", true, NameMode::ExplicitNumbers),
        ("non-strict", false, NameMode::Inline),
    ] {
        let options = WriteOptions {
            names,
            strict,
            cblocks: false,
            validation: Validation::None,
            table_offsets_in_end: false,
            use_modal: false,
        };
        let path = dir.path().join(format!("props-{label}.oas"));
        let mut bytes = Vec::new();
        write_oasis(&library, &options, &mut bytes).expect("write");
        fs::write(&path, bytes).unwrap();
        let (out, _) = rewrite(dir.path(), &path, &[]);
        let back = parse_oasis(&out, &ReadOptions::default()).expect("parse output");
        assert_eq!(back.properties, vec![prop("FILE", 1, false)], "{label}");
        let cell = |n: &str| back.cells.iter().find(|c| c.name == n).expect("cell");
        assert_eq!(
            cell("A").properties,
            vec![prop("CELL", 2, false)],
            "{label}"
        );
        // The writer regenerates S_CELL_OFFSET; the user's property is kept.
        let user: Vec<_> = cell("A")
            .name_properties
            .iter()
            .filter(|p| !matches!(&p.name, NameRef::Name(n) if n == "S_CELL_OFFSET"))
            .cloned()
            .collect();
        assert_eq!(user, vec![prop("CELLNAME", 5, false)], "{label}");
        let Element::Rectangle(r) = &cell("A").elements[0] else {
            panic!("{label}: not a rectangle");
        };
        assert_eq!(r.properties, vec![prop("RECT", 3, false)], "{label}");
        let Element::Placement(p) = &cell("TOP").elements[0] else {
            panic!("{label}: not a placement");
        };
        assert_eq!(p.properties, vec![prop("PLACE", 4, true)], "{label}");
    }
}

/// Counts the bytes handed to the buffer.
struct Counted(BufWriter<File>, Rc<Cell<u64>>);

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.1.set(self.1.get() + buf.len() as u64);
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

/// A flat single-cell OASIS file of at least `target` bytes, written without CBLOCKs, made of
/// polygons of 64 vertices so that the file grows quickly.
fn write_flat(path: &Path, target: u64, cblocks: bool) {
    let size = Rc::new(Cell::new(0u64));
    let file = Counted(BufWriter::new(File::create(path).unwrap()), size.clone());
    let opts = StreamWriteOptions {
        cblocks,
        ..StreamWriteOptions::default()
    };
    let mut w = OasisStreamWriter::new(file, "1.0", 1000.0, opts).unwrap();
    w.begin_cell("FLAT", &[]).unwrap();
    let shape: Vec<(i64, i64)> = (0..64)
        .map(|k| {
            let a = k as f64 * std::f64::consts::TAU / 64.0;
            ((1000.0 * a.cos()) as i64, (1000.0 * a.sin()) as i64)
        })
        .collect();
    let mut i = 0i64;
    while size.get() < target {
        let points = shape
            .iter()
            .map(|&(x, y)| Point::new(i * 7 + x, (i % 1000) * 13 + y))
            .collect();
        let el = Element::Polygon(rectilis_oasis::Polygon {
            layer: 1 + (i % 3) as u64,
            datatype: 0,
            points,
            repetition: None,
            properties: vec![],
        });
        w.element(&el).unwrap();
        i += 1;
    }
    w.end_cell().unwrap();
    w.finish().unwrap().0.flush().unwrap();
}

/// The raw length declared by each CBLOCK that follows the CELL record at the start of the
/// cell body, up to the first record that is not a CBLOCK (§35).
fn cblock_raw_sizes(bytes: &[u8]) -> Vec<u64> {
    fn uint(bytes: &[u8], pos: &mut usize) -> u64 {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let b = bytes[*pos];
            *pos += 1;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return v;
            }
            shift += 7;
        }
    }
    // Magic bytes, then START: id, version, unit, offset flag (section 13).
    let mut pos = 13;
    assert_eq!(uint(bytes, &mut pos), 1, "START");
    let version = uint(bytes, &mut pos) as usize;
    pos += version;
    match uint(bytes, &mut pos) {
        0..=3 => {
            uint(bytes, &mut pos);
        }
        4 | 5 => {
            uint(bytes, &mut pos);
            uint(bytes, &mut pos);
        }
        6 => pos += 4,
        _ => pos += 8,
    }
    uint(bytes, &mut pos);
    assert_eq!(uint(bytes, &mut pos), 13, "CELL record");
    uint(bytes, &mut pos);
    let mut sizes = Vec::new();
    while bytes[pos] == 34 {
        pos += 1;
        assert_eq!(uint(bytes, &mut pos), 0, "compression type");
        sizes.push(uint(bytes, &mut pos));
        let comp = uint(bytes, &mut pos);
        pos += comp as usize;
    }
    sizes
}

#[test]
fn cblocks_in_output_are_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("flat.oas");
    write_flat(&input, 4 << 20, false);
    let (out, _) = rewrite(dir.path(), &input, &[]);
    let sizes = cblock_raw_sizes(&out);
    assert!(sizes.len() >= 4, "{} CBLOCKs", sizes.len());
    assert!(sizes.iter().all(|&n| n <= 1 << 20), "{sizes:?}");
    // Without compression there are no CBLOCKs at all.
    let (plain, _) = rewrite(dir.path(), &input, &["--no-cblock"]);
    assert!(!plain.windows(2).any(|w| w == [13, 0]) || cblock_raw_sizes(&plain).is_empty());
}

#[test]
fn index_of_rewritten_file_is_strict() {
    let dir = tempfile::tempdir().unwrap();
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let gds = dir.path().join("aref_grid.gds");
    fs::write(&gds, library_bytes(&case.library).unwrap()).unwrap();
    let (_, _) = rewrite(dir.path(), &gds, &[]);
    let out = dir.path().join("aref_grid.gds.out.oas");
    let run = rectilis(&["--json", "index", s(&out)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["strict"], true, "{}", run.stdout);
}

#[test]
fn oversized_gzip_input_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let case = oasis_cases().into_iter().next().unwrap();
    let mut raw = oasis_bytes(&case).unwrap();
    // Incompressible padding after a valid START, so the gzip file is over memory_budget / 8.
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    raw.extend((0..10 << 20).map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 24) as u8
    }));
    let input = dir.path().join("big.oas.gz");
    fs::write(&input, gzip(&raw)).unwrap();
    assert!(fs::metadata(&input).unwrap().len() > 8 << 20);
    let out = dir.path().join("big.out.oas");
    let run = rectilis(&[
        "--memory-budget",
        "67108864",
        "rewrite",
        "--strict",
        s(&input),
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    assert!(run.stderr.contains("gunzip"), "{}", run.stderr);
    assert!(!out.exists(), "no output file is left behind");
}

#[test]
fn gzip_input_that_inflates_past_an_eighth_of_the_budget_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let case = oasis_cases().into_iter().next().unwrap();
    let mut raw = oasis_bytes(&case).unwrap();
    // PAD bytes compress to almost nothing, but inflate to 20 MiB, over 64 MiB / 8.
    raw.extend(std::iter::repeat_n(0u8, 20 << 20));
    let input = dir.path().join("pad.oas.gz");
    fs::write(&input, gzip(&raw)).unwrap();
    assert!(fs::metadata(&input).unwrap().len() < 8 << 20);
    let out = dir.path().join("pad.out.oas");
    let run = rectilis(&[
        "--memory-budget",
        "67108864",
        "rewrite",
        "--strict",
        s(&input),
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("inflates to more than"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("gunzip"), "{}", run.stderr);
    assert!(!out.exists());
}

#[test]
fn rewrite_needs_strict_and_a_different_output() {
    let dir = tempfile::tempdir().unwrap();
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let gds = dir.path().join("a.gds");
    fs::write(&gds, library_bytes(&case.library).unwrap()).unwrap();
    let out = dir.path().join("a.oas");
    let run = rectilis(&["rewrite", s(&gds), "-o", s(&out)]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    let run = rectilis(&["rewrite", "--strict", s(&gds), "-o", s(&gds)]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert_eq!(
        fs::read(&gds).unwrap(),
        library_bytes(&case.library).unwrap()
    );
}

#[test]
fn dropped_items_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let mut case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let property = rectilis_gds::Property {
        attr: 1,
        value: "x".to_string(),
    };
    let elements = &mut case.library.structures[0].elements;
    elements.push(rectilis_gds::Element::Node(rectilis_gds::Node {
        layer: 1,
        nodetype: 0,
        points: vec![Point::new(0, 0), Point::new(5, 5)],
        properties: vec![property.clone()],
    }));
    elements.push(rectilis_gds::Element::Boundary(rectilis_gds::Boundary {
        layer: 1,
        datatype: 0,
        points: vec![
            Point::new(0, 0),
            Point::new(9, 0),
            Point::new(9, 9),
            Point::new(0, 9),
        ],
        properties: vec![property],
    }));
    let gds = dir.path().join("node.gds");
    fs::write(&gds, library_bytes(&case.library).unwrap()).unwrap();
    let (out, report) = rewrite(dir.path(), &gds, &[]);
    assert_eq!(report["dropped"]["nodes"], 1, "{report}");
    // Only the NODE's property goes with it; the boundary's is carried as the OASIS standard
    // property for one.
    assert_eq!(report["dropped"]["gds_properties"], 1, "{report}");
    let lib = parse_oasis(&out, &ReadOptions::default()).expect("parse oasis");
    let carried: Vec<&Property> = lib
        .cells
        .iter()
        .flat_map(|c| &c.elements)
        .flat_map(|e| e.properties())
        .collect();
    assert_eq!(carried.len(), 1, "{carried:?}");
    assert_eq!(
        (
            &carried[0].name,
            &carried[0].values[..],
            carried[0].standard
        ),
        (
            &NameRef::Name("S_GDS_PROPERTY".to_string()),
            &[PropValue::UInt(1), PropValue::BString(b"x".to_vec())][..],
            true
        )
    );
}

/// Release builds only: the debug binary takes minutes over 64 MiB. Run in release with
/// `cargo test --release -p rectilis-cli --test rewrite`.
#[cfg(unix)]
#[cfg_attr(
    debug_assertions,
    ignore = "slow without optimisation; run with --release"
)]
#[test]
fn peak_rss_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("flat64.oas");
    write_flat(&input, 64 << 20, false);
    let size = fs::metadata(&input).unwrap().len();
    assert!(size >= 64 << 20);
    let (_, report) = rewrite(dir.path(), &input, &[]);
    let peak = report["peak_rss_bytes"].as_u64().expect("peak RSS");
    if cfg!(target_os = "linux") {
        // Linux drops released pages of the mapping from the resident set, so the input is
        // resident only between two releases (up to 32 MiB) and the peak stays under the size of
        // the input: 40 MiB on a 65 MiB input. Reading the input again at END for its CRC brought
        // every page back (73 MiB). The peak is `VmHWM`, so the memory of this test process,
        // which the child's `ru_maxrss` included, is not counted (over 170 MiB with the other tests
        // running beside it).
        assert!(peak < 64 << 20, "peak RSS {peak} for {size} input");
    } else {
        // Weaker: macOS keeps clean pages of a mapping resident after `MADV_DONTNEED`, so the
        // peak grows with the input and can only be bounded as input plus 128 MiB.
        assert!(
            peak < size + (128 << 20),
            "peak RSS {peak} for {size} input"
        );
    }
    if let Some(anon) = report["rss_anon_bytes"].as_u64() {
        assert!(anon < 64 << 20, "anonymous RSS {anon}");
    }
}

/// A non-strict OASIS file of one cell whose single property is followed by `repeats` PROPERTY
/// records of the "repeat the last property" kind (record 29, one byte each), the name of the
/// property `name_len` characters long.
fn repeated_property_file(path: &Path, name_len: usize, repeats: usize) {
    let mut b = b"%SEMI-OASIS\r\n".to_vec();
    b.extend([1, 3, b'1', b'.', b'0', 0, 1, 0]);
    b.extend([0; 12]);
    b.extend([14, 1, b'A']);
    // PROPERTY with one value, an explicit name string and a value of type 8 (unsigned integer).
    b.extend([28, 0x14]);
    let mut len = name_len;
    while len >= 0x80 {
        b.push((len & 0x7f) as u8 | 0x80);
        len >>= 7;
    }
    b.push(len as u8);
    b.extend(std::iter::repeat_n(b'p', name_len));
    b.extend([8, 5]);
    b.extend(std::iter::repeat_n(29, repeats));
    // END, 256 bytes in all: record id, a 252 byte padding string (length in two bytes), and
    // validation scheme 0.
    b.extend([2, 0xFC, 1]);
    b.extend([0; 252]);
    b.push(0);
    fs::write(path, b).unwrap();
}

/// Cell properties stream to the writer as they are read: a file of repeat-property records, each
/// of which stands for a full copy of a 2,000 character property, does not grow the memory of
/// `rewrite` (before, every one was held until the next item: 2.1 GB for a 1 MB file).
#[cfg(unix)]
#[test]
fn a_run_of_repeated_cell_properties_streams() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("repeats.oas");
    repeated_property_file(&input, 2000, 400_000);
    let (bytes, report) = rewrite(dir.path(), &input, &["--memory-budget", "67108864"]);
    let peak = report["peak_rss_bytes"].as_u64().expect("peak RSS");
    assert!(peak < 96 << 20, "peak RSS {peak} for a 400 KB input");
    // The properties came through: the output streams back with all 400,001 on its one cell.
    let (mut stream, _) = OasisStream::open(&bytes, &ReadOptions::default()).unwrap();
    let mut props = 0u64;
    while let Some(item) = stream.next().unwrap() {
        if matches!(item, StreamItem::CellProperty(_)) {
            props += 1;
        }
    }
    assert_eq!(props, 400_001);
}

/// A non-strict file of 3 million implicit PROPSTRING records of no content, 6 MB. Held as name
/// tables they cost over 300 MB (1 GB at 5 million records); the tables are charged to the
/// budget, so `rewrite` stops once they pass a quarter of it.
#[cfg(unix)]
#[test]
fn name_tables_are_charged_to_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("names.oas");
    let mut b = b"%SEMI-OASIS\r\n".to_vec();
    b.extend([1, 3, b'1', b'.', b'0', 0, 1, 0]);
    b.extend([0; 12]);
    for _ in 0..3_000_000 {
        b.extend([9, 0]);
    }
    b.extend([2, 0xFC, 1]);
    b.extend([0; 252]);
    b.push(0);
    fs::write(&input, b).unwrap();
    let out = dir.path().join("names.out.oas");
    let run = rectilis(&[
        "--json",
        "--memory-budget",
        "67108864",
        "rewrite",
        "--strict",
        s(&input),
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    assert!(!out.exists(), "no output file is left behind");
}

#[cfg(unix)]
#[test]
fn hard_linked_output_is_refused_and_the_input_survives() {
    let dir = tempfile::tempdir().unwrap();
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let bytes = library_bytes(&case.library).unwrap();
    let input = dir.path().join("in.gds");
    fs::write(&input, &bytes).unwrap();
    let link = dir.path().join("link.oas");
    fs::hard_link(&input, &link).unwrap();
    let run = rectilis(&["rewrite", "--strict", s(&input), "-o", s(&link)]);
    assert_eq!(run.code, 1, "{}{}", run.stdout, run.stderr);
    assert_eq!(fs::read(&input).unwrap(), bytes);
    assert_eq!(fs::read(&link).unwrap(), bytes);
}

/// Every extension the rest of the command line reads as GDSII is refused as rewrite's output,
/// in any letter case, so OASIS bytes never go into a file named as GDSII.
#[test]
fn an_output_named_as_gdsii_is_refused_by_every_gdsii_extension() {
    let dir = tempfile::tempdir().unwrap();
    let case = cases().into_iter().find(|c| c.name == "aref_grid").unwrap();
    let input = dir.path().join("in.gds");
    fs::write(&input, library_bytes(&case.library).unwrap()).unwrap();
    for ext in ["gds", "gds2", "gdsii", "GDS2"] {
        let out = dir.path().join(format!("out.{ext}"));
        let run = rectilis(&["rewrite", "--strict", s(&input), "-o", s(&out)]);
        assert_eq!(run.code, 1, ".{ext}: {}{}", run.stdout, run.stderr);
        assert!(!out.exists(), ".{ext}: nothing is written");
    }
}

#[test]
fn failed_rewrite_leaves_no_partial_output() {
    let dir = tempfile::tempdir().unwrap();
    let case = cases()
        .into_iter()
        .find(|c| c.name == "duplicate_structure_names")
        .unwrap();
    let input = dir.path().join("dup.gds");
    fs::write(&input, library_bytes(&case.library).unwrap()).unwrap();
    let out = dir.path().join("dup.oas");
    let earlier = b"%SEMI-OASIS\r\nan earlier output";
    fs::write(&out, earlier).unwrap();
    let run = rectilis(&[
        "--overwrite",
        "rewrite",
        "--strict",
        s(&input),
        "-o",
        s(&out),
    ]);
    assert_eq!(run.code, 2, "{}{}", run.stdout, run.stderr);
    assert_eq!(fs::read(&out).unwrap(), earlier);
    let mut names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["dup.gds", "dup.oas"], "no temporary file is left");
}

/// The box of every cell the output's name tables carry, by cell name.
fn output_boxes(out: &[u8]) -> Vec<(String, Option<SBoundingBox>)> {
    let opts = ReadOptions::default();
    let features = probe(out, &opts).expect("probe");
    let tables = read_strict_tables(out, &features, &opts).expect("tables");
    tables.cell_bounding_boxes()
}

/// Asserts every defined cell of `out` has the box the index of `input` computes for it.
fn assert_boxes_match_index(label: &str, input: &Path, out: &[u8]) {
    let (index, _) = open_or_build(input, None, &IndexOptions::default(), &mut |_| {})
        .unwrap_or_else(|e| panic!("{label}: index: {e}"));
    let boxes = output_boxes(out);
    assert!(!boxes.is_empty(), "{label}: no cells");
    for (name, got) in &boxes {
        let id = index
            .cell_by_name(name)
            .unwrap_or_else(|| panic!("{label}: {name} not in the index"));
        let info = index.cell(id).expect("cell");
        let want = if info.ghost {
            None
        } else {
            Some(info.bbox.map_or(SBoundingBox::Empty, SBoundingBox::Known))
        };
        assert_eq!(*got, want, "{label}: cell {name}");
    }
}

#[test]
fn rewrite_bounding_boxes_match_index() {
    let dir = tempfile::tempdir().unwrap();
    for case in oasis_cases() {
        let bytes = oasis_bytes(&case).expect("serialise");
        let path = dir.path().join(format!("{}.oas", case.name));
        fs::write(&path, &bytes).unwrap();
        let (out, _) = rewrite(dir.path(), &path, &["--bounding-boxes"]);
        assert_boxes_match_index(case.name, &path, &out);

        let zipped = dir.path().join(format!("{}.oas.gz", case.name));
        fs::write(&zipped, gzip(&bytes)).unwrap();
        let (out, _) = rewrite(dir.path(), &zipped, &["--bounding-boxes"]);
        assert_boxes_match_index(case.name, &zipped, &out);
    }
    for case in cases() {
        if matches!(case.name, "strans_abs_flags" | "duplicate_structure_names") {
            continue;
        }
        let path = dir.path().join(format!("{}.gds", case.name));
        fs::write(&path, library_bytes(&case.library).expect("serialise")).unwrap();
        let (out, _) = rewrite(dir.path(), &path, &["--bounding-boxes"]);
        assert_boxes_match_index(case.name, &path, &out);
    }
}

#[test]
fn rewrite_without_flag_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    for case in oasis_cases() {
        let path = dir.path().join(format!("{}.oas", case.name));
        fs::write(&path, oasis_bytes(&case).expect("serialise")).unwrap();
        let (plain, _) = rewrite(dir.path(), &path, &[]);
        let features = probe(&plain, &ReadOptions::default()).unwrap();
        let tables = read_strict_tables(&plain, &features, &ReadOptions::default()).unwrap();
        // A fixture that carries no box in its own tables gets none, and no file property
        // announces boxes.
        let had = {
            let input = fs::read(&path).unwrap();
            parse_oasis(&input, &ReadOptions::default())
                .unwrap()
                .cells
                .iter()
                .any(|c| {
                    c.name_properties
                        .iter()
                        .any(|p| parse_s_bounding_box(p).is_some())
                })
        };
        if !had {
            assert!(
                tables
                    .cell_bounding_boxes()
                    .iter()
                    .all(|(_, b)| b.is_none()),
                "{}",
                case.name
            );
        }
        let lib = parse_oasis(&plain, &ReadOptions::default()).unwrap();
        assert!(
            lib.properties
                .iter()
                .all(|p| !matches!(&p.name, NameRef::Name(n) if n == "S_BOUNDING_BOXES_AVAILABLE")),
            "{}",
            case.name
        );
    }
}

#[test]
fn rewrite_and_gen_large_write_same_boxes() {
    use rectilis_fixtures::{LargeMode, LargeOptions, generate_large};
    let dir = tempfile::tempdir().unwrap();
    let case = cases()
        .into_iter()
        .find(|c| c.name == "deep_hierarchy")
        .expect("deep_hierarchy case");
    let seed = dir.path().join("seed.gds");
    fs::write(&seed, library_bytes(&case.library).expect("serialise")).unwrap();
    let generated = dir.path().join("large.oas");
    let opts = LargeOptions {
        target_bytes: 8 << 20,
        mode: LargeMode::Hierarchical,
        seed: 1,
        fill: false,
    };
    generate_large(&seed, &generated, &opts).expect("generate");
    // The rewrite replaces the generator's boxes with the index's own, so the two must agree
    // cell by cell.
    let (out, _) = rewrite(dir.path(), &generated, &["--bounding-boxes"]);
    let mut from_rewrite = output_boxes(&out);
    let mut from_generator = output_boxes(&fs::read(&generated).unwrap());
    from_rewrite.sort_by(|a, b| a.0.cmp(&b.0));
    from_generator.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(from_generator.iter().all(|(_, b)| b.is_some()));
    assert_eq!(from_rewrite, from_generator);
}

#[test]
fn bounding_boxes_keep_the_other_cell_name_properties() {
    use rectilis_oasis::{NameMode, OasisLibrary, Validation, WriteOptions, write_oasis};
    let cell = |name: &str, w: u64, props: Vec<Property>| OasisCell {
        name: name.to_string(),
        elements: vec![Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: Point::new(0, 0),
            width: w,
            height: 10,
            repetition: None,
            properties: vec![],
        })],
        properties: vec![],
        name_properties: props,
    };
    // A box the input carries is replaced, not repeated.
    let stale = rectilis_oasis::s_bounding_box(&SBoundingBox::Unknown);
    let library = OasisLibrary {
        version: "1.0".to_string(),
        unit: 1000.0,
        cells: vec![
            cell("A", 20, vec![prop("CELLNAME", 5, false), stale]),
            cell("B", 30, vec![]),
        ],
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let dir = tempfile::tempdir().unwrap();
    // Non-strict with numbered names: the CELLNAME records come before the cells.
    let options = WriteOptions {
        names: NameMode::ExplicitNumbers,
        strict: false,
        cblocks: false,
        validation: Validation::None,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let path = dir.path().join("numbered.oas");
    let mut bytes = Vec::new();
    write_oasis(&library, &options, &mut bytes).expect("write");
    fs::write(&path, bytes).unwrap();
    let (out, _) = rewrite(dir.path(), &path, &["--bounding-boxes"]);
    let lib = parse_oasis(&out, &ReadOptions::default()).unwrap();
    let a = &lib.cells[0].name_properties;
    assert!(a.contains(&prop("CELLNAME", 5, false)), "{a:?}");
    let boxes: Vec<_> = a.iter().filter_map(parse_s_bounding_box).collect();
    assert_eq!(boxes.len(), 1, "{a:?}");
    assert_ne!(boxes[0], SBoundingBox::Unknown);
    assert_boxes_match_index("numbered", &path, &out);
}
