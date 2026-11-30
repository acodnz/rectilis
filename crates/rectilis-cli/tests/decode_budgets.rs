// SPDX-License-Identifier: MIT OR Apache-2.0
//! What `rectilis render` does with layouts whose blocks decode to a lot: those that index at the
//! default budgets draw at them, the picture does not depend on the budget or the number of
//! workers, and the memory a render takes follows `--memory-budget`.
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use flate2::Compression;
use flate2::write::GzEncoder;
use rectilis_geom::Point;
use rectilis_oasis::{
    Cell, Element, NameMode, NameRef, OasisLibrary, OasisStreamWriter, Placement, Polygon,
    Rectangle, Repetition, StreamWriteOptions, Validation, WriteOptions, write_oasis,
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
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {} {}", self.stdout, self.stderr))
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

fn cell(name: &str, elements: Vec<Element>) -> Cell {
    Cell {
        name: name.into(),
        elements,
        properties: vec![],
        name_properties: vec![],
    }
}

fn write_cells(path: &Path, cells: Vec<Cell>) {
    let lib = OasisLibrary {
        version: "1.0".into(),
        unit: 1000.0,
        cells,
        layer_names: vec![],
        properties: vec![],
        name_table_properties: vec![],
        table_offsets: None,
        was_gzipped: false,
    };
    let opts = WriteOptions {
        names: NameMode::Inline,
        strict: false,
        cblocks: false,
        validation: Validation::Crc32,
        table_offsets_in_end: false,
        use_modal: false,
    };
    let mut bytes = Vec::new();
    write_oasis(&lib, &opts, &mut bytes).unwrap();
    fs::write(path, bytes).unwrap();
}

fn square() -> Cell {
    cell(
        "SQ",
        vec![Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: Point::new(0, 0),
            width: 2,
            height: 2,
            repetition: None,
            properties: vec![],
        })],
    )
}

fn place(name: &str, at: Point, repetition: Option<Repetition>) -> Element {
    Element::Placement(Placement {
        cell: NameRef::Name(name.into()),
        at,
        flip: false,
        magnification: 1.0,
        angle_deg: 0.0,
        repetition,
        properties: vec![],
    })
}

fn render(file: &Path, png: &Path, window: &str, width: &str, extra: &[&str]) -> Run {
    let mut args = vec!["--json", "--quiet"];
    args.extend_from_slice(extra);
    args.extend([
        "render",
        s(file),
        "--box",
        window,
        "--png",
        s(png),
        "--width",
        width,
    ]);
    rectilis(&args)
}

#[test]
fn layouts_that_index_at_the_default_budgets_draw_at_them() {
    let dir = tempfile::tempdir().unwrap();
    // (a) One placement with a repetition of 2,000,000 explicit offsets.
    let offsets: Vec<Point> = (0..2_000_000i64)
        .map(|i| Point::new(i * 4, (i % 7) * 4))
        .collect();
    let a = dir.path().join("a.oas");
    write_cells(
        &a,
        vec![
            square(),
            cell(
                "TOP",
                vec![place(
                    "SQ",
                    Point::new(0, 0),
                    Some(Repetition::Explicit { offsets }),
                )],
            ),
        ],
    );
    // (b) 64 placements of 32,000 offsets each, which share one instance block.
    let b = dir.path().join("b.oas");
    let elements = (0..64i64)
        .map(|k| {
            let offsets = (0..32_000i64).map(|i| Point::new(i * 4, i % 2)).collect();
            place(
                "SQ",
                Point::new(0, k * 8),
                Some(Repetition::Explicit { offsets }),
            )
        })
        .collect();
    write_cells(&b, vec![square(), cell("TOP", elements)]);
    // (c) 70,000 rectangles to tile the cell, and a polygon of a million vertices that takes 13
    // bytes each and 16 more once decoded.
    let c = dir.path().join("c.oas");
    let mut elements: Vec<Element> = (0..70_000i64)
        .map(|i| {
            Element::Rectangle(Rectangle {
                layer: 2,
                datatype: 0,
                at: Point::new((i % 300) * 10, (i / 300) * 10),
                width: 5,
                height: 5,
                repetition: None,
                properties: vec![],
            })
        })
        .collect();
    let points = (0..1_048_576i64)
        .map(|i| Point::new((i & 1) << 60, ((i >> 1) & 1) << 60))
        .collect();
    elements.push(Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    }));
    write_cells(&c, vec![cell("TOP", elements)]);

    for (name, file, window) in [
        ("a", &a, "0,0,8000000,28"),
        ("b", &b, "0,0,128000,512"),
        ("c", &c, "0,0,3000,2400"),
    ] {
        let png = dir.path().join(format!("{name}.png"));
        let run = render(file, &png, window, "512", &[]);
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        assert!(png.exists(), "{name}");
    }
}

/// A polygon of 1,024 vertices (16 KB of points) in a `side` by `side` grid.
fn circles(layer: u64, side: u64, step: i64) -> Element {
    let points = (0..1_024)
        .map(|i| {
            let a = f64::from(i) * std::f64::consts::TAU / 1_024.0;
            Point::new(
                (5_000.0 * a.cos()).round() as i64,
                (5_000.0 * a.sin()).round() as i64,
            )
        })
        .collect();
    Element::Polygon(Polygon {
        layer,
        datatype: 0,
        points,
        repetition: Some(Repetition::Grid {
            cols: side,
            rows: side,
            col_step: Point::new(step, 0),
            row_step: Point::new(0, step),
        }),
        properties: vec![],
    })
}

/// Two cells drawn over each other, each with the same polygons on layers 1 and 2: a picture whose
/// pixels depend on the order the layers arrive in.
fn stacked(path: &Path, side: u64) {
    let both = |name: &str| {
        cell(
            name,
            vec![circles(1, side, 20_000), circles(2, side, 20_000)],
        )
    };
    write_cells(
        path,
        vec![
            both("A"),
            both("B"),
            cell(
                "TOP",
                vec![
                    place("A", Point::new(0, 0), None),
                    place("B", Point::new(7_000, 3_000), None),
                ],
            ),
        ],
    );
}

#[test]
fn the_picture_does_not_depend_on_the_budget_when_a_query_sends_output_early() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("combs.oas");
    // 14 combs of 200,000 vertices, 3.2 MB of points each: 45 MB, over what a query holds
    // before it sends what it has, so it does so part way through, between layers 1 and 2.
    comb_file(&file, 14, 50_000, false);
    let mut pictures = Vec::new();
    for (name, budget) in [
        ("2g", "2147483648"),
        ("8g", "8589934592"),
        ("1g", "1073741824"),
    ] {
        let png = dir.path().join(format!("{name}.png"));
        let idx = dir.path().join(format!("{name}.rctidx"));
        let run = render(
            &file,
            &png,
            "0,0,200000,66667",
            "300",
            &["--memory-budget", budget, "--index", s(&idx)],
        );
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        assert_eq!(run.json()["bands"], 1);
        pictures.push((name, fs::read(&png).unwrap()));
    }
    for (name, bytes) in &pictures[1..] {
        assert!(*bytes == pictures[0].1, "{name} drew a different picture");
    }
}

#[test]
fn the_picture_does_not_depend_on_how_many_bands_the_budget_draws_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stacked.oas");
    stacked(&file, 8);
    let mut pictures = Vec::new();
    // 1,200 x 1,200 pixels is ten bands. A budget of 100 MiB leaves room for two at once (a band of this
    // layout, whose blocks are small, reserves about 36 MiB), 2 GiB for eight.
    for (name, budget, threads) in [
        ("tight-1", "104857600", "1"),
        ("tight-8", "104857600", "8"),
        ("roomy-1", "2147483648", "1"),
        ("roomy-8", "2147483648", "8"),
    ] {
        let png = dir.path().join(format!("{name}.png"));
        let idx = dir.path().join(format!("{name}.rctidx"));
        let run = render(
            &file,
            &png,
            "0,0,160000,160000",
            "1200",
            &[
                "--memory-budget",
                budget,
                "--threads",
                threads,
                "--index",
                s(&idx),
            ],
        );
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        let json = run.json();
        assert_eq!(json["bands"], 10, "{name}");
        pictures.push((
            name,
            json["workers"].as_u64().unwrap(),
            fs::read(&png).unwrap(),
        ));
    }
    // The tight budget drew two bands at a time at most, the roomy one more.
    assert!(pictures[1].1 <= 2, "{}", pictures[1].1);
    assert!(
        pictures[3].1 > pictures[1].1,
        "{} {}",
        pictures[3].1,
        pictures[1].1
    );
    for (name, _, bytes) in &pictures[1..] {
        assert!(*bytes == pictures[0].2, "{name} drew a different picture");
    }
}

#[test]
fn a_small_layout_renders_at_the_smallest_budget() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stacked.oas");
    stacked(&file, 2);
    let png = dir.path().join("out.png");
    let idx = dir.path().join("x.rctidx");
    // A band reserves what the index's blocks take, which for this is a few KB, and the 32 MiB of
    // output a query holds before it sends it.
    let run = render(
        &file,
        &png,
        "0,0,60000,60000",
        "256",
        &["--memory-budget", "67108864", "--index", s(&idx)],
    );
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
    assert!(png.exists());
}

#[test]
fn a_budget_with_no_room_for_one_band_is_a_usage_error_that_names_the_need() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("comb.oas.gz");
    // One polygon of 800,000 vertices: 12.8 MB decoded, 77 MB more to fill.
    comb_file(&file, 1, 200_000, true);
    let png = dir.path().join("out.png");
    let idx = dir.path().join("x.rctidx");
    let run = render(
        &file,
        &png,
        "0,0,800000,1100",
        "256",
        &["--memory-budget", "67108864", "--index", s(&idx)],
    );
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    // Under --json the error is on stdout.
    assert!(run.stdout.contains("--memory-budget"), "{}", run.stdout);
    assert!(!png.exists());
    let idx = dir.path().join("y.rctidx");
    let run = render(
        &file,
        &png,
        "0,0,800000,1100",
        "256",
        &["--memory-budget", "268435456", "--index", s(&idx)],
    );
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
}

/// Comb polygons of `teeth` teeth each (`4 * teeth` vertices) on layers 1 and 2 in turn, each a
/// little above the last so that they overlap; gzipped when `gz` is set, so that every cell is
/// tiled.
fn comb_file(path: &Path, polygons: u64, teeth: i64, gz: bool) {
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("COMB", &[]).unwrap();
    for j in 0..polygons {
        let mut points = Vec::with_capacity(4 * teeth as usize);
        for t in 0..teeth {
            let x = 4 * t;
            points.extend([
                Point::new(x, 0),
                Point::new(x, 1_000),
                Point::new(x + 2, 1_000),
                Point::new(x + 2, 0),
            ]);
        }
        // Each comb a little above the last, alternating layers.
        for p in &mut points {
            p.y += j as i64 * 10;
        }
        w.element(&Element::Polygon(Polygon {
            layer: 1 + j % 2,
            datatype: 0,
            points,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    w.end_cell().unwrap();
    let raw = w.finish().unwrap();
    if gz {
        let mut z = GzEncoder::new(fs::File::create(path).unwrap(), Compression::fast());
        z.write_all(&raw).unwrap();
        z.finish().unwrap();
    } else {
        fs::write(path, raw).unwrap();
    }
}

#[cfg(feature = "count-heap")]
/// What `--memory-budget` governs is the live heap, which `RECTILIS_COUNT_HEAP=1` has the render
/// report as `peak_heap_bytes` (the index build runs in the same process and is counted). The footprint
/// the operating system shows is more: the allocator keeps what it has freed, and the pages of the
/// files the process maps count too.
fn heap_peak(file: &Path, window: &str, budget: u64, dir: &Path) -> Option<u64> {
    let png = dir.join("heap.png");
    let idx = dir.join(format!("heap-{budget}.rctidx"));
    let _ = fs::remove_file(&idx);
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .env("RECTILIS_COUNT_HEAP", "1")
        .args([
            "--json",
            "--quiet",
            "--memory-budget",
            &budget.to_string(),
            "--index",
            s(&idx),
            "render",
            s(file),
            "--box",
            window,
            "--png",
            s(&png),
            "--width",
            "1024",
        ])
        .output()
        .expect("run rectilis");
    let json: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    if out.status.code() == Some(1) {
        // Refused for want of room, not drawn badly.
        assert!(
            json["error"].as_str().unwrap().contains("--memory-budget"),
            "{json}"
        );
        return None;
    }
    assert_eq!(out.status.code(), Some(0), "{json}");
    Some(json["peak_heap_bytes"].as_u64().expect("heap peak"))
}

/// Combs of 88,000 vertices (parts of 8 MiB that decode to over 100 MB) and of 300,000 (whose
/// fill takes the most) are drawn within the budget, or refused with a message naming it.
#[cfg(feature = "count-heap")]
#[test]
fn the_live_heap_of_a_render_stays_within_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let combs = dir.path().join("combs.oas.gz");
    comb_file(&combs, 60, 22_000, true);
    let stacked = dir.path().join("stacked.oas.gz");
    comb_file(&stacked, 12, 75_000, true);
    for (name, file, window) in [
        ("combs", &combs, "0,0,88000,2200"),
        ("stacked", &stacked, "0,0,300000,1200"),
    ] {
        let mut drew = 0;
        for budget in [128u64 << 20, 256 << 20] {
            match heap_peak(file, window, budget, dir.path()) {
                Some(peak) => {
                    eprintln!(
                        "{name}: {} MiB live heap at a budget of {} MiB",
                        peak >> 20,
                        budget >> 20
                    );
                    assert!(
                        peak <= budget,
                        "{name}: peak {peak} on a budget of {budget}"
                    );
                    drew += 1;
                }
                None => eprintln!("{name}: refused at {} MiB", budget >> 20),
            }
        }
        assert!(drew >= 1, "{name} drew at neither budget");
    }
}

/// `cells` placements of `child`, each with `offsets` explicit offsets, in a cell called `name`.
fn fill_cell(name: &str, child: &str, placements: i64, offsets: i64) -> Cell {
    let elements = (0..placements)
        .map(|k| {
            let list = (0..offsets).map(|i| Point::new(i * 1_000, i % 2)).collect();
            place(
                child,
                Point::new(0, k * 100_000),
                Some(Repetition::Explicit { offsets: list }),
            )
        })
        .collect();
    cell(name, elements)
}

#[test]
fn two_levels_of_explicit_repetitions_draw_at_the_default_budget() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("two.oas");
    write_cells(
        &file,
        vec![
            square(),
            fill_cell("MID", "SQ", 64, 32_000),
            fill_cell("TOP", "MID", 64, 32_000),
        ],
    );
    let png = dir.path().join("two.png");
    let run = render(
        &file,
        &png,
        "0,0,50,50",
        "128",
        &["--index", s(&dir.path().join("two.idx"))],
    );
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
    assert!(run.json()["shapes"].as_u64().unwrap() >= 1);
}

#[test]
fn a_chain_of_sixteen_million_offset_repetitions_draws_at_a_big_budget() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("chain.oas");
    let mut cells = vec![square()];
    let mut below = "SQ".to_string();
    for level in 0..16 {
        let name = format!("C{level}");
        let list = (0..1_000_000i64)
            .map(|i| Point::new(i * 1_000, 0))
            .collect();
        cells.push(cell(
            &name,
            vec![place(
                &below,
                Point::new(0, 0),
                Some(Repetition::Explicit { offsets: list }),
            )],
        ));
        below = name;
    }
    write_cells(&file, cells);
    let png = dir.path().join("chain.png");
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--memory-budget",
        "8589934592",
        "--index",
        s(&dir.path().join("chain.idx")),
        "render",
        s(&file),
        "--top",
        "C15",
        "--box",
        "0,0,500,500",
        "--png",
        s(&png),
        "--width",
        "128",
    ]);
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
    assert!(png.exists());
}

/// A comb of 1,500,000 vertices (13 bytes each decoded as 16, in a part of its own over what a
/// part may take) is tiled, drawn and clipped whether the file is gzipped or has enough shapes
/// to be tiled anyway.
#[test]
fn a_polygon_too_big_for_a_part_to_share_is_tiled_alone_and_clips_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("big.oas");
    let gz = dir.path().join("big.oas.gz");
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("TOP", &[]).unwrap();
    for i in 0..70_000i64 {
        w.element(&Element::Rectangle(Rectangle {
            layer: 2,
            datatype: 0,
            at: Point::new((i % 300) * 10, (i / 300) * 10 + 2_000),
            width: 5,
            height: 5,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    let mut points = Vec::new();
    for t in 0..375_000i64 {
        let x = 7 * t;
        points.extend([
            Point::new(x, 0),
            Point::new(x + 1, 1_000 + t % 97),
            Point::new(x + 3, 1_000),
            Point::new(x + 5, 3),
        ]);
    }
    w.element(&Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    }))
    .unwrap();
    w.end_cell().unwrap();
    let raw = w.finish().unwrap();
    fs::write(&plain, &raw).unwrap();
    let mut z = GzEncoder::new(fs::File::create(&gz).unwrap(), Compression::fast());
    z.write_all(&raw).unwrap();
    z.finish().unwrap();

    let mut clips = Vec::new();
    for (name, file) in [("plain", &plain), ("gz", &gz)] {
        let idx_path = dir.path().join(format!("{name}.rctidx"));
        let (idx, _) = rectilis_index::open_or_build(
            file,
            Some(&idx_path),
            &rectilis_index::build::IndexOptions::default(),
            &mut |_| {},
        )
        .unwrap();
        let top = idx.cell_by_name("TOP").unwrap();
        assert!(!idx.tiles(top).unwrap().is_empty(), "{name} was not tiled");
        assert!(idx.decode_needs().max_part_footprint > 24 << 20, "{name}");
        let png = dir.path().join(format!("{name}.png"));
        let run = render(
            file,
            &png,
            "0,0,2600000,3000",
            "512",
            &["--index", s(&idx_path)],
        );
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        let out = dir.path().join(format!("{name}.clip.oas"));
        let run = rectilis(&[
            "--json",
            "--quiet",
            "--index",
            s(&idx_path),
            "clip",
            s(file),
            "--box",
            "0,0,2600000,3000",
            "--out",
            s(&out),
        ]);
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        clips.push(fs::read(&out).unwrap());
    }
    assert!(clips[0] == clips[1], "the clip of the gzipped file differs");
}

/// Caravel, a layout of real size whose blocks are small, draws at the floor of the budget from an
/// index built at the default, and the picture is the one the default budget draws.
#[test]
fn caravel_draws_at_the_smallest_budget() {
    let gds = rectilis_fixtures::external_dir::external_fixtures_dir()
        .join("caravel_user_project/gds/user_proj_example.gds");
    if !gds.exists() {
        eprintln!("skipping: Caravel is not in the external fixtures directory");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let idx = dir.path().join("caravel.rctidx");
    let built = rectilis(&["--quiet", "--index", s(&idx), "index", s(&gds)]);
    assert_eq!(built.code, 0, "{}", built.stderr);
    let mut pictures = Vec::new();
    for (name, budget) in [("floor", "67108864"), ("default", "2147483648")] {
        let png = dir.path().join(format!("{name}.png"));
        let run = render(
            &gds,
            &png,
            "0,0,2800000,1760000",
            "1024",
            &["--memory-budget", budget, "--index", s(&idx)],
        );
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        pictures.push(fs::read(&png).unwrap());
    }
    assert!(
        pictures[0] == pictures[1],
        "the picture depends on the budget"
    );
}

/// A text with a string of 2,000,000 characters in a tile with 300,000 rectangles, gzipped so that
/// it is tiled: the string is copied for every text that names it, so the part's footprint says
/// so, and a render at the default budget decodes it.
#[test]
fn a_long_text_string_does_not_make_a_tiled_part_undecodable() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("text.oas.gz");
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("TOP", &[]).unwrap();
    for i in 0..300_000i64 {
        w.element(&Element::Rectangle(Rectangle {
            layer: 1,
            datatype: 0,
            at: Point::new((i % 600) * 10, (i / 600) * 10),
            width: 5,
            height: 5,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    w.element(&Element::Text(rectilis_oasis::Text {
        string: NameRef::Name("x".repeat(2_000_000)),
        layer: 3,
        texttype: 0,
        at: Point::new(5, 5),
        repetition: None,
        properties: vec![],
    }))
    .unwrap();
    w.end_cell().unwrap();
    let raw = w.finish().unwrap();
    let mut z = GzEncoder::new(fs::File::create(&file).unwrap(), Compression::fast());
    z.write_all(&raw).unwrap();
    z.finish().unwrap();
    let idx_path = dir.path().join("t.rctidx");
    let (idx, _) = rectilis_index::open_or_build(
        &file,
        Some(&idx_path),
        &rectilis_index::build::IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    assert!(idx.decode_needs().max_part_footprint >= 2_000_000);
    let png = dir.path().join("t.png");
    let run = render(
        &file,
        &png,
        "0,0,6000,5000",
        "256",
        &["--index", s(&idx_path)],
    );
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
}

/// Where a tile's parts end decides the order a query meets its records in, so the budget an
/// index was built with must not decide it: the same file indexed at 128 MiB and at 2 GiB draws
/// the same, with overlapping layers and more output than a query holds before it sends it.
#[test]
fn the_picture_does_not_depend_on_the_budget_the_index_was_built_with() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("combs.oas.gz");
    // 48 combs of 50,000 vertices on alternating layers, stacked: 38 MB of points. Small enough
    // to share a part of 8 MiB, big enough to have a part of 1 MiB each.
    comb_file(&file, 48, 12_500, true);
    let mut pictures = Vec::new();
    for (name, build) in [("128m", "134217728"), ("2g", "2147483648")] {
        let idx = dir.path().join(format!("{name}.rctidx"));
        let built = rectilis(&[
            "--quiet",
            "--memory-budget",
            build,
            "--index",
            s(&idx),
            "index",
            s(&file),
        ]);
        assert_eq!(built.code, 0, "{name}: {}", built.stderr);
        let png = dir.path().join(format!("{name}.png"));
        let run = render(
            &file,
            &png,
            "0,0,50000,5000",
            "512",
            &["--memory-budget", "536870912", "--index", s(&idx)],
        );
        assert_eq!(run.code, 0, "{name}: {} {}", run.stdout, run.stderr);
        pictures.push(fs::read(&png).unwrap());
    }
    assert!(
        pictures[0] == pictures[1],
        "the build budget changed the picture"
    );
}

#[cfg(feature = "count-heap")]
/// Renders with the live heap counted; `Some(peak)` when it drew, `None` when it was refused with
/// a usage error that names the memory budget.
fn heap_of_render(file: &Path, idx: &Path, window: &str, budget: u64, dir: &Path) -> Option<u64> {
    let png = dir.join(format!("heap-{budget}.png"));
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .env("RECTILIS_COUNT_HEAP", "1")
        .args([
            "--json",
            "--quiet",
            "--memory-budget",
            &budget.to_string(),
            "--index",
            s(idx),
            "render",
            s(file),
            "--box",
            window,
            "--png",
            s(&png),
            "--width",
            "512",
        ])
        .output()
        .expect("run rectilis");
    let json: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    if out.status.code() == Some(1) {
        assert!(
            json["error"].as_str().unwrap().contains("--memory-budget"),
            "{json}"
        );
        return None;
    }
    assert_eq!(out.status.code(), Some(0), "{json}");
    Some(json["peak_heap_bytes"].as_u64().expect("heap peak"))
}

/// A cell that is not tiled is read from the source, and its polygons can be as big as the source
/// allows: the build records the biggest, and a render reserves for it or is refused.
#[cfg(feature = "count-heap")]
#[test]
fn an_untiled_polygon_is_reserved_for_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    for (teeth, name) in [(750_000i64, "3m"), (250_000, "1m")] {
        let file = dir.path().join(format!("{name}.oas"));
        comb_file(&file, 1, teeth, false);
        let idx = dir.path().join(format!("{name}.rctidx"));
        let built = rectilis(&["--quiet", "--index", s(&idx), "index", s(&file)]);
        assert_eq!(built.code, 0, "{name}: {}", built.stderr);
        let window = format!("0,0,{},1100", 4 * teeth);
        let mut drew = false;
        for budget in [128u64 << 20, 256 << 20, 2048 << 20] {
            match heap_of_render(&file, &idx, &window, budget, dir.path()) {
                Some(peak) => {
                    assert!(
                        peak <= budget,
                        "{name}: {peak} of heap on a budget of {budget}"
                    );
                    drew = true;
                }
                None => assert!(!drew, "{name}: refused at {budget} after drawing at less"),
            }
        }
        assert!(drew, "{name} was refused at every budget");
        // 3,000,000 vertices take far more than 256 MiB to fill; they are refused up front.
        if name == "3m" {
            assert!(heap_of_render(&file, &idx, &window, 256 << 20, dir.path()).is_none());
        }
    }
}

/// Eight levels of 600,000-offset repetitions hold 77 MB of instance blocks at once, over what a
/// small budget allows; render and clip say so before they start.
#[test]
fn a_walk_that_holds_more_than_the_budget_allows_is_refused_up_front() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("deep.oas");
    let mut cells = vec![square()];
    let mut below = "SQ".to_string();
    for level in 0..8 {
        let name = format!("C{level}");
        let list = (0..600_000i64).map(|i| Point::new(i * 1_000, 0)).collect();
        cells.push(cell(
            &name,
            vec![place(
                &below,
                Point::new(0, 0),
                Some(Repetition::Explicit { offsets: list }),
            )],
        ));
        below = name;
    }
    write_cells(&file, cells);
    let idx = dir.path().join("deep.rctidx");
    let built = rectilis(&["--quiet", "--index", s(&idx), "index", s(&file)]);
    assert_eq!(built.code, 0, "{}", built.stderr);
    let png = dir.path().join("deep.png");
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--memory-budget",
        "134217728",
        "--index",
        s(&idx),
        "render",
        s(&file),
        "--top",
        "C7",
        "--box",
        "0,0,500,500",
        "--png",
        s(&png),
        "--width",
        "64",
    ]);
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    assert!(run.stdout.contains("instance blocks"), "{}", run.stdout);
    assert!(!png.exists());
    // The limit is data as well as prose: what the budget allows and what the walk needs.
    let json: Value = serde_json::from_str(&run.stdout).expect("JSON");
    assert_eq!(json["code"], "held_over_budget", "{json}");
    assert_eq!(json["exit_code"], 1, "{json}");
    assert_eq!(json["limit"]["name"], "held_bytes", "{json}");
    let (limit, need) = (
        json["limit"]["limit"].as_u64().expect("a limit"),
        json["limit"]["need"].as_u64().expect("a need"),
    );
    assert_eq!(limit, 64 << 20, "{json}");
    assert!(need > limit, "{json}");
    assert_eq!(json["limit"]["need_at_least"], false, "{json}");
    let said = json["error"].as_str().unwrap();
    assert!(
        said.contains(&need.to_string()) && said.contains(&limit.to_string()),
        "{said}"
    );
    let out = dir.path().join("deep.clip.oas");
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--memory-budget",
        "134217728",
        "--index",
        s(&idx),
        "clip",
        s(&file),
        "--top",
        "C7",
        "--box",
        "0,0,500,500",
        "--out",
        s(&out),
    ]);
    assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
    assert!(run.stdout.contains("instance blocks"), "{}", run.stdout);
    // With room for it, it draws.
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--memory-budget",
        "2147483648",
        "--index",
        s(&idx),
        "render",
        s(&file),
        "--top",
        "C7",
        "--box",
        "0,0,500,500",
        "--png",
        s(&png),
        "--width",
        "64",
    ]);
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
}

/// A cell with enough shapes to tile and a 2,000,000-vertex polygon whose every vertex moves both
/// coordinates by about 2^60 (36 MB raw, over what any part holds) is left untiled and read from
/// the source; a render reserves for it as for any untiled cell, or is refused.
#[cfg(feature = "count-heap")]
#[test]
fn a_cell_left_untiled_by_an_oversize_record_is_reserved_for_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("oversize.oas");
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    w.begin_cell("TOP", &[]).unwrap();
    for i in 0..70_000i64 {
        w.element(&Element::Rectangle(Rectangle {
            layer: 2,
            datatype: 0,
            at: Point::new((i % 300) * 10, (i / 300) * 10),
            width: 5,
            height: 5,
            repetition: None,
            properties: vec![],
        }))
        .unwrap();
    }
    let points = (0..2_000_000i64)
        .map(|i| Point::new((i & 1) << 60, ((i & 1) << 59) | (((i >> 1) & 1) << 60)))
        .collect();
    w.element(&Element::Polygon(Polygon {
        layer: 1,
        datatype: 0,
        points,
        repetition: None,
        properties: vec![],
    }))
    .unwrap();
    w.end_cell().unwrap();
    fs::write(&file, w.finish().unwrap()).unwrap();
    let idx = dir.path().join("oversize.rctidx");
    let built = rectilis(&["--json", "--quiet", "--index", s(&idx), "index", s(&file)]);
    assert_eq!(built.code, 0, "{}", built.stderr);
    assert_eq!(
        built.json()["untiled_oversize_cells"],
        serde_json::json!(["TOP"])
    );
    let window = "0,0,3000,2400";
    let mut drew = false;
    for budget in [128u64 << 20, 256 << 20, 2048 << 20] {
        match heap_of_render(&file, &idx, window, budget, dir.path()) {
            Some(peak) => {
                assert!(peak <= budget, "{peak} of heap on a budget of {budget}");
                drew = true;
            }
            None => assert!(!drew, "refused at {budget} after drawing at less"),
        }
    }
    assert!(drew, "refused at every budget");
}

/// The instance blocks a walk holds are those below the top it starts from: sixteen levels of
/// 1,000,000-offset repetitions hold 256 MB from the top, more than any budget allows, but one
/// level from the bottom holds 16 MB, which the default budget allows.
#[cfg_attr(
    debug_assertions,
    ignore = "slow without optimisation; run with --release"
)]
#[test]
fn only_the_chain_below_the_top_counts_against_the_held_budget() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("chain.oas");
    let mut w =
        OasisStreamWriter::new(Vec::new(), "1.0", 1000.0, StreamWriteOptions::default()).unwrap();
    let sq = square();
    w.begin_cell(&sq.name, &[]).unwrap();
    for e in &sq.elements {
        w.element(e).unwrap();
    }
    w.end_cell().unwrap();
    let mut below = "SQ".to_string();
    for level in (0..16).rev() {
        let name = format!("C{level}");
        let offsets = (0..1_000_000i64)
            .map(|i| Point::new(i * 1_000, 0))
            .collect();
        w.begin_cell(&name, &[]).unwrap();
        w.element(&place(
            &below,
            Point::new(0, 0),
            Some(Repetition::Explicit { offsets }),
        ))
        .unwrap();
        w.end_cell().unwrap();
        below = name;
    }
    fs::write(&file, w.finish().unwrap()).unwrap();
    let idx = dir.path().join("chain.rctidx");
    let built = rectilis(&["--quiet", "--index", s(&idx), "index", s(&file)]);
    assert_eq!(built.code, 0, "{}", built.stderr);
    let png = dir.path().join("chain.png");
    let out = dir.path().join("chain.clip.oas");
    let draw = |top: &str, budget: &[&str]| {
        let mut args = vec!["--json", "--quiet"];
        args.extend_from_slice(budget);
        args.extend([
            "--index",
            s(&idx),
            "render",
            s(&file),
            "--top",
            top,
            "--box",
            "0,0,500,500",
            "--png",
            s(&png),
            "--width",
            "64",
        ]);
        rectilis(&args)
    };
    let clip = |top: &str, budget: &[&str]| {
        let mut args = vec!["--json", "--quiet"];
        args.extend_from_slice(budget);
        args.extend([
            "--index",
            s(&idx),
            "clip",
            s(&file),
            "--top",
            top,
            "--box",
            "0,0,500,500",
            "--out",
            s(&out),
        ]);
        rectilis(&args)
    };
    // One level, at the default budget.
    let run = draw("C15", &[]);
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
    let run = clip("C15", &[]);
    assert_eq!(run.code, 0, "{} {}", run.stdout, run.stderr);
    assert_eq!(run.json()["shapes"], 1, "{}", run.stdout);
    // All sixteen, refused even at 2 GiB, before anything is drawn or written.
    fs::remove_file(&png).unwrap();
    fs::remove_file(&out).unwrap();
    for run in [
        draw("C0", &["--memory-budget", "2147483648"]),
        clip("C0", &["--memory-budget", "2147483648"]),
    ] {
        assert_eq!(run.code, 1, "{} {}", run.stdout, run.stderr);
        assert!(run.stdout.contains("instance blocks"), "{}", run.stdout);
    }
    assert!(!png.exists() && !out.exists());
}
