// SPDX-License-Identifier: MIT OR Apache-2.0
//! Files of very many small cells that each place a shared leaf a few times: the spill blocks that
//! hold the placements are read back once per run of cells, not once per cell. The ignored test
//! times the 300,000-cell design the final review used.
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Boundary, Element as GdsElement, Library, Sref, Strans, Structure};
use rectilis_geom::Point;
use rectilis_index::build::{IndexOptions, Phase, spill_inflations};
use rectilis_index::open_or_build;
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, Placement, Rectangle, Validation, WriteOptions,
    write_oasis,
};

/// The counter is process-wide.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Gds,
    Strict,
    NonStrict,
}

/// The `k`-th pseudo-random coordinate of cell `c`.
fn spot(c: usize, k: usize) -> Point {
    let h = (c as u64 * 8 + k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    Point::new((h >> 40) as i64 % 100_000, (h >> 16) as i64 % 100_000)
}

fn gds_bytes(cells: usize, placements: usize) -> Vec<u8> {
    let rect = |w: i64| {
        GdsElement::Boundary(Boundary {
            layer: 1,
            datatype: 0,
            points: vec![
                Point::new(0, 0),
                Point::new(w, 0),
                Point::new(w, w),
                Point::new(0, w),
            ],
            properties: vec![],
        })
    };
    let mut structures = vec![Structure {
        name: "LEAF".into(),
        elements: vec![rect(100)],
    }];
    for c in 0..cells {
        let mut elements = vec![rect(50)];
        for k in 0..placements {
            elements.push(GdsElement::Sref(Sref {
                sname: "LEAF".into(),
                strans: Strans::default(),
                origin: spot(c, k),
                properties: vec![],
            }));
        }
        structures.push(Structure {
            name: format!("C{c:07}"),
            elements,
        });
    }
    library_bytes(&Library {
        name: "T".into(),
        user_units_per_dbu: 0.001,
        meters_per_dbu: 1e-9,
        structures,
    })
    .unwrap()
}

fn oasis_bytes(cells: usize, placements: usize, strict: bool) -> Vec<u8> {
    let rect = |w: u64| {
        Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: Point::new(0, 0),
            width: w,
            height: w,
            repetition: None,
            properties: vec![],
        })
    };
    let cell = |name: String, elements| Cell {
        name,
        elements,
        properties: vec![],
        name_properties: vec![],
    };
    let mut all = vec![cell("LEAF".into(), vec![rect(100)])];
    for c in 0..cells {
        let mut elements = vec![rect(50)];
        for k in 0..placements {
            elements.push(Element::Placement(Placement {
                cell: NameRef::Name("LEAF".into()),
                at: spot(c, k),
                flip: false,
                magnification: 1.0,
                angle_deg: 0.0,
                repetition: None,
                properties: vec![],
            }));
        }
        all.push(cell(format!("C{c:07}"), elements));
    }
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells: all,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let mut bytes = Vec::new();
    let options = WriteOptions {
        names: if strict {
            NameMode::ExplicitNumbers
        } else {
            NameMode::Inline
        },
        strict,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: strict,
        use_modal: false,
    };
    write_oasis(&lib, &options, &mut bytes).unwrap();
    bytes
}

fn source(kind: Kind, cells: usize, placements: usize, path: &Path) {
    let bytes = match kind {
        Kind::Gds => gds_bytes(cells, placements),
        Kind::Strict => oasis_bytes(cells, placements, true),
        Kind::NonStrict => oasis_bytes(cells, placements, false),
    };
    fs::write(path, bytes).unwrap();
}

/// Builds and returns the spill blocks inflated, the milliseconds it took and the milliseconds
/// of each phase.
fn build(kind: Kind, cells: usize, placements: usize) -> (u64, u128, Vec<(Phase, u64)>) {
    let dir = scratch();
    let src = dir.path().join("many.bin");
    source(kind, cells, placements, &src);
    build_file(kind, &src, cells, placements)
}

fn build_file(
    kind: Kind,
    src: &Path,
    cells: usize,
    placements: usize,
) -> (u64, u128, Vec<(Phase, u64)>) {
    let before = spill_inflations();
    let start = Instant::now();
    let (idx, report) = open_or_build(src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let ms = start.elapsed().as_millis();
    assert_eq!(idx.cell_count() as usize, cells + 1, "{kind:?}");
    assert_eq!(report.instances, (cells * placements) as u64, "{kind:?}");
    let _ = fs::remove_file(rectilis_index::store::index_path_for(src, None).unwrap());
    (spill_inflations() - before, ms, report.phase_ms)
}

/// Before the spill reader kept its last block, each cell inflated its block again in the
/// hierarchy phase and again in the instance phase: two inflations per cell.
#[test]
fn spill_blocks_are_not_inflated_once_per_cell() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let cells = 5_000;
    for kind in [Kind::NonStrict, Kind::Strict, Kind::Gds] {
        let (inflated, _, _) = build(kind, cells, 8);
        assert!(
            inflated < cells as u64 / 10,
            "{kind:?}: {inflated} blocks inflated for {cells} cells"
        );
    }
}

/// The design of the final review: 300,000 cells with 8 placements each. Run with
/// `cargo test --release -p rectilis-index --test many_cells -- --ignored --nocapture`. With
/// `RECTILIS_BENCH_DIR` set, the three sources are kept there (`many.gds`, `many.strict.oas`,
/// `many.oas`) so that another tool can load them.
#[test]
#[ignore = "a benchmark: minutes in debug, seconds in release"]
fn three_hundred_thousand_cells() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let keep = std::env::var_os("RECTILIS_BENCH_DIR").map(std::path::PathBuf::from);
    for (kind, name) in [
        (Kind::NonStrict, "many.oas"),
        (Kind::Strict, "many.strict.oas"),
        (Kind::Gds, "many.gds"),
    ] {
        let (inflated, ms, phases) = match &keep {
            Some(dir) => {
                fs::create_dir_all(dir).unwrap();
                let path = dir.join(name);
                source(kind, 300_000, 8, &path);
                build_file(kind, &path, 300_000, 8)
            }
            None => build(kind, 300_000, 8),
        };
        println!("{kind:?}: index build {ms} ms, {inflated} spill blocks inflated, {phases:?}");
    }
}
