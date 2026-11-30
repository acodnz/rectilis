// SPDX-License-Identifier: MIT OR Apache-2.0
//! Moving about a hierarchy, through `rectilis render --view`: a view that looks into a placement
//! draws that cell in full and the rest dimmed, a hidden cell takes exactly its shapes out of the
//! picture, and a grid is drawn over it. Checked on a layout built here whose counts are known, and
//! on Caravel (`FIXTURES.md`) when it is fetched.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Aref, Boundary, Element, Library, Sref, Strans, Structure};
use rectilis_geom::{Point, Rect};
use rectilis_index::model::{CellId, Control, Placement};
use rectilis_index::pick::RepCopy;
use rectilis_index::placements::{CellOrder, cell_rows};
use rectilis_index::totals::expanded_totals;
use rectilis_index::view::{ContextStep, Grid, View, ViewHistory};
use rectilis_index::{Index, IndexOptions, open_or_build};
use serde_json::Value;
use tiny_skia::Pixmap;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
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

fn sref(name: &str, x: i64, y: i64) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        origin: p(x, y),
        strans: Strans::default(),
        properties: vec![],
    })
}

fn structure(name: &str, elements: Vec<Element>) -> Structure {
    Structure {
        name: name.into(),
        elements,
    }
}

/// `TOP` places `BLOCK` twice, a grid of two columns 1,000 apart, and has a bar of its own on
/// layer 3. `BLOCK` places `LEAF` (a 100 square on layer 1) and `FILL` twice (50 squares on layer
/// 2). Seven shapes in all: the bar, two leaves and four fills.
fn design(dir: &Path) -> PathBuf {
    let lib = Library {
        name: "LIB".into(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![
            structure("LEAF", vec![rect(1, 0, 0, 100, 100)]),
            structure("FILL", vec![rect(2, 0, 0, 50, 50)]),
            structure(
                "BLOCK",
                vec![
                    sref("LEAF", 0, 0),
                    sref("FILL", 200, 0),
                    sref("FILL", 200, 200),
                ],
            ),
            structure(
                "TOP",
                vec![
                    Element::Aref(Aref {
                        sname: "BLOCK".into(),
                        strans: Strans::default(),
                        cols: 2,
                        rows: 1,
                        origin: p(0, 0),
                        col_point: p(2_000, 0),
                        row_point: p(0, 1_000),
                        properties: vec![],
                    }),
                    rect(3, 0, 900, 2_000, 1_000),
                ],
            ),
        ],
    };
    let path = dir.join("design.gds");
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

struct Opened {
    gds: PathBuf,
    idx: PathBuf,
    index: Index,
}

fn open(gds: PathBuf, dir: &Path) -> Opened {
    let idx = dir.join("layout.rctidx");
    let (index, _) =
        open_or_build(&gds, Some(&idx), &IndexOptions::default(), &mut |_| {}).expect("an index");
    Opened { gds, idx, index }
}

/// Renders `view`, written beside the layout, every shape as itself; the report.
fn render(o: &Opened, view: &View, dir: &Path, name: &str, width: u32) -> Value {
    let doc = dir.join(format!("{name}.view.json"));
    view.write(&doc).expect("the view is written");
    let png = dir.join(format!("{name}.png"));
    let width = width.to_string();
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--index",
        s(&o.idx),
        "render",
        "--view",
        s(&doc),
        "--png",
        s(&png),
        "--width",
        &width,
        "--exact",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    serde_json::from_str(&run.stdout).expect("a JSON report")
}

fn pixel(png: &Path, x: u32, y: u32) -> [u8; 3] {
    let pixmap = Pixmap::decode_png(&fs::read(png).expect("read png")).expect("decode png");
    let c = pixmap.pixel(x, y).expect("pixel in range");
    [c.red(), c.green(), c.blue()]
}

fn window(x1: i64, y1: i64, x2: i64, y2: i64) -> Rect {
    Rect {
        min: p(x1, y1),
        max: p(x2, y2),
    }
}

/// The shapes `cell`'s hierarchy holds once every placement is expanded, texts left out.
fn shapes_under(index: &Index, cell: CellId) -> u64 {
    expanded_totals(index, &[cell]).expect("totals")[&cell]
        .iter()
        .filter(|((_, _, text), _)| !*text)
        .map(|(_, n)| *n)
        .sum()
}

/// A hidden cell takes out of the picture exactly its shapes times the times it is placed.
#[test]
fn a_hidden_cell_takes_out_its_shapes_once_for_each_placement() {
    let dir = tempfile::tempdir().unwrap();
    let o = open(design(dir.path()), dir.path());
    let mut view = View::of_index(&o.index, s(&o.gds), window(-10, -10, 2_010, 1_010));
    let all = render(&o, &view, dir.path(), "all", 200);
    assert_eq!(all["shapes"], 7, "{all}");
    view.hidden_cells = vec!["FILL".into()];
    let hidden = render(&o, &view, dir.path(), "hidden", 200);
    assert_eq!(hidden["shapes"], 3, "{hidden}");
    assert_eq!(hidden["view"]["hidden_cells"], serde_json::json!(["FILL"]));
    // Hiding the block hides the fills below it too: only the top's bar is left.
    view.hidden_cells = vec!["BLOCK".into(), "FILL".into()];
    assert_eq!(render(&o, &view, dir.path(), "block", 200)["shapes"], 1);
    // A cell the file does not hold is refused, by name.
    view.hidden_cells = vec!["NOPE".into()];
    let doc = dir.path().join("nope.view.json");
    view.write(&doc).unwrap();
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--index",
        s(&o.idx),
        "render",
        "--view",
        s(&doc),
        "--png",
        s(&dir.path().join("nope.png")),
    ]);
    assert_ne!(run.code, 0);
    assert!(
        run.stderr.contains("NOPE") || run.stdout.contains("NOPE"),
        "{}",
        run.stderr
    );
}

/// Looking into the second copy of the block and its leaf: that leaf is drawn as a plain view
/// draws it, the first copy's leaf is drawn dimmed, and nothing is drawn twice.
#[test]
fn a_view_looking_into_a_placement_dims_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let o = open(design(dir.path()), dir.path());
    let mut view = View::of_index(&o.index, s(&o.gds), window(0, 0, 2_000, 1_000));
    let plain = render(&o, &view, dir.path(), "plain", 200);
    let plain_png = PathBuf::from(plain["png"].as_str().unwrap());
    let placed = |x: i64, y: i64| Placement {
        at: p(x, y),
        mirror_x: false,
        angle_deg: 0.0,
        magnification: 1.0,
    };
    view.context = vec![
        ContextStep {
            cell: "BLOCK".into(),
            placement: placed(0, 0),
            copy: RepCopy::Grid { col: 1, row: 0 },
        },
        ContextStep {
            cell: "LEAF".into(),
            placement: placed(0, 0),
            copy: RepCopy::Single,
        },
    ];
    let deep = render(&o, &view, dir.path(), "deep", 200);
    let deep_png = PathBuf::from(deep["png"].as_str().unwrap());
    assert_eq!(deep["shapes"], 7, "{deep}");
    assert_eq!(
        deep["view"]["context"]["cells"],
        serde_json::json!(["BLOCK", "LEAF"])
    );
    assert_eq!(deep["view"]["context"]["shapes_dimmed"], 6);
    // The leaf looked into, at x 1,000 to 1,100: as the plain view has it.
    assert_eq!(pixel(&deep_png, 105, 95), pixel(&plain_png, 105, 95));
    // The other leaf, at x 0 to 100: nearer the black background than it was.
    let (was, now) = (pixel(&plain_png, 5, 95), pixel(&deep_png, 5, 95));
    let sum = |c: [u8; 3]| c.iter().map(|&v| u32::from(v)).sum::<u32>();
    assert!(sum(now) * 2 < sum(was), "{was:?} {now:?}");
    assert_ne!(sum(now), 0);
    // A step the block does not make is refused with the step named.
    view.context[1].placement = placed(7, 7);
    let doc = dir.path().join("wrong.view.json");
    view.write(&doc).unwrap();
    let run = rectilis(&[
        "--json",
        "--quiet",
        "--index",
        s(&o.idx),
        "render",
        "--view",
        s(&doc),
        "--png",
        s(&dir.path().join("wrong.png")),
    ]);
    assert_ne!(run.code, 0);
    assert!(
        run.stderr.contains("context step 2") || run.stdout.contains("context step 2"),
        "{} {}",
        run.stdout,
        run.stderr
    );
}

/// A grid is drawn where its lines fall and not between them, and not at all when too fine.
#[test]
fn a_grid_is_drawn_over_the_layout() {
    let dir = tempfile::tempdir().unwrap();
    let o = open(design(dir.path()), dir.path());
    let mut view = View::of_index(&o.index, s(&o.gds), window(0, 0, 2_000, 1_000));
    view.grid = Some(Grid {
        step: 500,
        origin: p(0, 0),
    });
    let grid = render(&o, &view, dir.path(), "grid", 200);
    let png = PathBuf::from(grid["png"].as_str().unwrap());
    assert_eq!(grid["view"]["grid"]["drawn"], true, "{grid}");
    // Lines at x 0, 500, ..., 2,000 (the last is past the picture) and y 0, 500, 1,000.
    assert_eq!(grid["view"]["grid"]["lines"], 8, "{grid}");
    assert_ne!(pixel(&png, 50, 40), [0, 0, 0]);
    assert_eq!(pixel(&png, 52, 40), [0, 0, 0]);
    view.grid = Some(Grid {
        step: 20,
        origin: p(0, 0),
    });
    let fine = render(&o, &view, dir.path(), "fine", 200);
    assert_eq!(fine["view"]["grid"]["drawn"], false, "{fine}");
}

// ---------------------------------------------------------------------------------------------
// On Caravel.
// ---------------------------------------------------------------------------------------------

/// A GDSII stream `gds` with more cells added at its end, each placing one cell of it once:
/// `(name, placed, at)` is a cell `name` with a single placement of `placed` whose origin is at
/// `at`. A cell made this way can be placed by the next, so `[("A", top, ..), ("B", "A", ..)]`
/// puts a real layout two levels further down without reading or rewriting a byte of it. `None`
/// when `gds` does not end with the library's end record.
fn placed_under(gds: &[u8], wrappers: &[(&str, &str, (i32, i32))]) -> Option<Vec<u8>> {
    const ENDLIB: [u8; 4] = [0x00, 0x04, 0x04, 0x00];
    let body = gds.strip_suffix(&ENDLIB)?;
    let mut out = body.to_vec();
    let record = |out: &mut Vec<u8>, kind: u16, data: &[u8]| {
        out.extend_from_slice(&((data.len() + 4) as u16).to_be_bytes());
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(data);
    };
    let name = |s: &str| {
        let mut b = s.as_bytes().to_vec();
        if b.len() % 2 == 1 {
            b.push(0);
        }
        b
    };
    for (cell, placed, (x, y)) in wrappers {
        record(&mut out, 0x0502, &[0; 24]); // BGNSTR, with no dates
        record(&mut out, 0x0606, &name(cell)); // STRNAME
        record(&mut out, 0x0A00, &[]); // SREF
        record(&mut out, 0x1206, &name(placed)); // SNAME
        let mut xy = x.to_be_bytes().to_vec();
        xy.extend_from_slice(&y.to_be_bytes());
        record(&mut out, 0x1003, &xy); // XY
        record(&mut out, 0x1100, &[]); // ENDEL
        record(&mut out, 0x0700, &[]); // ENDSTR
    }
    out.extend_from_slice(&ENDLIB);
    Some(out)
}

fn caravel() -> Option<PathBuf> {
    let p = rectilis_fixtures::external_dir::external_fixtures_dir()
        .join("caravel_user_project/gds/user_proj_example.gds");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipping: {} is not there", p.display());
        None
    }
}

/// A placement chain from `top` at least `levels` deep that ends in a cell placing nothing: the
/// first placement of each cell that still has `levels` below it, then of any cell.
fn chain_down(index: &Index, top: CellId, levels: u32) -> Vec<ContextStep> {
    let mut out = Vec::new();
    let mut at = top;
    loop {
        let need = levels.saturating_sub(out.len() as u32 + 1);
        let mut next = None;
        index
            .instances(at, &mut |inst| {
                let below = index.cell(inst.child).map_or(0, |c| c.depth_below);
                if below >= need && !index.cell(inst.child).is_ok_and(|c| c.ghost) {
                    next = Some(inst);
                    return Control::Stop;
                }
                Control::Continue
            })
            .unwrap();
        let Some(inst) = next else { break };
        out.push(ContextStep {
            cell: index.cell(inst.child).unwrap().name.to_owned(),
            placement: inst.placement,
            copy: match inst.rep {
                None => RepCopy::Single,
                Some(rectilis_index::model::Rep::Grid { .. }) => RepCopy::Grid { col: 0, row: 0 },
                Some(rectilis_index::model::Rep::Explicit(o)) => RepCopy::Listed(o[0]),
            },
        });
        at = inst.child;
        if index.cell(at).unwrap().depth_below == 0 {
            break;
        }
    }
    out
}

/// F3's acceptance on Caravel: descend three levels or more, save the view, and draw it; hide
/// the most-placed fill or decap cell and lose exactly its shapes times its placements; back then
/// forward returns the same document. The user project is one level deep, so the descent is into
/// the same bytes placed two levels further down (`placed_under`).
#[test]
fn caravel_descend_hide_and_step_back() {
    let Some(src) = caravel() else { return };
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let o = open(src, dir.path());
    let top = o.index.top_cells()[0];
    let bbox = o.index.cell(top).unwrap().bbox.unwrap();
    let whole = View::of_index(&o.index, s(&o.gds), bbox);

    // Hide the most-placed fill or decap cell.
    let rows = cell_rows(&o.index, top, CellOrder::Placements, None).unwrap();
    let filler = rows
        .iter()
        .find(|r| r.name.contains("fill") || r.name.contains("decap"))
        .expect("Caravel places fill and decap cells");
    let expected = shapes_under(&o.index, filler.id) * filler.placements;
    assert!(expected > 0);
    // 250 pixels wide is one band, so a shape crossing two bands is never counted twice.
    let all = render(&o, &whole, dir.path(), "whole", 250);
    let mut hidden = whole.clone();
    hidden.hidden_cells = vec![filler.name.clone()];
    let less = render(&o, &hidden, dir.path(), "hidden", 250);
    let (before, after) = (
        all["shapes"].as_u64().unwrap(),
        less["shapes"].as_u64().unwrap(),
    );
    eprintln!(
        "hid {} ({} placements): {before} shapes to {after}, {expected} expected",
        filler.name, filler.placements
    );
    assert_eq!(before - after, expected);

    // Descend three levels or more to a standard cell. The user project places its standard
    // cells straight from its top, one level, so it is placed two levels further down, under two
    // cells added to the end of the same bytes: the standard cell is then three levels below the
    // new top.
    let wrapped = dir.path().join("wrapped.gds");
    fs::write(
        &wrapped,
        placed_under(
            &fs::read(&o.gds).unwrap(),
            &[
                ("WRAP_BLOCK", "user_proj_example", (0, 0)),
                ("WRAP_CHIP", "WRAP_BLOCK", (1_000, 2_000)),
            ],
        )
        .expect("a GDSII stream that ends with its library's end"),
    )
    .unwrap();
    let wdir = dir.path().join("wrapped");
    fs::create_dir_all(&wdir).unwrap();
    let o = open(wrapped, &wdir);
    let top = o.index.cell_by_name("WRAP_CHIP").unwrap();
    let context = chain_down(&o.index, top, 3);
    assert!(context.len() >= 3, "{context:?}");
    let path = o
        .index
        .context_path(top, &context)
        .expect("the chain is found");
    let leaf = path.last().unwrap();
    let leaf_box = o.index.cell(leaf.cell).unwrap().bbox.unwrap();
    let in_top = leaf.transform.apply_rect(&leaf_box).unwrap();
    let mut deep = View::of_index(&o.index, s(&o.gds), in_top);
    deep.cell = Some("WRAP_CHIP".into());
    deep.context = context;
    let doc = dir.path().join("deep.view.json");
    deep.write(&doc).unwrap();
    let drawn = render(&o, &View::read(&doc).unwrap(), dir.path(), "deep", 300);
    let cells = drawn["view"]["context"]["cells"].as_array().unwrap();
    assert_eq!(cells[..2], ["WRAP_BLOCK", "user_proj_example"]);
    assert_eq!(cells.len(), deep.context.len());
    eprintln!(
        "looked into {}: {} shapes, {} of them dimmed",
        cells.last().unwrap(),
        drawn["shapes"],
        drawn["view"]["context"]["shapes_dimmed"]
    );
    assert!(drawn["view"]["context"]["shapes_dimmed"].as_u64().unwrap() > 0);
    assert!(
        drawn["shapes"].as_u64().unwrap()
            > drawn["view"]["context"]["shapes_dimmed"].as_u64().unwrap()
    );

    // Back then forward is the same document, byte for byte.
    let mut history = ViewHistory::default();
    history.visit(whole.clone());
    history.visit(hidden.clone());
    let back = history.back(deep.clone()).unwrap();
    assert_eq!(back.to_json(), hidden.to_json());
    let forward = history.forward(back).unwrap();
    assert_eq!(forward.to_json(), deep.to_json());
}
