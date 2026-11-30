// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis render`: PNG size, pixels, level of detail, layer filter and the empty window.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Aref, Boundary, Element, Library, Sref, Strans, Structure};
use rectilis_geom::Point;
use serde_json::Value;
use tiny_skia::Pixmap;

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

fn p(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

fn rect(layer: u16, x1: i64, y1: i64, x2: i64, y2: i64) -> Element {
    Element::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![p(x1, y1), p(x2, y1), p(x2, y2), p(x1, y2)],
        properties: vec![],
    })
}

fn write_library(dir: &Path, name: &str, structures: Vec<Structure>) -> PathBuf {
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures,
    };
    let path = dir.join(name);
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

fn top(elements: Vec<Element>) -> Structure {
    Structure {
        name: "TOP".to_string(),
        elements,
    }
}

/// One 100 x 100 square at the origin of a 200 x 200 layout (a second square pins the extent).
fn square(dir: &Path) -> PathBuf {
    write_library(
        dir,
        "square.gds",
        vec![top(vec![
            rect(1, 0, 0, 100, 100),
            rect(2, 195, 195, 200, 200),
        ])],
    )
}

fn pixel(png: &Path, x: u32, y: u32) -> [u8; 4] {
    let pixmap = Pixmap::decode_png(&fs::read(png).expect("read png")).expect("decode png");
    let c = pixmap.pixel(x, y).expect("pixel in range");
    [c.red(), c.green(), c.blue(), c.alpha()]
}

#[test]
fn renders_png_of_expected_size() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "320",
        "--height",
        "240",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let bytes = fs::read(&png).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), 320);
    assert_eq!(u32::from_be_bytes(bytes[20..24].try_into().unwrap()), 240);
    let json = run.json();
    assert_eq!(json["width"], 320);
    assert_eq!(json["height"], 240);
}

#[test]
fn height_defaults_to_the_box_aspect() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,200,100",
        "--png",
        s(&png),
        "--width",
        "400",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["height"], 200);
}

#[test]
fn filled_pixels_match_rectangle() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "200",
        "--layers",
        "1/0",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let json = run.json();
    assert_eq!(json["shapes"], 1);
    // The square covers the lower left quadrant, so the image's lower left (y runs down).
    let colour = json["legend"][0]["colour"].as_str().unwrap();
    let want: Vec<u8> = (0..3)
        .map(|i| u8::from_str_radix(&colour[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let centre = pixel(&png, 50, 150);
    for i in 0..3 {
        let expected = (f64::from(want[i]) * 0.6).round() as i32;
        assert!(
            (i32::from(centre[i]) - expected).abs() <= 2,
            "channel {i}: {centre:?} vs {want:?}"
        );
    }
    assert_eq!(pixel(&png, 190, 10), [0, 0, 0, 255], "upper right corner");
    assert_eq!(pixel(&png, 150, 50), [0, 0, 0, 255], "outside the square");
}

#[test]
fn background_colour_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "20",
        "--background",
        "#ff8000",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(pixel(&png, 15, 5), [0xff, 0x80, 0x00, 255]);
}

#[test]
fn lod_summarises_dense_fill() {
    let dir = tempfile::tempdir().unwrap();
    // 1,000 x 1,000 one-unit squares at a pitch of two: a tile of 100 x 100 squares, ten by ten.
    let tile = Structure {
        name: "TILE".to_string(),
        elements: (0..100)
            .flat_map(|i| (0..100).map(move |j| rect(1, 2 * i, 2 * j, 2 * i + 1, 2 * j + 1)))
            .collect(),
    };
    let grid = Element::Aref(Aref {
        sname: "TILE".to_string(),
        strans: Strans::default(),
        cols: 10,
        rows: 10,
        origin: p(0, 0),
        col_point: p(2_000, 0),
        row_point: p(0, 2_000),
        properties: vec![],
    });
    let gds = write_library(dir.path(), "dense.gds", vec![tile, top(vec![grid])]);
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,2000,2000",
        "--png",
        s(&png),
        "--width",
        "100",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let json = run.json();
    // A tile of ten pixels is drawn from its cell's raster: grids, not densities.
    let drawn =
        json["densities"].as_u64().unwrap() + json["lod"]["coverage_grids"].as_u64().unwrap();
    assert!(drawn > 0, "{json}");
    assert_eq!(json["shapes"], 0, "{json}");
    assert_ne!(pixel(&png, 50, 50), [0, 0, 0, 255], "the fill is drawn");
}

#[test]
fn layer_filter_hides_layer() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "200",
        "--layers",
        "2/0",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["shapes"], 1);
    assert_eq!(pixel(&png, 50, 150), [0, 0, 0, 255], "layer 1 is hidden");
}

#[test]
fn empty_box_is_a_background_image() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "5000,5000,5100,5100",
        "--png",
        s(&png),
        "--width",
        "50",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let json = run.json();
    assert_eq!(json["shapes"], 0);
    assert_eq!(json["densities"], 0);
    assert_eq!(pixel(&png, 25, 25), [0, 0, 0, 255]);
}

#[test]
fn legend_lists_layers_with_colours() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "20",
    ]);
    let json = run.json();
    let legend = json["legend"].as_array().unwrap();
    assert_eq!(legend.len(), 2);
    assert_eq!(legend[0]["layer"], 1);
    assert_ne!(legend[0]["colour"], legend[1]["colour"]);
}

#[test]
fn usage_errors() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let no_box = rectilis(&["render", s(&gds), "--png", s(&png)]);
    assert_eq!(no_box.code, 1);
    assert!(no_box.stderr.contains("--box"), "{}", no_box.stderr);
    let no_png = rectilis(&["render", s(&gds), "--box", "0,0,10,10"]);
    assert_eq!(no_png.code, 1);
    assert!(no_png.stderr.contains("--png"), "{}", no_png.stderr);
    let same = rectilis(&["render", s(&gds), "--box", "0,0,10,10", "--png", s(&gds)]);
    assert_eq!(same.code, 1);
    assert!(same.stderr.contains("is the layout"), "{}", same.stderr);
    let zero = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,10,10",
        "--png",
        s(&png),
        "--width",
        "0",
    ]);
    assert_eq!(zero.code, 1);
    assert!(!png.exists());
}

fn huge_square(dir: &Path) -> PathBuf {
    write_library(
        dir,
        "huge.gds",
        vec![top(vec![rect(
            2, -3_000_000, -3_000_000, 3_000_000, 3_000_000,
        )])],
    )
}

#[test]
fn array_of_small_cells_is_filled() {
    let dir = tempfile::tempdir().unwrap();
    let unit = Structure {
        name: "UNIT".to_string(),
        elements: vec![rect(1, 0, 0, 1, 1)],
    };
    let grid = Element::Aref(Aref {
        sname: "UNIT".to_string(),
        strans: Strans::default(),
        cols: 1_000,
        rows: 1_000,
        origin: p(0, 0),
        col_point: p(2_000, 0),
        row_point: p(0, 2_000),
        properties: vec![],
    });
    let gds = write_library(dir.path(), "array.gds", vec![unit, top(vec![grid])]);
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,2000,2000",
        "--png",
        s(&png),
        "--width",
        "100",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.json()["cell_boxes"].as_u64().unwrap() > 0);
    for (x, y) in [(50, 50), (10, 90), (90, 10)] {
        let px = pixel(&png, x, y);
        assert!(px[0] > 20 && px[1] > 20, "({x}, {y}) is background: {px:?}");
    }
}

#[test]
fn large_polygon_in_a_tiny_window_is_drawn() {
    let dir = tempfile::tempdir().unwrap();
    let gds = huge_square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,10,10",
        "--png",
        s(&png),
        "--width",
        "4096",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_ne!(pixel(&png, 2_000, 2_000), [0, 0, 0, 255]);
    assert_ne!(pixel(&png, 0, 0), [0, 0, 0, 255]);
    assert_ne!(pixel(&png, 4_095, 4_095), [0, 0, 0, 255]);
}

#[test]
fn extreme_windows_do_not_panic() {
    let dir = tempfile::tempdir().unwrap();
    let gds = huge_square(dir.path());
    let png = dir.path().join("out.png");
    let cases: [&[&str]; 2] = [
        &["--box", "0,0,10,10", "--width", "8000"],
        &[
            "--box",
            "0,0,1,1000000",
            "--width",
            "1024",
            "--height",
            "20000",
        ],
    ];
    for args in cases {
        let mut full = vec!["render", s(&gds), "--png", s(&png)];
        full.extend_from_slice(args);
        let run = rectilis(&full);
        assert_eq!(run.code, 0, "{args:?}: {}", run.stderr);
        assert!(!run.stderr.contains("panicked"), "{}", run.stderr);
    }
    assert_ne!(pixel(&png, 0, 10_000), [0, 0, 0, 255]);
}

#[test]
fn image_over_the_memory_budget_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    // 64 MiB budget: a 3,000 x 3,000 pixmap is 36 MB, but with the encoder's copy it is 72 MB.
    let run = rectilis(&[
        "--memory-budget",
        "67108864",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "3000",
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stderr.contains("memory budget"), "{}", run.stderr);
    assert!(!png.exists());
    // A band of the query reserves the output it holds before it sends it (32 MiB) with the rest,
    // so the 2,000 pixel picture, which is 32 MB itself, needs 256 MiB.
    let fits = rectilis(&[
        "--memory-budget",
        "268435456",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--width",
        "2000",
    ]);
    assert_eq!(fits.code, 0, "{}", fits.stderr);
}

#[test]
fn several_tops_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let other = Structure {
        name: "OTHER".to_string(),
        elements: vec![rect(1, 0, 0, 10, 10)],
    };
    let gds = write_library(
        dir.path(),
        "two.gds",
        vec![top(vec![rect(1, 0, 0, 5, 5)]), other],
    );
    let png = dir.path().join("out.png");
    let run = rectilis(&["render", s(&gds), "--box", "0,0,10,10", "--png", s(&png)]);
    assert_eq!(run.code, 1);
    assert!(
        run.stderr.contains("TOP") && run.stderr.contains("OTHER"),
        "{}",
        run.stderr
    );
}

#[test]
fn diagonal_edge_stays_straight_at_high_zoom() {
    let dir = tempfile::tempdir().unwrap();
    // The edge from (-90, 50) to (110, -50) is x + 2y = 10; the polygon lies below it.
    let triangle = Element::Boundary(Boundary {
        layer: 1,
        datatype: 0,
        points: vec![p(-90, 50), p(110, -50), p(-90, -50)],
        properties: vec![],
    });
    let gds = write_library(dir.path(), "diagonal.gds", vec![top(vec![triangle])]);
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,10,10",
        "--png",
        s(&png),
        "--width",
        "1000",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    // Image y runs down: the edge is at Y = (X + 1000) / 2, and the polygon is the part below it.
    for x in [200u32, 500, 800] {
        let edge = (x + 1000) / 2;
        assert_eq!(
            pixel(&png, x, edge - 50),
            [0, 0, 0, 255],
            "above the edge at x={x}"
        );
        assert_ne!(
            pixel(&png, x, edge + 50),
            [0, 0, 0, 255],
            "below the edge at x={x}"
        );
    }
}

#[test]
fn png_may_not_overwrite_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let sidecar = dir.path().join("square.gds.rctidx");
    for name in [
        "square.gds.rctidx",
        "square.gds.rctidx.lock",
        "square.gds.rctidx.verified",
    ] {
        let run = rectilis(&[
            "render",
            s(&gds),
            "--box",
            "0,0,10,10",
            "--png",
            s(&dir.path().join(name)),
        ]);
        assert_eq!(run.code, 1, "{name}: {}", run.stderr);
        assert!(run.stderr.contains("index"), "{name}: {}", run.stderr);
    }
    let custom = dir.path().join("mine.idx");
    let run = rectilis(&[
        "--index",
        s(&custom),
        "render",
        s(&gds),
        "--box",
        "0,0,10,10",
        "--png",
        s(&custom),
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(!sidecar.exists() && !custom.exists());
}

#[test]
fn too_tall_an_auto_height_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,1,1000000",
        "--png",
        s(&png),
        "--width",
        "1024",
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stderr.contains("--height"), "{}", run.stderr);
    assert!(!png.exists());
}

/// 70 x 70 single placements of a 2 x 2 square at a pitch of 3: 4,900 instance records, which the
/// index holds as 77 blocks under an R-tree.
fn lattice(dir: &Path) -> PathBuf {
    let unit = Structure {
        name: "UNIT".to_string(),
        elements: vec![rect(1, 0, 0, 2, 2)],
    };
    let placements: Vec<Element> = (0..70)
        .flat_map(|i| {
            (0..70).map(move |j| {
                Element::Sref(Sref {
                    sname: "UNIT".to_string(),
                    origin: p(3 * i, 3 * j),
                    strans: Strans::default(),
                    properties: vec![],
                })
            })
        })
        .collect();
    write_library(dir, "lattice.gds", vec![unit, top(placements)])
}

#[test]
fn a_lattice_seen_from_afar_is_drawn_from_tree_nodes_without_reading_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let gds = lattice(dir.path());
    let png = dir.path().join("out.png");
    // 209 units across 20 pixels: a leaf node of 64 placements is about 2 pixels.
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,209,209",
        "--png",
        s(&png),
        "--width",
        "20",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let json = run.json();
    let lod = &json["lod"];
    assert!(lod["nodes_summarised"].as_u64().unwrap() > 0, "{json}");
    // Most nodes are under four pixels; the odd one stretched by the Hilbert order is read.
    assert!(lod["instance_blocks_read"].as_u64().unwrap() <= 4, "{json}");
    assert_eq!(json["shapes"], 0, "{json}");
    // The squares fill 4/9 of the lattice, which the picture shows as a grey veil.
    for (x, y) in [(2, 2), (10, 10), (17, 3)] {
        let px = pixel(&png, x, y);
        assert!(px[0] > 20 && px[1] > 20, "({x}, {y}): {px:?}");
    }
}

#[test]
fn the_same_lattice_close_up_is_drawn_square_by_square() {
    let dir = tempfile::tempdir().unwrap();
    let gds = lattice(dir.path());
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,30,30",
        "--png",
        s(&png),
        "--width",
        "300",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let json = run.json();
    assert_eq!(json["lod"]["nodes_summarised"], 0, "{json}");
    // Squares at 0, 3, ... 30 in each direction; the ones at 30 touch the window's edge.
    assert_eq!(json["shapes"], 121, "{json}");
    // Inside a square, and in the gap between squares.
    assert_ne!(pixel(&png, 10, 289), [0, 0, 0, 255]);
    assert_eq!(pixel(&png, 25, 275), [0, 0, 0, 255]);
}

#[test]
fn full_coverage_composites_at_the_fill_strength() {
    let dir = tempfile::tempdir().unwrap();
    // 100 x 100 unit squares that touch, in a tile: coverage 1 everywhere inside it. Tiles are
    // placed every 200, leaving a 100 gap.
    let tile = Structure {
        name: "TILE".to_string(),
        elements: (0..100)
            .flat_map(|i| (0..100).map(move |j| rect(1, i, j, i + 1, j + 1)))
            .collect(),
    };
    let grid = Element::Aref(Aref {
        sname: "TILE".to_string(),
        strans: Strans::default(),
        cols: 4,
        rows: 4,
        origin: p(0, 0),
        col_point: p(800, 0),
        row_point: p(0, 800),
        properties: vec![],
    });
    let gds = write_library(dir.path(), "full.gds", vec![tile, top(vec![grid])]);
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,400,400",
        "--png",
        s(&png),
        "--width",
        "40",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    // Layer 1 is the first in the palette, e6194b, at 60 %: 138, 15, 45. A tile covers 10 pixels
    // a side from the lower left, so pixel (5, 35) is inside the first.
    let px = pixel(&png, 5, 35);
    assert!(
        px[0].abs_diff(138) <= 2 && px[1].abs_diff(15) <= 2 && px[2].abs_diff(45) <= 2,
        "{px:?}"
    );
    assert_eq!(pixel(&png, 15, 25), [0, 0, 0, 255], "the gap between tiles");
}

#[test]
fn a_render_whose_summaries_do_not_fit_the_budget_is_refused_not_degraded() {
    let dir = tempfile::tempdir().unwrap();
    let unit = Structure {
        name: "UNIT".to_string(),
        elements: vec![rect(1, 0, 0, 1, 1)],
    };
    let grid = Element::Aref(Aref {
        sname: "UNIT".to_string(),
        strans: Strans::default(),
        cols: 1_000,
        rows: 1_000,
        origin: p(0, 0),
        col_point: p(2_000_000, 0),
        row_point: p(0, 2_000_000),
        properties: vec![],
    });
    let gds = write_library(dir.path(), "array.gds", vec![unit, top(vec![grid])]);
    let png = dir.path().join("out.png");
    // A 2,890 pixel square is 66.8 MB to draw and encode, leaving about 290 KB of the smallest
    // budget (64 MiB); the one box over the window touches 8,100 coverage tiles of 4 KiB.
    let tight = rectilis(&[
        "--json",
        "--memory-budget",
        "67108864",
        "render",
        s(&gds),
        "--box",
        "0,0,2000,2000",
        "--png",
        s(&png),
        "--width",
        "2890",
    ]);
    assert_eq!(tight.code, 1, "{}", tight.stderr);
    let json = tight.json();
    assert!(
        json["error"].as_str().unwrap().contains("--memory-budget"),
        "{json}"
    );
    // The refusal says by how much, so a caller can raise the budget without reading the message.
    assert_eq!(json["code"], "memory_budget_too_small", "{json}");
    let limit = &json["limit"];
    let (room, need) = (limit["limit"].as_u64(), limit["need"].as_u64());
    assert!(need > room, "{json}");
    assert!(limit["suggested"].as_u64() > Some(67108864), "{json}");
    assert_eq!(limit["name"], "band_bytes", "{json}");
    assert!(!png.exists());
    let roomy = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,2000,2000",
        "--png",
        s(&png),
        "--width",
        "2890",
    ]);
    assert_eq!(roomy.code, 0, "{}", roomy.stderr);
}

// ---------------------------------------------------------------------------------------
// Work that follows the pixels: tiles drawn from fine grids, cells from their rasters and small
// polygons accumulated, so what goes through the rasteriser is bounded by the picture.
// ---------------------------------------------------------------------------------------

/// `n` x `n` squares of 3 x 3 at a pitch of 4, alternating between two layers by row: 90,000
/// shapes in one cell for `n` = 300, over the index's tiling threshold.
fn dense_flat(dir: &Path, n: i64) -> PathBuf {
    let shapes: Vec<Element> = (0..n)
        .flat_map(|i| {
            (0..n).map(move |j| rect(1 + (j % 2) as u16, 4 * i, 4 * j, 4 * i + 3, 4 * j + 3))
        })
        .collect();
    write_library(dir, "dense.gds", vec![top(shapes)])
}

/// An array of `n` x `n` cells at a pitch of 100, each 80 x 80 with 24 rectangles on three layers.
fn array_of_cells(dir: &Path, n: u32) -> PathBuf {
    let mut els = Vec::new();
    for i in 0..8 {
        els.push(rect(1, 10 * i, 0, 10 * i + 6, 80));
        els.push(rect(2, 0, 10 * i, 80, 10 * i + 6));
        els.push(rect(3, 10 * i + 2, 10 * i + 2, 10 * i + 8, 10 * i + 8));
    }
    let cell = Structure {
        name: "CELL".to_string(),
        elements: els,
    };
    let grid = Element::Aref(Aref {
        sname: "CELL".to_string(),
        strans: Strans::default(),
        cols: n as u16,
        rows: n as u16,
        origin: p(0, 0),
        col_point: p(100 * i64::from(n), 0),
        row_point: p(0, 100 * i64::from(n)),
        properties: vec![],
    });
    write_library(dir, "cells.gds", vec![cell, top(vec![grid])])
}

fn render_json(gds: &Path, window: &str, width: u32, png: &Path) -> Value {
    let run = rectilis(&[
        "--json",
        "render",
        s(gds),
        "--box",
        window,
        "--png",
        s(png),
        "--width",
        &width.to_string(),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    run.json()
}

fn count(json: &Value, key: &str) -> u64 {
    json[key]
        .as_u64()
        .or_else(|| json["lod"][key].as_u64())
        .unwrap_or_else(|| panic!("no {key} in {json}"))
}

#[test]
fn a_dense_flat_file_rasterises_a_number_of_shapes_bounded_by_its_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let gds = dense_flat(dir.path(), 300);
    let png = dir.path().join("out.png");
    let mut previous = 0;
    for width in [32u32, 64, 128, 512, 1024] {
        let json = render_json(&gds, "0,0,1200,1200", width, &png);
        let pixels = u64::from(width) * json["height"].as_u64().unwrap();
        // Polygons painted in order: the few given to the rasteriser and the rectangles blended.
        let rasterised = count(&json, "shapes_rasterised") + count(&json, "shapes_blended");
        // A shape given to the rasteriser is over two pixels across, so (the shapes being apart
        // here) at most one in every four pixels holds one.
        assert!(
            rasterised <= pixels / 4,
            "{width}: {rasterised} of {pixels} pixels"
        );
        assert_eq!(
            count(&json, "shapes"),
            rasterised + count(&json, "shapes_accumulated"),
            "{json}"
        );
        match width {
            // Tiles a few pixels across are drawn from their coarse grids, and from their fine
            // ones past that: no shape is read.
            32..=128 => {
                let grids =
                    count(&json, "tiles_from_coverage") + count(&json, "tiles_from_fine_coverage");
                assert!(grids >= 1, "{width}: {json}");
                if width >= 128 {
                    assert!(
                        count(&json, "tiles_from_fine_coverage") >= 1,
                        "{width}: {json}"
                    );
                }
                assert_eq!(count(&json, "tiles_read"), 0, "{width}: {json}");
                assert_eq!(count(&json, "shapes"), 0, "{width}: {json}");
            }
            512 => {
                assert_eq!(rasterised, 0, "{width}: {json}");
                assert!(count(&json, "shapes_accumulated") > 0, "{width}: {json}");
            }
            _ => {}
        }
        previous = previous.max(rasterised);
    }
    assert!(
        previous > 0,
        "at 1,024 pixels the squares are big enough to fill"
    );
}

#[test]
fn a_hierarchical_file_draws_cells_from_rasters_until_they_are_big() {
    let dir = tempfile::tempdir().unwrap();
    let gds = array_of_cells(dir.path(), 120);
    let png = dir.path().join("out.png");
    // The whole die: 12,000 units across, so a cell of 80 is 0.4 pixel at 64, under two at 256
    // (the whole array is then one box), 3.4 at 512 and 6.8 at 1,024.
    for width in [64u32, 128, 256, 512, 768, 1024] {
        let json = render_json(&gds, "0,0,12000,12000", width, &png);
        let pixels = u64::from(width) * json["height"].as_u64().unwrap();
        // A cell is drawn shape by shape only when it is 32 pixels across or more, which a
        // picture has room for once in every 1,024 pixels.
        let painted = count(&json, "shapes_rasterised") + count(&json, "shapes_blended");
        assert!(painted <= 24 * pixels / (32 * 32), "{width}: {json}");
        if width >= 512 {
            // 14,400 placements (a row of them that a band edge cuts is drawn in both bands), and
            // one raster for each band that has any.
            let placed = count(&json, "instances_from_cell_raster");
            assert!((14_400..=2 * 14_400).contains(&placed), "{width}: {json}");
            let bands = count(&json, "bands");
            let built = count(&json, "cell_rasters_built");
            assert!((1..=bands).contains(&built), "{width}: {json}");
            assert_eq!(count(&json, "shapes"), 0, "{width}: {json}");
        } else {
            assert_eq!(
                count(&json, "instances_from_cell_raster"),
                0,
                "{width}: {json}"
            );
        }
    }
    // Eight cells across a 1,024 pixel picture: a cell is 128 pixels, over the raster's 32, so
    // the cells are drawn shape by shape, and the work is that of 64 cells (a cell that a band
    // edge cuts is drawn in both bands).
    let json = render_json(&gds, "0,0,800,800", 1024, &png);
    assert_eq!(count(&json, "instances_from_cell_raster"), 0, "{json}");
    let painted = count(&json, "shapes");
    assert!((64 * 24..=2 * 81 * 24).contains(&painted), "{json}");
}

/// Everything the picture takes three ways, in one file: 67,600 squares of layer 1 that overlap
/// one another in the top cell (a tile with fine grids), two overlapping placements of a cell of a
/// hundred squares of layer 2 that are a pixel and a half across at 512 pixels (added by area),
/// and 900 placements of a cell eleven pixels across (a raster).
fn all_three_paths(dir: &Path) -> PathBuf {
    let mut shapes: Vec<Element> = (0..260)
        .flat_map(|i| (0..260).map(move |j| rect(1, 2 * i, 2 * j, 2 * i + 3, 2 * j + 3)))
        .collect();
    let mut cell = Vec::new();
    for i in 0..8 {
        cell.push(rect(3, 10 * i, 0, 10 * i + 6, 80));
        cell.push(rect(1, 0, 10 * i, 80, 10 * i + 6));
    }
    let unit = Structure {
        name: "CELL".to_string(),
        elements: cell,
    };
    let scatter = Structure {
        name: "SCATTER".to_string(),
        elements: (0..100)
            .map(|k| {
                let (x, y) = (30 * (k % 10), 30 * (k / 10));
                rect(2, x, y, x + 12, y + 12)
            })
            .collect(),
    };
    // A column of overlapping rectangles of one colour that runs through every band edge.
    let column = Structure {
        name: "COLUMN".to_string(),
        elements: (0..200)
            .map(|k| {
                let (x, y) = (7 * (k % 20), 14 * k);
                rect(2, x, y, x + 12, y + 40)
            })
            .collect(),
    };
    shapes.push(Element::Sref(Sref {
        sname: "COLUMN".to_string(),
        origin: p(2_000, 0),
        strans: Strans::default(),
        properties: vec![],
    }));
    for at in [p(700, 1_200), p(706, 1_206)] {
        shapes.push(Element::Sref(Sref {
            sname: "SCATTER".to_string(),
            origin: at,
            strans: Strans::default(),
            properties: vec![],
        }));
    }
    shapes.push(Element::Aref(Aref {
        sname: "CELL".to_string(),
        strans: Strans::default(),
        cols: 30,
        rows: 30,
        origin: p(1_000, 0),
        col_point: p(1_000 + 3_000, 0),
        row_point: p(1_000, 3_000),
        properties: vec![],
    }));
    write_library(dir, "paths.gds", vec![unit, scatter, column, top(shapes)])
}

#[test]
fn the_picture_is_the_same_for_any_thread_count_and_any_budget_that_fits() {
    let dir = tempfile::tempdir().unwrap();
    let gds = all_three_paths(dir.path());
    let configs: [(&str, &[&str]); 4] = [
        ("one", &["--threads", "1"]),
        ("many", &["--threads", "8"]),
        ("small", &["--memory-budget", "536870912"]),
        (
            "large",
            &["--memory-budget", "2147483648", "--threads", "3"],
        ),
    ];
    let mut pictures: Vec<(&str, Vec<u8>)> = Vec::new();
    for (name, extra) in configs {
        let png = dir.path().join(format!("{name}.png"));
        let idx = dir.path().join(format!("{name}.rctidx"));
        let mut args = vec!["--json", "--index", s(&idx)];
        args.extend_from_slice(extra);
        let (png_s, gds_s) = (s(&png).to_string(), s(&gds).to_string());
        args.extend([
            "render",
            &gds_s,
            "--box",
            "0,0,4000,3000",
            "--png",
            &png_s,
            "--width",
            "512",
        ]);
        let run = rectilis(&args);
        assert_eq!(run.code, 0, "{name}: {}", run.stderr);
        let json = run.json();
        // All three of the new paths are in the picture.
        assert!(
            count(&json, "tiles_from_fine_coverage") >= 1,
            "{name}: {json}"
        );
        assert!(
            count(&json, "instances_from_cell_raster") >= 900,
            "{name}: {json}"
        );
        assert!(count(&json, "shapes_accumulated") >= 100, "{name}: {json}");
        pictures.push((name, fs::read(&png).unwrap()));
    }
    for (name, bytes) in &pictures[1..] {
        assert!(
            *bytes == pictures[0].1,
            "{name} drew a different picture from {}",
            pictures[0].0
        );
    }
}

#[test]
fn a_picture_drawn_in_bands_is_the_same_on_one_thread_and_on_many() {
    let dir = tempfile::tempdir().unwrap();
    let gds = all_three_paths(dir.path());
    // 1,700 x 1,275 pixels: drawn in ten bands of up to 128 rows.
    let mut pictures = Vec::new();
    for (name, threads) in [("one", "1"), ("three", "3"), ("many", "8")] {
        let png = dir.path().join(format!("{name}.png"));
        let run = rectilis(&[
            "--json",
            "--threads",
            threads,
            "render",
            s(&gds),
            "--box",
            "0,0,4000,3000",
            "--png",
            s(&png),
            "--width",
            "1700",
        ]);
        assert_eq!(run.code, 0, "{name}: {}", run.stderr);
        let json = run.json();
        assert_eq!(json["bands"], 10, "{name}: {json}");
        assert!(count(&json, "tiles_read") >= 1, "{name}: {json}");
        // Each of the 900 placements is drawn in every band it reaches into.
        assert!(
            count(&json, "instances_from_cell_raster") >= 900,
            "{name}: {json}"
        );
        pictures.push(fs::read(&png).unwrap());
    }
    assert!(
        pictures[0] == pictures[1],
        "three threads drew a different picture"
    );
    assert!(
        pictures[0] == pictures[2],
        "eight threads drew a different picture"
    );
}

#[test]
fn a_render_that_fits_one_budget_fits_every_larger_one_and_the_hint_is_a_budget_that_works() {
    let dir = tempfile::tempdir().unwrap();
    let gds = all_three_paths(dir.path());
    let png = dir.path().join("sweep.png");
    let render = |budget: u64| {
        let budget = budget.to_string();
        rectilis(&[
            "--memory-budget",
            &budget,
            "--threads",
            "4",
            "render",
            s(&gds),
            "--box",
            "0,0,4000,3000",
            "--png",
            s(&png),
            "--width",
            "3000",
        ])
    };
    let mut first_ok = None;
    let mut hinted = 0;
    let mut picture: Option<Vec<u8>> = None;
    for mib in (64..=1024).step_by(32) {
        let run = render(mib << 20);
        if run.code == 0 {
            first_ok.get_or_insert(mib);
            let bytes = fs::read(&png).unwrap();
            assert!(
                picture.get_or_insert_with(|| bytes.clone()) == &bytes,
                "{mib} MiB drew a different picture"
            );
        } else {
            assert_eq!(run.code, 1, "{}", run.stderr);
            assert!(
                first_ok.is_none(),
                "refused at {mib} MiB after working at {first_ok:?} MiB: {}",
                run.stderr
            );
            if run.stderr.contains("to draw and encode") {
                continue;
            }
            // The hint is a budget that works.
            let hint: u64 = run
                .stderr
                .split("--memory-budget to ")
                .nth(1)
                .and_then(|t| t.split_whitespace().next())
                .and_then(|n| n.parse().ok())
                .unwrap_or_else(|| panic!("no figure in: {}", run.stderr));
            assert!(hint > mib << 20, "{}", run.stderr);
            hinted += 1;
            let again = render(hint);
            assert_eq!(again.code, 0, "hint {hint}: {}", again.stderr);
        }
    }
    assert!(first_ok.is_some(), "no budget up to 1 GiB drew it");
    assert!(
        hinted > 0,
        "no budget was refused with a hint, so nothing was tested"
    );
}

/// Fine coverage grids wait for the next event with the rest of what a query holds, and are sent
/// once that comes to its limit: 256 layers on 1,312 placements are about 1,300 grids of up to
/// 1 MiB each, which must not pile up beside the budget on eight threads.
#[cfg(feature = "count-heap")]
#[test]
fn coverage_grids_waiting_to_be_sent_stay_within_the_budget() {
    let dir = tempfile::tempdir().unwrap();
    let boxes: Vec<Element> = (1..=256u16)
        .flat_map(|layer| {
            (0..8i64).map(move |k| {
                let x = 20 + 110 * k;
                rect(
                    layer,
                    x,
                    100 + 3 * i64::from(layer),
                    x + 40,
                    130 + 3 * i64::from(layer),
                )
            })
        })
        .collect();
    let a = Structure {
        name: "A".to_string(),
        elements: boxes,
    };
    let grid = Element::Aref(Aref {
        sname: "A".to_string(),
        strans: Strans::default(),
        cols: 328,
        rows: 4,
        origin: p(0, 0),
        col_point: p(328_000, 0),
        row_point: p(0, 4_000),
        properties: vec![],
    });
    let gds = write_library(dir.path(), "grids.gds", vec![a, top(vec![grid])]);
    let idx = dir.path().join("grids.rctidx");
    let built = rectilis(&[
        "--quiet",
        "--index",
        s(&idx),
        "index",
        s(&gds),
        "--tile-all",
    ]);
    assert_eq!(built.code, 0, "{}", built.stderr);
    let png = dir.path().join("grids.png");
    let budget: u64 = 1536 << 20;
    let run = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .env("RECTILIS_COUNT_HEAP", "1")
        .args([
            "--json",
            "--quiet",
            "--threads",
            "8",
            "--memory-budget",
            &budget.to_string(),
            "--index",
            s(&idx),
            "render",
            s(&gds),
            "--box",
            "0,0,328000,4000",
            "--png",
            s(&png),
            "--width",
            "32768",
            "--height",
            "400",
        ])
        .output()
        .expect("run rectilis");
    let json: Value = serde_json::from_slice(&run.stdout).expect("JSON");
    assert_eq!(run.status.code(), Some(0), "{json}");
    assert!(count(&json, "coverage_grids") > 1_000, "{json}");
    let peak = json["peak_heap_bytes"].as_u64().expect("heap peak");
    assert!(
        peak <= budget,
        "{peak} of live heap on a budget of {budget}"
    );
}

// ---------------------------------------------------------------------------------------
// `--annotate`: the findings of a check drawn over the picture.
// ---------------------------------------------------------------------------------------

const RED: [u8; 4] = [255, 0, 0, 255];

/// `square` at a pixel a unit, with `extra` after the arguments, and the report.
fn render_square(dir: &Path, png: &Path, extra: &[&str]) -> Value {
    let gds = square(dir);
    let mut args = vec![
        "--json",
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(png),
        "--width",
        "200",
    ];
    args.extend_from_slice(extra);
    let run = rectilis(&args);
    assert_eq!(run.code, 0, "{}", run.stderr);
    run.json()
}

/// A findings file of `pieces`, each a list of rings of `(x, y)`, all of the rule `S`.
fn findings(dir: &Path, name: &str, pieces: &[&[&[(i64, i64)]]]) -> PathBuf {
    let path = dir.join(name);
    let lines: Vec<String> = pieces
        .iter()
        .map(|rings| serde_json::json!({ "rule": "S", "piece": rings }).to_string())
        .collect();
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    path
}

fn pixels(png: &Path) -> Pixmap {
    Pixmap::decode_png(&fs::read(png).unwrap()).unwrap()
}

/// The piece of a finding with a hole, (20, 120) to (60, 160) round (30, 130) to (50, 150), at a
/// pixel a unit: the picture's columns 20 to 59 and rows 40 to 79, round columns 30 to 49 and
/// rows 50 to 69. Its outline is drawn on the pixels just inside each ring - every one of them -
/// and no pixel outside the piece, nor deep inside it, changes.
#[test]
fn a_finding_is_outlined_on_the_pixels_inside_its_rings() {
    let dir = tempfile::tempdir().unwrap();
    let outline: &[(i64, i64)] = &[(20, 120), (60, 120), (60, 160), (20, 160)];
    let hole: &[(i64, i64)] = &[(30, 130), (30, 150), (50, 150), (50, 130)];
    let file = findings(dir.path(), "f.jsonl", &[&[outline, hole]]);
    let plain = dir.path().join("plain.png");
    let marked = dir.path().join("marked.png");
    render_square(dir.path(), &plain, &[]);
    let report = render_square(dir.path(), &marked, &["--annotate", s(&file)]);
    assert_eq!(
        report["annotated"],
        serde_json::json!({ "findings": 1, "drawn": 1, "outside": 0 })
    );

    let (before, after) = (pixels(&plain), pixels(&marked));
    let at = |p: &Pixmap, x: u32, y: u32| {
        let c = p.pixel(x, y).unwrap();
        [c.red(), c.green(), c.blue(), c.alpha()]
    };
    let in_piece = |x: u32, y: u32| {
        (20..60).contains(&x)
            && (40..80).contains(&y)
            && !((30..50).contains(&x) && (50..70).contains(&y))
    };
    for y in 0..200 {
        for x in 0..200 {
            if at(&before, x, y) != at(&after, x, y) {
                assert!(in_piece(x, y), "({x}, {y}) is outside the piece");
                assert_eq!(at(&after, x, y), RED, "({x}, {y})");
            }
        }
    }
    let sides = (40..80)
        .flat_map(|y| [(20, y), (59, y)])
        .chain((20..60).flat_map(|x| [(x, 40), (x, 79)]))
        .chain((50..70).flat_map(|y| [(29, y), (50, y)]))
        .chain((30..50).flat_map(|x| [(x, 49), (x, 70)]));
    for (x, y) in sides {
        assert_eq!(at(&after, x, y), RED, "({x}, {y}) is on a ring");
    }
    assert_eq!(at(&after, 25, 60), at(&before, 25, 60), "between the rings");
    assert_eq!(at(&after, 40, 60), at(&before, 40, 60), "in the hole");
}

/// A finding with no part in the window is counted and draws nothing, so the picture is the one
/// drawn without the flag, byte for byte - and so is one with a file of no findings.
#[test]
fn a_finding_outside_the_window_draws_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let away: &[(i64, i64)] = &[(500, 500), (600, 500), (600, 600), (500, 600)];
    let file = findings(dir.path(), "away.jsonl", &[&[away]]);
    let empty = dir.path().join("empty.jsonl");
    fs::write(&empty, "").unwrap();
    let plain = dir.path().join("plain.png");
    let marked = dir.path().join("marked.png");
    let none = dir.path().join("none.png");

    let report = render_square(dir.path(), &plain, &[]);
    assert!(report.get("annotated").is_none(), "{report}");
    let report = render_square(dir.path(), &marked, &["--annotate", s(&file)]);
    assert_eq!(
        report["annotated"],
        serde_json::json!({ "findings": 1, "drawn": 0, "outside": 1 })
    );
    render_square(dir.path(), &none, &["--annotate", s(&empty)]);

    let bytes = fs::read(&plain).unwrap();
    assert_eq!(fs::read(&marked).unwrap(), bytes);
    assert_eq!(fs::read(&none).unwrap(), bytes);
}

/// A violation far under a pixel is boxed, so it is never too small to see: a 2 by 2 unit piece
/// at two hundred units a pixel.
#[test]
fn a_finding_under_a_pixel_is_boxed() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let tiny: &[(i64, i64)] = &[(100, 100), (102, 100), (102, 102), (100, 102)];
    let file = findings(dir.path(), "tiny.jsonl", &[&[tiny]]);
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "-10000,-10000,10000,10000",
        "--png",
        s(&png),
        "--width",
        "100",
        "--annotate",
        s(&file),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let picture = pixels(&png);
    let red: Vec<(u32, u32)> = (0..100)
        .flat_map(|y| (0..100).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let c = picture.pixel(x, y).unwrap();
            [c.red(), c.green(), c.blue()] == [255, 0, 0]
        })
        .collect();
    // The piece is at the middle of the picture; the box round it is nine pixels a side.
    assert!(red.len() >= 32, "a box of red pixels: {red:?}");
    assert!(
        red.iter()
            .all(|&(x, y)| x.abs_diff(50) <= 5 && y.abs_diff(50) <= 5),
        "all of it round the middle: {red:?}"
    );
}

/// A line that is not a finding is refused before anything is drawn, naming its line.
#[test]
fn a_findings_line_that_is_not_one_is_refused_by_its_number() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let bad = dir.path().join("bad.jsonl");
    fs::write(
        &bad,
        "{\"rule\": \"S\", \"piece\": [[[0, 0], [1, 0], [1, 1], [0, 1]]]}\n{\"rule\": \"S\"}\n",
    )
    .unwrap();
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        s(&gds),
        "--box",
        "0,0,200,200",
        "--png",
        s(&png),
        "--annotate",
        s(&bad),
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stderr.contains("bad.jsonl:2:"), "{}", run.stderr);
    assert!(!png.exists());
}

/// With a view, the findings are drawn on the view's picture as on the same box's.
#[test]
fn findings_are_drawn_on_a_view_as_on_its_box() {
    let dir = tempfile::tempdir().unwrap();
    let gds = square(dir.path());
    let piece: &[(i64, i64)] = &[(20, 120), (60, 120), (60, 160), (20, 160)];
    let file = findings(dir.path(), "f.jsonl", &[&[piece]]);
    let doc = dir.path().join("v.json");
    let wrote = rectilis(&["view", s(&gds), "--box", "0,0,200,200", "--out", s(&doc)]);
    assert_eq!(wrote.code, 0, "{}", wrote.stderr);
    let by_box = dir.path().join("box.png");
    let by_view = dir.path().join("view.png");
    render_square(dir.path(), &by_box, &["--annotate", s(&file)]);
    let run = rectilis(&[
        "--json",
        "render",
        "--view",
        s(&doc),
        "--png",
        s(&by_view),
        "--width",
        "200",
        "--annotate",
        s(&file),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["annotated"]["drawn"], 1);
    assert_eq!(fs::read(&by_view).unwrap(), fs::read(&by_box).unwrap());
}

/// A piece that only touches the window's edge has no part in it: it is counted outside and the
/// picture is the one drawn without the flag.
#[test]
fn a_finding_that_only_touches_the_window_is_outside() {
    let dir = tempfile::tempdir().unwrap();
    let left: &[(i64, i64)] = &[(-100, 0), (0, 0), (0, 100), (-100, 100)];
    let above: &[(i64, i64)] = &[(50, 200), (60, 200), (60, 300), (50, 300)];
    let file = findings(dir.path(), "touch.jsonl", &[&[left], &[above]]);
    let plain = dir.path().join("plain.png");
    let marked = dir.path().join("marked.png");
    render_square(dir.path(), &plain, &[]);
    let report = render_square(dir.path(), &marked, &["--annotate", s(&file)]);
    assert_eq!(
        report["annotated"],
        serde_json::json!({ "findings": 2, "drawn": 0, "outside": 2 })
    );
    assert_eq!(fs::read(&marked).unwrap(), fs::read(&plain).unwrap());
}

/// A slanted edge (a file is text) far longer than the picture is drawn where it crosses the
/// picture, and only there, in the time a short one takes: the line from (0, 0) to 2^42 a side
/// at a pixel a unit is the picture's diagonal.
#[test]
fn a_slanted_edge_far_past_the_picture_is_drawn_where_it_crosses() {
    let dir = tempfile::tempdir().unwrap();
    let far = 1i64 << 42;
    let piece: &[(i64, i64)] = &[(0, 0), (far, far), (0, far)];
    let file = findings(dir.path(), "slant.jsonl", &[&[piece]]);
    let gds = square(dir.path());
    let png = dir.path().join("out.png");
    let mut child = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args([
            "render",
            s(&gds),
            "--box",
            "0,0,200,200",
            "--png",
            s(&png),
            "--width",
            "200",
            "--annotate",
            s(&file),
        ])
        .spawn()
        .expect("run rectilis");
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > std::time::Duration::from_secs(30) {
            child.kill().unwrap();
            panic!("still drawing a slanted edge after 30 seconds");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.success());
    // The edge runs along x + y = 200 in the picture, so column x is crossed at row 199 - x or
    // 200 - x.
    let picture = pixels(&png);
    let red = |x: u32, y: u32| {
        picture
            .pixel(x, y)
            .is_some_and(|c| [c.red(), c.green(), c.blue()] == [255, 0, 0])
    };
    for x in [0, 100, 199] {
        assert!(red(x, 199 - x) || red(x, 200 - x), "column {x} is crossed");
    }
}
