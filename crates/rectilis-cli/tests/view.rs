// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis view` and `render --view`: a view written by one command is drawn by another exactly
//! as its own arguments would have drawn it, and a view of other bytes is refused.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rectilis_fixtures::library_bytes;
use rectilis_gds::{Boundary, Element, Library, Sref, Strans, Structure, Text};
use rectilis_geom::Point;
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

fn rect(layer: u16, x1: i64, y1: i64, x2: i64, y2: i64) -> Element {
    let p = Point::new;
    Element::Boundary(Boundary {
        layer,
        datatype: 0,
        points: vec![p(x1, y1), p(x2, y1), p(x2, y2), p(x1, y2)],
        properties: vec![],
    })
}

/// Three layers in a 200 x 200 layout, with a second top cell `SIDE`; `moved` moves one corner of
/// one shape, which changes the bytes and not their number.
fn layout(dir: &Path, moved: bool) -> PathBuf {
    let elements = vec![
        rect(1, 0, 0, 100, if moved { 101 } else { 100 }),
        rect(2, 50, 50, 150, 150),
        rect(3, 195, 195, 200, 200),
    ];
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "TOP".to_string(),
                elements,
            },
            Structure {
                name: "SIDE".to_string(),
                elements: vec![rect(1, 0, 0, 10, 10)],
            },
        ],
    };
    let path = dir.join("chip.gds");
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

#[test]
fn a_view_draws_what_its_arguments_would() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let doc = dir.path().join("v.json");
    let run = rectilis(&[
        "--json",
        "view",
        s(&gds),
        "--top",
        "TOP",
        "--box",
        "0,0,160,160",
        "--hide",
        "2/0",
        "--out",
        s(&doc),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);

    let by_view = dir.path().join("view.png");
    let run = rectilis(&[
        "--json",
        "render",
        "--view",
        s(&doc),
        "--png",
        s(&by_view),
        "--width",
        "160",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["view"]["source"], "same");
    assert_eq!(run.json()["view"]["not_drawn"], serde_json::json!([]));

    let by_args = dir.path().join("args.png");
    let run = rectilis(&[
        "--json",
        "render",
        s(&gds),
        "--top",
        "TOP",
        "--box",
        "0,0,160,160",
        "--layers",
        "1/0,3/0",
        "--png",
        s(&by_args),
        "--width",
        "160",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(fs::read(&by_view).unwrap(), fs::read(&by_args).unwrap());
}

#[test]
fn the_same_arguments_give_the_same_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let (a, b) = (dir.path().join("a.json"), dir.path().join("b.json"));
    for out in [&a, &b] {
        let run = rectilis(&[
            "view",
            s(&gds),
            "--top",
            "TOP",
            "--depth",
            "2",
            "--out",
            s(out),
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
    let text = fs::read_to_string(&a).unwrap();
    assert_eq!(text, fs::read_to_string(&b).unwrap());
    // The layout sits beside the document, so the path is relative and the folder can move.
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["file"]["path"], "chip.gds");
    assert_eq!(doc["box"], serde_json::json!([0, 0, 200, 200]));
    assert_eq!(doc["depth"], 2);
}

#[test]
fn a_view_of_other_bytes_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let doc = dir.path().join("v.json");
    assert_eq!(
        rectilis(&["view", s(&gds), "--top", "TOP", "--out", s(&doc)]).code,
        0
    );
    let before = fs::metadata(&gds).unwrap().len();
    layout(dir.path(), true);
    assert_eq!(
        fs::metadata(&gds).unwrap().len(),
        before,
        "only the hash can tell them apart"
    );
    let png = dir.path().join("out.png");
    let run = rectilis(&["render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 1, "{}", run.stdout);
    assert!(
        run.stderr.contains("not the file the view was taken of"),
        "{}",
        run.stderr
    );
    assert!(!png.exists());
}

/// A file that is not the one a view names is refused before an index of it is built: by its
/// length when that differs, and by its hash when only the hash can tell. Nothing is written
/// beside it.
#[test]
fn a_file_of_other_bytes_gets_no_index() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let doc = dir.path().join("v.json");
    let run = rectilis(&["view", s(&gds), "--top", "TOP", "--out", s(&doc)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let png = dir.path().join("out.png");
    for (folder, wrong) in [
        ("same-length", layout as fn(&Path, bool) -> PathBuf),
        ("longer", |d: &Path, _| revision(d)),
    ] {
        let other = dir.path().join(folder);
        fs::create_dir(&other).unwrap();
        let file = wrong(&other, true);
        let run = rectilis(&["render", s(&file), "--view", s(&doc), "--png", s(&png)]);
        assert_eq!(run.code, 1, "{folder}: {}", run.stdout);
        assert!(
            run.stderr.contains("not the file the view was taken of"),
            "{folder}: {}",
            run.stderr
        );
        let written: Vec<_> = fs::read_dir(&other)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(written.len(), 1, "{folder}: {written:?}");
    }
    assert!(!png.exists());
}

#[test]
fn what_render_cannot_draw_is_said_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let doc = dir.path().join("v.json");
    assert_eq!(
        rectilis(&["view", s(&gds), "--top", "TOP", "--out", s(&doc)]).code,
        0
    );
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&doc).unwrap()).unwrap();
    v["layers"] = serde_json::json!([{ "layer": 1, "datatype": 0, "colour": "#ff0000" }]);
    v["rulers"] = serde_json::json!([[0, 0, 100, 0]]);
    fs::write(&doc, v.to_string()).unwrap();
    let png = dir.path().join("out.png");
    let run = rectilis(&["--json", "render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    // The colour is drawn, and the legend says so; the rulers are not.
    assert_eq!(
        run.json()["view"]["not_drawn"],
        serde_json::json!(["rulers"])
    );
    let legend = run.json()["legend"].clone();
    let one = legend
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["layer"] == 1 && l["datatype"] == 0)
        .cloned()
        .unwrap();
    assert_eq!(one["colour"], "ff0000", "{legend}");

    // A layer properties file the view names is drawn from, and refused once it holds other
    // bytes, as the layout is.
    let lyp = dir.path().join("kit.lyp");
    fs::write(
        &lyp,
        "<layer-properties><properties><source>1/0</source><fill-color>#00ff00</fill-color>\
         <frame-color>#ffffff</frame-color></properties></layer-properties>",
    )
    .unwrap();
    let mut with_file = v.clone();
    with_file["layers"] = serde_json::json!([]);
    let hash = rectilis_index::hash::file_content_hash(&lyp).unwrap();
    // A layer file is a field of version 2.
    with_file["rectilis_view"] = serde_json::json!(2);
    with_file["layer_properties"] = serde_json::json!({
        "path": "kit.lyp",
        "length": fs::metadata(&lyp).unwrap().len(),
        "content_hash": rectilis_index::view::SourceFingerprint { length: 0, hash }.hash_text(),
    });
    fs::write(&doc, with_file.to_string()).unwrap();
    let run = rectilis(&["--json", "render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let legend = run.json()["legend"].clone();
    assert!(
        legend
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["layer"] == 1 && l["colour"] == "00ff00"),
        "{legend}"
    );
    fs::write(&lyp, "<layer-properties/>").unwrap();
    let run = rectilis(&["render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(
        run.stderr.contains("not the layer properties file"),
        "{}",
        run.stderr
    );

    v["depth"] = serde_json::json!(1);
    fs::write(&doc, v.to_string()).unwrap();
    let run = rectilis(&["render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("no depth option"), "{}", run.stderr);

    v["depht"] = serde_json::json!(1);
    fs::write(&doc, v.to_string()).unwrap();
    let run = rectilis(&["render", "--view", s(&doc), "--png", s(&png)]);
    // A document this build cannot read is input that could not be understood, as a layout is.
    assert_eq!(run.code, 2);
    assert!(run.stderr.contains("depht"), "{}", run.stderr);
}

/// Writes a view of `window` on the layout `gds` (top `TOP`) to `doc`, drawn from the layer
/// properties file `lyp` holding `text`.
fn view_with_layer_file(gds: &Path, window: &str, lyp: &Path, text: &str, doc: &Path) {
    let run = rectilis(&[
        "view",
        s(gds),
        "--top",
        "TOP",
        "--box",
        window,
        "--out",
        s(doc),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    fs::write(lyp, text).unwrap();
    let mut v: Value = serde_json::from_str(&fs::read_to_string(doc).unwrap()).unwrap();
    let hash = rectilis_index::hash::file_content_hash(lyp).unwrap();
    v["rectilis_view"] = serde_json::json!(2);
    v["layer_properties"] = serde_json::json!({
        "path": lyp.file_name().unwrap().to_str().unwrap(),
        "length": fs::metadata(lyp).unwrap().len(),
        "content_hash": rectilis_index::view::SourceFingerprint { length: 0, hash }.hash_text(),
    });
    fs::write(doc, v.to_string()).unwrap();
}

/// A layout of one top `TOP` holding `elements`, at 1 nm a database unit.
fn top_of(dir: &Path, elements: Vec<Element>) -> PathBuf {
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![Structure {
            name: "TOP".to_string(),
            elements,
        }],
    };
    let path = dir.join("top.gds");
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

/// An outline 16 pixels wide is drawn whole wherever the picture's bands fall, and so is the part
/// of it that reaches into the picture from a shape just outside it. A 512 x 512 picture is drawn
/// in bands of 128 rows; the box lies wholly in the first band, its bottom edge on row 124, so
/// its outline (rows 116 to 131) crosses the seam at 128 into a band whose rows the box does not
/// reach; and the box left of the picture ends 4 pixels short of it.
#[test]
fn a_wide_outline_is_drawn_whole_across_bands_and_from_outside_the_picture() {
    let dir = tempfile::tempdir().unwrap();
    // One dbu a pixel: row r is the strip from y = 512 - r - 1 to 512 - r.
    let gds = top_of(
        dir.path(),
        vec![rect(1, 100, 388, 400, 450), rect(1, -100, 20, -4, 60)],
    );
    let doc = dir.path().join("v.json");
    let lyp = dir.path().join("kit.lyp");
    view_with_layer_file(
        &gds,
        "0,0,512,512",
        &lyp,
        "<layer-properties><properties><source>1/0</source><fill-color>#0000ff</fill-color>\
         <frame-color>#ffffff</frame-color><width>16</width></properties></layer-properties>",
        &doc,
    );
    let png = dir.path().join("out.png");
    let run = rectilis(&[
        "render",
        "--view",
        s(&doc),
        "--width",
        "512",
        "--png",
        s(&png),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let (width, px) = rgb(&png);
    assert_eq!(width, 512);
    let at = |x: usize, y: usize| px[y * 512 + x];
    const WHITE: [u8; 3] = [255, 255, 255];
    let rows: Vec<usize> = (100..150).filter(|&y| at(250, y) == WHITE).collect();
    assert_eq!(
        rows,
        (116..132).collect::<Vec<_>>(),
        "the bottom edge's outline"
    );
    // The box outside: its right edge at x = -4, so its outline covers columns 0 to 3, on the
    // rows of its side (y from 20 to 60, rows 452 to 491) and 8 past each end.
    let cols: Vec<usize> = (0..10).filter(|&x| at(x, 470) == WHITE).collect();
    assert_eq!(cols, vec![0, 1, 2, 3], "the outline of the box outside");
}

/// `rectilis view --lyp` names a layer file in the document, by its path and its bytes; `render
/// --lyp` draws from a file in place of the one a view names, over a view that names none, and
/// with `--box`, leaving out the layers it hides.
#[test]
fn view_names_a_layer_file_and_render_lyp_draws_from_one() {
    let dir = tempfile::tempdir().unwrap();
    let gds = top_of(
        dir.path(),
        vec![rect(1, 0, 0, 100, 100), rect(2, 100, 0, 200, 100)],
    );
    let red = dir.path().join("red.lyp");
    fs::write(
        &red,
        "<layer-properties><properties><source>1/0</source><fill-color>#ff0000</fill-color>\
         </properties></layer-properties>",
    )
    .unwrap();
    let green = dir.path().join("green.lyp");
    fs::write(
        &green,
        "<layer-properties><properties><source>1/0</source><fill-color>#00ff00</fill-color>\
         </properties><properties><source>2/0</source><visible>false</visible></properties>\
         </layer-properties>",
    )
    .unwrap();
    let doc = dir.path().join("v.json");
    let run = rectilis(&[
        "view",
        s(&gds),
        "--top",
        "TOP",
        "--box",
        "0,0,200,100",
        "--lyp",
        s(&red),
        "--out",
        s(&doc),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let v: Value = serde_json::from_str(&fs::read_to_string(&doc).unwrap()).unwrap();
    assert_eq!(v["rectilis_view"], 2);
    assert_eq!(v["layer_properties"]["path"], "red.lyp", "{v}");
    let png = dir.path().join("out.png");
    let colour_of = |args: &[&str]| {
        let mut all = vec!["--json", "render"];
        all.extend_from_slice(args);
        all.extend(["--width", "200", "--png", s(&png)]);
        let run = rectilis(&all);
        assert_eq!(run.code, 0, "{}", run.stderr);
        let (width, px) = rgb(&png);
        assert_eq!(width, 200);
        (px[50 * 200 + 50], px[50 * 200 + 150])
    };
    let red_px = colour_of(&["--view", s(&doc)]).0;
    let (green_px, hidden) = colour_of(&["--view", s(&doc), "--lyp", s(&green)]);
    assert!(red_px[0] > red_px[1], "{red_px:?}");
    assert!(
        green_px[1] > green_px[0],
        "--lyp wins over the view's file: {green_px:?}"
    );
    assert_eq!(hidden, [0, 0, 0], "the layer --lyp hides");
    // A view that names none is drawn over the file --lyp names.
    let mut plain = v.clone();
    plain.as_object_mut().unwrap().remove("layer_properties");
    plain["rectilis_view"] = serde_json::json!(1);
    fs::write(&doc, plain.to_string()).unwrap();
    assert_eq!(
        colour_of(&["--view", s(&doc), "--lyp", s(&green)]).0,
        green_px
    );
    assert_eq!(
        colour_of(&[s(&gds), "--box", "0,0,200,100", "--lyp", s(&green)]),
        (green_px, hidden)
    );
    // A file that is not a layer properties file is refused as input.
    let bad = dir.path().join("bad.lyp");
    fs::write(&bad, "not xml").unwrap();
    let run = rectilis(&[
        "render",
        "--view",
        s(&doc),
        "--lyp",
        s(&bad),
        "--png",
        s(&png),
    ]);
    assert_eq!(run.code, 2, "{}", run.stderr);
}

#[test]
fn a_depth_is_all_or_a_number() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let run = rectilis(&["view", s(&gds), "--top", "TOP", "--depth", "deep"]);
    assert_ne!(run.code, 0);
    assert!(
        run.stderr.contains("neither `all` nor a number"),
        "{}",
        run.stderr
    );
    let run = rectilis(&["view", s(&gds), "--top", "TOP", "--depth", "all"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.contains("\"depth\": \"all\""), "{}", run.stdout);
}

#[test]
fn the_cell_travels_with_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    // Two tops and no choice: the command asks rather than guessing.
    let run = rectilis(&["view", s(&gds)]);
    assert_eq!(run.code, 1);
    assert!(run.stderr.contains("several top cells"), "{}", run.stderr);
    let doc = dir.path().join("side.json");
    assert_eq!(
        rectilis(&["view", s(&gds), "--top", "SIDE", "--out", s(&doc)]).code,
        0
    );
    let v: Value = serde_json::from_str(&fs::read_to_string(&doc).unwrap()).unwrap();
    assert_eq!(v["cell"], "SIDE");
    assert_eq!(v["box"], serde_json::json!([0, 0, 10, 10]));
    let png = dir.path().join("side.png");
    let run = rectilis(&["--json", "render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 0, "{}", run.stderr);

    let mut v = v;
    v["cell"] = serde_json::json!("NO_SUCH_CELL");
    fs::write(&doc, v.to_string()).unwrap();
    let run = rectilis(&["render", "--view", s(&doc), "--png", s(&png)]);
    assert_ne!(run.code, 0);
    assert!(run.stderr.contains("NO_SUCH_CELL"), "{}", run.stderr);
}

/// Every command that chooses the top cell itself refuses a layout with no single top by the same
/// two codes, so a caller can tell "name one" from "there is none" without reading the message.
#[test]
fn no_single_top_has_the_same_code_on_every_command() {
    let dir = tempfile::tempdir().unwrap();
    let two_tops = layout(dir.path(), false);
    let empty = dir.path().join("empty.gds");
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![],
    };
    fs::write(&empty, library_bytes(&lib).expect("serialise")).expect("write");
    let png = dir.path().join("out.png");
    for (gds, code) in [(&two_tops, "several_top_cells"), (&empty, "no_top_cell")] {
        for args in [
            vec!["--json", "view", s(gds)],
            vec![
                "--json",
                "render",
                s(gds),
                "--png",
                s(&png),
                "--box",
                "0,0,10,10",
            ],
            vec!["--json", "diff", s(gds), s(gds)],
        ] {
            let run = rectilis(&args);
            assert_eq!(run.code, 1, "{args:?}: {} {}", run.stdout, run.stderr);
            assert_eq!(run.json()["code"], code, "{args:?}: {}", run.stdout);
        }
    }
}

fn label(s: &str, x: i64, y: i64) -> Element {
    Element::Text(Text {
        layer: 5,
        texttype: 0,
        string: s.into(),
        origin: Point::new(x, y),
        strans: Strans::default(),
        presentation: 0,
        properties: vec![],
    })
}

fn sref(name: &str, x: i64, y: i64) -> Element {
    Element::Sref(Sref {
        sname: name.into(),
        origin: Point::new(x, y),
        strans: Strans::default(),
        properties: vec![],
    })
}

/// `TOP`, 100,000 units (100 um) square, places `LEAF` (1,000 by 500) at (10,000, 20,000) and at
/// (60,000, 70,000), and has a `CLK` label at (50,000, 40,000) and two `VDD` labels.
fn places(dir: &Path) -> PathBuf {
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "LEAF".to_string(),
                elements: vec![rect(1, 0, 0, 1000, 500)],
            },
            Structure {
                name: "TOP".to_string(),
                elements: vec![
                    rect(2, 0, 0, 100_000, 100_000),
                    sref("LEAF", 10_000, 20_000),
                    sref("LEAF", 60_000, 70_000),
                    label("CLK", 50_000, 40_000),
                    label("VDD", 1_000, 1_000),
                    label("VDD", 99_000, 99_000),
                ],
            },
        ],
    };
    let path = dir.join("places.gds");
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

/// The box of the view `rectilis view FILE --at PLACE [more]` prints.
fn view_box(file: &Path, at: &str, more: &[&str]) -> Value {
    let mut args = vec!["view", s(file), "--at", at];
    args.extend_from_slice(more);
    let run = rectilis(&args);
    assert_eq!(run.code, 0, "{at}: {}", run.stderr);
    let doc: Value = serde_json::from_str(&run.stdout).unwrap();
    doc["box"].clone()
}

#[test]
fn at_frames_a_point_a_box_a_label_and_a_cell() {
    let dir = tempfile::tempdir().unwrap();
    let gds = places(dir.path());
    // A point: a square ten micrometres across, centred on it, in units or in lengths.
    assert_eq!(
        view_box(&gds, "30000,-2000", &[]),
        serde_json::json!([25000, -7000, 35000, 3000])
    );
    assert_eq!(
        view_box(&gds, "30um,-2um", &[]),
        serde_json::json!([25000, -7000, 35000, 3000])
    );
    // A box as it is, and with --box the view is that size, centred on the place.
    assert_eq!(
        view_box(&gds, "1,2,301,402", &[]),
        serde_json::json!([1, 2, 301, 402])
    );
    assert_eq!(
        view_box(&gds, "30000,-2000", &["--box", "0,0,400,200"]),
        serde_json::json!([29800, -2100, 30200, -1900])
    );
    // A label is shown as a point is.
    assert_eq!(
        view_box(&gds, "CLK", &[]),
        serde_json::json!([45000, 35000, 55000, 45000])
    );
    // A placement is framed among its neighbours, three times its box each way.
    assert_eq!(
        view_box(&gds, "LEAF", &["--pick", "2"]),
        serde_json::json!([59000, 69500, 62000, 71000])
    );
}

#[test]
fn at_lists_several_places_for_pick_and_names_what_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let gds = places(dir.path());
    let run = rectilis(&["--json", "view", s(&gds), "--at", "VDD"]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    let e = run.json();
    assert_eq!(e["code"], "several_places");
    assert_eq!(e["truncated"], false);
    assert_eq!(
        e["places"],
        serde_json::json!([
            {"pick": 1, "kind": "text", "text": "VDD", "layer": 5, "texttype": 0, "at": [1000, 1000]},
            {"pick": 2, "kind": "text", "text": "VDD", "layer": 5, "texttype": 0, "at": [99000, 99000]},
        ])
    );
    // The same without --json names them in the message.
    let run = rectilis(&["view", s(&gds), "--at", "VDD"]);
    assert_eq!(run.code, 1);
    assert!(
        run.stderr.contains("--pick") && run.stderr.contains("(99000, 99000)"),
        "{}",
        run.stderr
    );
    // A pick past the list is refused; a pick in it writes the view and says which place.
    let run = rectilis(&["--json", "view", s(&gds), "--at", "VDD", "--pick", "3"]);
    assert_eq!(run.json()["code"], "invalid_argument");
    let out = dir.path().join("vdd.json");
    let run = rectilis(&[
        "--json",
        "view",
        s(&gds),
        "--at",
        "VDD",
        "--pick",
        "2",
        "--out",
        s(&out),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["at"]["at"], serde_json::json!([99000, 99000]));
    // Nothing of that name: its own code, which a caller can tell from a mistyped option.
    let run = rectilis(&["--json", "view", s(&gds), "--at", "GND"]);
    assert_eq!(run.code, 1);
    assert_eq!(run.json()["code"], "place_not_found");
    // --pick means nothing without --at.
    assert_eq!(rectilis(&["view", s(&gds), "--pick", "1"]).code, 1);
}

/// A revision of `layout`: the first shape grown up by twenty units, in `rev.gds` beside it.
fn revision(dir: &Path) -> PathBuf {
    let lib = Library {
        name: "LIB".to_string(),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures: vec![
            Structure {
                name: "TOP".to_string(),
                elements: vec![
                    rect(1, 0, 0, 100, 120),
                    rect(2, 50, 50, 150, 150),
                    rect(3, 195, 195, 200, 200),
                ],
            },
            Structure {
                name: "SIDE".to_string(),
                elements: vec![rect(1, 0, 0, 10, 10)],
            },
        ],
    };
    let path = dir.join("rev.gds");
    fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
    path
}

/// The RGB of each pixel of a PNG, row by row from the top.
fn rgb(png: &Path) -> (u32, Vec<[u8; 3]>) {
    let pixmap = tiny_skia::Pixmap::decode_png(&fs::read(png).unwrap()).unwrap();
    let pixels = pixmap
        .pixels()
        .iter()
        .map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue()]
        })
        .collect();
    (pixmap.width(), pixels)
}

/// `view --against --show one` names the second file beside the first, and `render --view` of that
/// document draws the difference over the picture of the first: the pixels over the change move
/// and those far from it do not.
#[test]
fn a_view_against_a_second_file_shown_one_at_a_time_outlines_the_difference_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let rev = revision(dir.path());
    let (plain, compared) = (dir.path().join("plain.json"), dir.path().join("vs.json"));
    for (doc, more) in [
        (&plain, &[][..]),
        (&compared, &["--against", s(&rev), "--show", "one"][..]),
    ] {
        let mut args = vec![
            "--json",
            "view",
            s(&gds),
            "--top",
            "TOP",
            "--box",
            "0,0,200,200",
        ];
        args.extend_from_slice(more);
        args.extend_from_slice(&["--out", s(doc)]);
        let run = rectilis(&args);
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
    let doc: Value = serde_json::from_str(&fs::read_to_string(&compared).unwrap()).unwrap();
    assert_eq!(doc["against"]["path"], "rev.gds");
    assert_eq!(doc["against"]["show"], "one");
    assert_eq!(doc["file"]["path"], "chip.gds");

    let (without, with) = (dir.path().join("plain.png"), dir.path().join("vs.png"));
    for (doc, png) in [(&plain, &without), (&compared, &with)] {
        let run = rectilis(&[
            "--json",
            "render",
            "--view",
            s(doc),
            "--png",
            s(png),
            "--width",
            "200",
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        if doc == &compared {
            assert_eq!(run.json()["difference"]["pieces"], 1, "{}", run.stdout);
            assert_eq!(run.json()["difference"]["show"], "one");
            assert_eq!(run.json()["difference"]["complete"], true);
        } else {
            assert!(run.json().get("difference").is_none());
        }
    }
    let (width, a) = rgb(&without);
    let (_, b) = rgb(&with);
    let at = |pixels: &[[u8; 3]], x: u32, y: u32| pixels[(y * width + x) as usize];
    // The change is x 0..100, y 100..120: rows 80 to 99 of a picture 200 high, y going down.
    let over: Vec<(u32, u32)> = (80..100)
        .flat_map(|y| (0..100).map(move |x| (x, y)))
        .collect();
    assert!(
        over.iter()
            .any(|&(x, y)| at(&b, x, y) == rectilis_index::style::FINDING),
        "the difference is outlined over the change"
    );
    for y in 0..200 {
        for x in 0..200 {
            let near = x <= 101 && (78..=101).contains(&y);
            if !near {
                assert_eq!(
                    at(&a, x, y),
                    at(&b, x, y),
                    "pixel {x},{y} is far from the change"
                );
            }
        }
    }
}

/// Two layouts of one 1000 x 1000 cell on layer 1: a square only the first holds, one only the
/// second holds, and one they share, in `first.gds` and `second.gds`.
fn sided_pair(dir: &Path) -> (PathBuf, PathBuf) {
    let write = |name: &str, own: Element| {
        let lib = Library {
            name: "LIB".to_string(),
            user_units_per_dbu: 1e-3,
            meters_per_dbu: 1e-9,
            structures: vec![Structure {
                name: "TOP".to_string(),
                elements: vec![own, rect(1, 600, 100, 800, 300), rect(2, 0, 0, 1000, 1000)],
            }],
        };
        let path = dir.join(name);
        fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
        path
    };
    (
        write("first.gds", rect(1, 100, 100, 300, 300)),
        write("second.gds", rect(1, 600, 600, 800, 800)),
    )
}

/// Where the pixels of each side's colour are in a picture of the whole 1000 x 1000 cell drawn
/// 100 pixels wide: `(only the first, only the second, shared)` counts of `(orange, blue)`
/// pixels in each square, and the same two counts outside all three.
type Sides = [(usize, usize); 4];

fn sides_in(png: &Path) -> Sides {
    let (width, pixels) = rgb(png);
    let mut out = [(0, 0); 4];
    for (i, [r, g, b]) in pixels.iter().map(|p| p.map(i32::from)).enumerate() {
        let (x, y) = (i as u32 % width, i as u32 / width);
        // Picture rows go down: a square from y 100 to 300 is rows 70 to 89.
        let inside = |x0: u32, y0: u32| (x0..x0 + 20).contains(&x) && (y0..y0 + 20).contains(&y);
        let at = if inside(10, 70) {
            0
        } else if inside(60, 20) {
            1
        } else if inside(60, 70) {
            2
        } else {
            3
        };
        // Orange and not the findings' red, which has no green.
        if r - b > 100 && g > 60 {
            out[at].0 += 1;
        }
        if b - r > 80 {
            out[at].1 += 1;
        }
    }
    out
}

/// A view of two layouts shows both by default: the first dimmed, what only the first covers in
/// orange and what only the second covers in blue, and nothing of either colour on what the two
/// share or anywhere else. The other way round, the colours change places; shown one at a time,
/// neither colour is drawn.
#[test]
fn a_view_of_two_layouts_shows_both_with_each_side_in_its_own_colour() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = sided_pair(dir.path());
    let draw = |a: &Path, b: &Path, more: &[&str], name: &str| {
        let doc = dir.path().join(format!("{name}.json"));
        let mut args = vec!["view", s(a), "--box", "0,0,1000,1000", "--against", s(b)];
        args.extend_from_slice(more);
        args.extend_from_slice(&["--out", s(&doc)]);
        let run = rectilis(&args);
        assert_eq!(run.code, 0, "{}", run.stderr);
        let png = dir.path().join(format!("{name}.png"));
        let run = rectilis(&[
            "--json",
            "render",
            "--view",
            s(&doc),
            "--png",
            s(&png),
            "--width",
            "100",
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        (sides_in(&png), run.json()["difference"].clone())
    };

    let (sides, report) = draw(&first, &second, &[], "both");
    let [(orange, none), (no, blue), shared, elsewhere] = sides;
    assert!(orange >= 300 && blue >= 300, "{sides:?}");
    assert_eq!(
        (none, no, shared, elsewhere),
        (0, 0, (0, 0), (0, 0)),
        "{sides:?}"
    );
    assert_eq!(report["show"], "both");
    assert_eq!(report["first"]["pieces"], 1);
    assert_eq!(report["first"]["colour"], "e69f00");
    assert!(
        report["first"]["file"]
            .as_str()
            .unwrap()
            .ends_with("first.gds")
    );
    assert_eq!(report["second"]["pieces"], 1);
    assert_eq!(report["second"]["colour"], "0072b2");
    assert!(
        report["second"]["file"]
            .as_str()
            .unwrap()
            .ends_with("second.gds")
    );

    let (swapped, _) = draw(&second, &first, &[], "swapped");
    assert_eq!(
        (
            swapped[0].1 >= 300,
            swapped[1].0 >= 300,
            swapped[0].0,
            swapped[1].1
        ),
        (true, true, 0, 0),
        "the sides change places: {swapped:?}"
    );

    let (one, report) = draw(&first, &second, &["--show", "one"], "one");
    assert_eq!(one, [(0, 0); 4], "{one:?}");
    assert_eq!(report["first"]["colour"], "ff0000");
}

/// The findings of `--annotate` are drawn last, as the viewer draws them: showing both layouts
/// dims the layout under the difference and not the findings, which keep their full red.
#[test]
fn a_view_of_two_layouts_dims_the_layout_and_not_the_findings_over_it() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = sided_pair(dir.path());
    // A finding from 400 to 500 each way: the picture's columns 40 to 49 and rows 50 to 59.
    let findings = dir.path().join("chk.jsonl");
    let ring = serde_json::json!([[[400, 400], [500, 400], [500, 500], [400, 500]]]);
    fs::write(
        &findings,
        serde_json::json!({ "rule": "S", "piece": ring }).to_string() + "\n",
    )
    .unwrap();
    for show in [&[][..], &["--show", "one"][..]] {
        let doc = dir.path().join("ab.json");
        let mut args = vec![
            "view",
            s(&first),
            "--box",
            "0,0,1000,1000",
            "--against",
            s(&second),
        ];
        args.extend_from_slice(show);
        args.extend_from_slice(&["--out", s(&doc)]);
        assert_eq!(rectilis(&args).code, 0);
        let png = dir.path().join("ab.png");
        let run = rectilis(&[
            "render",
            "--view",
            s(&doc),
            "--png",
            s(&png),
            "--width",
            "100",
            "--annotate",
            s(&findings),
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        let (width, pixels) = rgb(&png);
        for (x, y) in [(40, 55), (49, 55), (45, 50), (45, 59)] {
            assert_eq!(
                pixels[(y * width + x) as usize],
                [255, 0, 0],
                "{show:?} at {x}, {y}"
            );
        }
    }
}

/// A layer the view hides hides its difference as well: the two differ only on layer 1, and a
/// view hiding it draws no piece of either side.
#[test]
fn a_layer_the_view_hides_is_not_coloured_by_its_difference() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = sided_pair(dir.path());
    let doc = dir.path().join("hidden.json");
    let run = rectilis(&[
        "view",
        s(&first),
        "--box",
        "0,0,1000,1000",
        "--against",
        s(&second),
        "--hide",
        "1/0",
        "--out",
        s(&doc),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let png = dir.path().join("hidden.png");
    let run = rectilis(&[
        "--json",
        "render",
        "--view",
        s(&doc),
        "--png",
        s(&png),
        "--width",
        "100",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["difference"]["pieces"], 0, "{}", run.stdout);
    assert_eq!(sides_in(&png), [(0, 0); 4]);
}

#[test]
fn a_view_against_other_bytes_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let rev = revision(dir.path());
    let doc = dir.path().join("v.json");
    let run = rectilis(&[
        "view",
        s(&gds),
        "--top",
        "TOP",
        "--against",
        s(&rev),
        "--out",
        s(&doc),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    fs::copy(&gds, &rev).unwrap();
    let png = dir.path().join("out.png");
    let run = rectilis(&["render", "--view", s(&doc), "--png", s(&png)]);
    assert_eq!(run.code, 1, "{}", run.stdout);
    assert!(
        run.stderr
            .contains("not the file the view compares against"),
        "{}",
        run.stderr
    );
    assert!(!png.exists());
}

/// `view --add` makes a list and adds to its end, naming each view by the place `--at` found
/// unless `--name` names it; `render --views` draws each view exactly as `render --view` of it
/// does, one picture each, named by its place in the list and its name.
#[test]
fn a_list_built_by_view_add_is_drawn_one_picture_a_view() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let list = dir.path().join("review.views.json");
    for (at, extra) in [
        (
            "10,10",
            vec!["--name", "Corner, lower left", "--note", "the first shape"],
        ),
        ("150,150", vec![]),
        ("0,0,200,200", vec!["--hide", "2/0"]),
    ] {
        let mut a = vec![
            "--json",
            "view",
            s(&gds),
            "--top",
            "TOP",
            "--at",
            at,
            "--add",
            s(&list),
        ];
        a.extend(extra);
        let run = rectilis(&a);
        assert_eq!(run.code, 0, "{}", run.stderr);
        assert!(run.json()["list"]["entry"].is_u64(), "{}", run.stdout);
    }
    let doc: Value = serde_json::from_str(&fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(doc["rectilis_views"], 1);
    let views = doc["views"].as_array().unwrap();
    let names: Vec<&str> = views.iter().map(|v| v["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Corner, lower left", "150,150", "0,0,200,200"]);
    assert_eq!(views[0]["note"], "the first shape");
    // Beside the layout, the list names it by its file name.
    assert!(
        views
            .iter()
            .all(|v| v["view"]["file"]["path"] == "chip.gds")
    );

    let out = dir.path().join("pictures");
    let run = rectilis(&[
        "--json",
        "render",
        "--views",
        s(&list),
        "--out",
        s(&out),
        "--width",
        "64",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let pictures = run.json()["pictures"].as_array().unwrap().clone();
    let files: Vec<String> = pictures
        .iter()
        .map(|p| {
            let png = PathBuf::from(p["png"].as_str().unwrap());
            png.file_name().unwrap().to_string_lossy().into_owned()
        })
        .collect();
    assert_eq!(
        files,
        [
            "01-corner-lower-left.png",
            "02-150-150.png",
            "03-0-0-200-200.png"
        ]
    );
    let mut listed: Vec<String> = fs::read_dir(&out)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    listed.sort();
    let mut expected = vec![".rectilis-pictures.json".to_string()];
    expected.extend(files.iter().cloned());
    assert_eq!(
        listed, expected,
        "one picture a view and the record of them, nothing else"
    );
    for (i, v) in views.iter().enumerate() {
        assert_eq!(pictures[i]["entry"], i + 1);
        assert_eq!(pictures[i]["name"], v["name"]);
        let one = dir.path().join(format!("one-{i}.json"));
        fs::write(&one, v["view"].to_string()).unwrap();
        let png = dir.path().join(format!("one-{i}.png"));
        let run = rectilis(&[
            "render",
            "--view",
            s(&one),
            "--png",
            s(&png),
            "--width",
            "64",
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        assert_eq!(
            fs::read(&png).unwrap(),
            fs::read(out.join(&files[i])).unwrap(),
            "view {}",
            i + 1
        );
    }
}

/// The folder `render --views` draws into: its pictures are the list's after every run, and
/// nothing it did not write is removed, neither a file of the user's nor a picture the user has
/// changed since.
#[test]
fn a_list_drawn_again_leaves_only_its_own_pictures_and_what_it_did_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let list = dir.path().join("review.views.json");
    for at in ["10,10", "150,150", "0,0,200,200"] {
        let run = rectilis(&[
            "view",
            s(&gds),
            "--top",
            "TOP",
            "--at",
            at,
            "--add",
            s(&list),
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
    let out = dir.path().join("pictures");
    let draw = || {
        let run = rectilis(&[
            "--json",
            "render",
            "--views",
            s(&list),
            "--out",
            s(&out),
            "--width",
            "32",
        ]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        run.json()
    };
    let listed = || {
        let mut names: Vec<String> = fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(draw()["removed"], serde_json::json!([]));
    fs::write(out.join("notes.txt"), "mine").unwrap();
    fs::write(out.join("09-mine.png"), "mine").unwrap();
    let mut changed = fs::read(out.join("03-0-0-200-200.png")).unwrap();
    changed.push(0);
    fs::write(out.join("03-0-0-200-200.png"), &changed).unwrap();

    // The second of three taken out of the list: the third becomes the second, and the first
    // is drawn again in place.
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&list).unwrap()).unwrap();
    doc["views"].as_array_mut().unwrap().remove(1);
    fs::write(&list, doc.to_string()).unwrap();
    let report = draw();
    assert_eq!(
        report["removed"],
        serde_json::json!(["02-150-150.png"]),
        "only the picture of the entry taken out: the changed one was not this command's to remove"
    );
    assert_eq!(
        listed(),
        [
            ".rectilis-pictures.json",
            "01-10-10.png",
            "02-0-0-200-200.png",
            "03-0-0-200-200.png",
            "09-mine.png",
            "notes.txt"
        ]
    );
    assert_eq!(fs::read(out.join("03-0-0-200-200.png")).unwrap(), changed);

    // The same list drawn again has nothing to take out.
    assert_eq!(draw()["removed"], serde_json::json!([]));
    assert_eq!(fs::read_to_string(out.join("notes.txt")).unwrap(), "mine");
    assert_eq!(fs::read_to_string(out.join("09-mine.png")).unwrap(), "mine");
}

/// The record is a file anyone can edit, so it is never trusted to say where a picture is: a name
/// that leaves the folder, and one that is a link to a file elsewhere, are not removed although
/// the record gives the hash of their bytes.
#[test]
fn a_record_cannot_name_a_file_outside_the_folder_for_removal() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let list = dir.path().join("l.views.json");
    let run = rectilis(&["view", s(&gds), "--top", "TOP", "--add", s(&list)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = dir.path().join("pictures");
    fs::create_dir_all(out.join("sub")).unwrap();
    let mine = b"mine";
    let hash: String = rectilis_index::hash::content_hash(mine)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let outside = dir.path().join("outside.png");
    let inner = out.join("sub").join("inner.png");
    fs::write(&outside, mine).unwrap();
    fs::write(&inner, mine).unwrap();
    let mut named = vec!["../outside.png", "sub/inner.png", s(&outside)];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, out.join("05-link.png")).unwrap();
        named.push("05-link.png");
    }
    let entries: Vec<Value> = named
        .iter()
        .map(|file| serde_json::json!({"file": file, "content_hash": hash}))
        .collect();
    fs::write(
        out.join(".rectilis-pictures.json"),
        serde_json::json!({"rectilis_pictures": 1, "pictures": entries}).to_string(),
    )
    .unwrap();

    let run = rectilis(&["--json", "render", "--views", s(&list), "--out", s(&out)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["removed"], serde_json::json!([]));
    assert_eq!(fs::read(&outside).unwrap(), mine);
    assert_eq!(fs::read(&inner).unwrap(), mine);
    #[cfg(unix)]
    assert!(out.join("05-link.png").is_symlink());
}

/// On a folder that ignores case, as macOS and Windows folders do by default, a record naming a
/// picture in capitals names the picture this run has just drawn; it is not taken out, since this
/// command writes its names in lower case only.
#[test]
fn a_record_cannot_name_a_picture_drawn_again_in_other_capitals() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let list = dir.path().join("l.views.json");
    let add = ["view", s(&gds), "--top", "TOP", "--name", "Top", "--add"];
    let run = rectilis(&[&add[..], &[s(&list)]].concat());
    assert_eq!(run.code, 0, "{}", run.stderr);
    let out = dir.path().join("pictures");
    let draw = || {
        let run = rectilis(&["--json", "render", "--views", s(&list), "--out", s(&out)]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        run.json()
    };
    draw();
    let record = out.join(".rectilis-pictures.json");
    let mut doc: Value = serde_json::from_str(&fs::read_to_string(&record).unwrap()).unwrap();
    let mut entry = doc["pictures"][0].clone();
    assert_eq!(entry["file"], "01-top.png", "{doc}");
    entry["file"] = "01-TOP.png".into();
    doc["pictures"].as_array_mut().unwrap().push(entry);
    fs::write(&record, doc.to_string()).unwrap();

    assert_eq!(draw()["removed"], serde_json::json!([]));
    assert!(out.join("01-top.png").is_file(), "the picture just drawn");
}

/// A list moved with its layout still opens it, since its paths are relative to its own folder;
/// a view of other bytes in it is refused by name, as `render --view` refuses one.
#[test]
fn a_list_moved_with_its_layout_still_draws_and_other_bytes_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let here = root.path().join("here");
    fs::create_dir(&here).unwrap();
    let gds = layout(&here, false);
    let list = here.join("l.views.json");
    let run = rectilis(&[
        "view",
        s(&gds),
        "--top",
        "TOP",
        "--add",
        s(&list),
        "--name",
        "all",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let moved = root.path().join("moved");
    fs::rename(&here, &moved).unwrap();
    let out = root.path().join("out");
    let list = moved.join("l.views.json");
    let run = rectilis(&[
        "render",
        "--views",
        s(&list),
        "--out",
        s(&out),
        "--width",
        "32",
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(out.join("01-all.png").is_file());

    layout(&moved, true);
    let run = rectilis(&[
        "render",
        "--views",
        s(&list),
        "--out",
        s(&out),
        "--width",
        "32",
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(
        run.stderr.contains("view 1 (all)")
            && run.stderr.contains("not the file the view was taken of"),
        "{}",
        run.stderr
    );
    assert!(
        out.join("01-all.png").is_file(),
        "a run that drew nothing took out the picture of the layout as it was"
    );
}

/// A view document given as a list, and a list given as a view, are each refused as the other,
/// with the code of input that could not be understood.
#[test]
fn a_view_and_a_list_are_refused_as_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let gds = layout(dir.path(), false);
    let doc = dir.path().join("v.json");
    let list = dir.path().join("l.json");
    assert_eq!(
        rectilis(&["view", s(&gds), "--top", "TOP", "--out", s(&doc)]).code,
        0
    );
    assert_eq!(
        rectilis(&["view", s(&gds), "--top", "TOP", "--add", s(&list)]).code,
        0
    );
    let png = dir.path().join("p.png");
    let run = rectilis(&["--json", "render", "--view", s(&list), "--png", s(&png)]);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert_eq!(run.json()["code"], "invalid_input");
    assert!(
        run.json()["error"]
            .as_str()
            .unwrap()
            .contains("is a list of views"),
        "{}",
        run.stdout
    );
    let out = dir.path().join("out");
    let run = rectilis(&["--json", "render", "--views", s(&doc), "--out", s(&out)]);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(
        run.json()["error"]
            .as_str()
            .unwrap()
            .contains("is a view document"),
        "{}",
        run.stdout
    );
    let run = rectilis(&["view", s(&gds), "--top", "TOP", "--add", s(&doc)]);
    assert_eq!(run.code, 1, "{}", run.stderr);
    assert!(run.stderr.contains("is a view document"), "{}", run.stderr);
    let run = rectilis(&[
        "view",
        s(&gds),
        "--top",
        "TOP",
        "--add",
        s(&list),
        "--name",
        " ",
    ]);
    assert_eq!(run.code, 1, "{}", run.stderr);
}

/// `--memory-budget` governs the picture of a view of two layouts and not its difference: a box
/// holding far more geometry than a thirty-second of the budget is drawn with its difference, as
/// a view was drawn before the difference had a bound of its own.
#[test]
fn the_memory_budget_does_not_refuse_the_difference_of_a_view() {
    let dir = tempfile::tempdir().unwrap();
    // 40,000 squares, about 3.5 MB of geometry a side by the walk's count; the second lacks one.
    let grid = |skip: bool| -> Vec<Element> {
        (0..200)
            .flat_map(|i| (0..200).map(move |j| (i, j)))
            .filter(|&(i, j)| !(skip && i == 7 && j == 9))
            .map(|(i, j)| rect(1, i * 20, j * 20, i * 20 + 10, j * 20 + 10))
            .collect()
    };
    let write = |name: &str, elements: Vec<Element>| {
        let lib = Library {
            name: "LIB".to_string(),
            user_units_per_dbu: 1e-3,
            meters_per_dbu: 1e-9,
            structures: vec![Structure {
                name: "TOP".to_string(),
                elements,
            }],
        };
        let path = dir.path().join(name);
        fs::write(&path, library_bytes(&lib).expect("serialise")).expect("write");
        path
    };
    let (first, second) = (
        write("first.gds", grid(false)),
        write("second.gds", grid(true)),
    );
    let doc = dir.path().join("v.json");
    let run = rectilis(&[
        "view",
        s(&first),
        "--box",
        "0,0,4000,4000",
        "--against",
        s(&second),
        "--out",
        s(&doc),
    ]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let png = dir.path().join("v.png");
    let draw = |budget: &str| {
        rectilis(&[
            "--json",
            "--memory-budget",
            budget,
            "render",
            "--view",
            s(&doc),
            "--png",
            s(&png),
            "--width",
            "200",
        ])
    };
    let room = draw("67108864");
    assert_eq!(room.code, 0, "{}{}", room.stdout, room.stderr);
    assert_eq!(room.json()["difference"]["pieces"], 1);
    assert_eq!(room.json()["difference"]["first"]["pieces"], 1);
}

/// `rectilis` run in the folder `cwd`.
fn rectilis_in(cwd: &Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_rectilis"))
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run rectilis");
    Run {
        code: out.status.code().expect("exit code"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// The layout path each entry of the list at `path` holds, as the file writes it.
fn listed_paths(path: &Path) -> Vec<String> {
    let doc: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    doc["views"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["view"]["file"]["path"].as_str().unwrap().to_string())
        .collect()
}

/// Adding to a list from another folder while a layout it names is away leaves that entry as it
/// was written, and it opens the layout again once the layout is back.
#[test]
fn adding_to_a_list_from_elsewhere_keeps_an_entry_whose_layout_is_away() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let rev = root.join("rev");
    fs::create_dir(&rev).unwrap();
    let inside = layout(&rev, false);
    let elsewhere = layout(&root, true);
    let run = rectilis_in(
        &rev,
        &[
            "view",
            "chip.gds",
            "--top",
            "TOP",
            "--box",
            "0,0,10,10",
            "--add",
            "l.json",
        ],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    let away = rev.join("chip.away");
    fs::rename(&inside, &away).unwrap();
    for _ in 0..2 {
        let run = rectilis_in(
            &root,
            &[
                "view",
                s(&elsewhere),
                "--top",
                "TOP",
                "--box",
                "0,0,10,10",
                "--add",
                "rev/l.json",
            ],
        );
        assert_eq!(run.code, 0, "{}", run.stderr);
    }
    fs::rename(&away, &inside).unwrap();
    let paths = listed_paths(&rev.join("l.json"));
    assert_eq!(paths[0], "chip.gds", "{paths:?}");
    let run = rectilis_in(
        &root,
        &[
            "render",
            "--views",
            "rev/l.json",
            "--out",
            s(&root.join("pics")),
        ],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
}

/// A list added to through a link in another folder is the list the link names: its entries are
/// written relative to its own folder, its lock is beside it, and the link stays a link.
#[cfg(unix)]
#[test]
fn a_list_added_to_through_a_link_is_the_list_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (real, links) = (root.join("m2"), root.join("m2l"));
    fs::create_dir(&real).unwrap();
    fs::create_dir(&links).unwrap();
    layout(&real, false);
    let run = rectilis_in(
        &real,
        &[
            "view",
            "chip.gds",
            "--top",
            "TOP",
            "--box",
            "0,0,10,10",
            "--add",
            "l.json",
        ],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    let alias = links.join("alias.json");
    std::os::unix::fs::symlink("../m2/l.json", &alias).unwrap();
    let run = rectilis_in(
        &root,
        &[
            "view",
            "m2/chip.gds",
            "--top",
            "TOP",
            "--box",
            "0,0,20,20",
            "--add",
            "m2l/alias.json",
        ],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(listed_paths(&real.join("l.json")), ["chip.gds", "chip.gds"]);
    assert!(fs::symlink_metadata(&alias).unwrap().is_symlink());
    let strays: Vec<_> = fs::read_dir(&links)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != "alias.json")
        .collect();
    assert!(strays.is_empty(), "{strays:?}");
}

/// Writers adding to one list at once by two of its names each wait for the other: every entry
/// is kept.
#[cfg(unix)]
#[test]
fn adds_through_two_names_of_a_list_lose_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let chip = layout(&root, false);
    let list = root.join("real.views.json");
    let names: Vec<PathBuf> = ["a", "b"]
        .iter()
        .map(|folder| {
            fs::create_dir(root.join(folder)).unwrap();
            let name = root.join(folder).join(format!("{folder}.views.json"));
            std::os::unix::fs::symlink(&list, &name).unwrap();
            name
        })
        .collect();
    let run = rectilis(&["index", s(&chip)]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let writers: Vec<_> = (0..30)
        .map(|i| {
            Command::new(env!("CARGO_BIN_EXE_rectilis"))
                .args([
                    "--quiet",
                    "view",
                    s(&chip),
                    "--top",
                    "TOP",
                    "--box",
                    "0,0,10,10",
                    "--add",
                ])
                .arg(&names[i % 2])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut w in writers {
        assert!(w.wait().unwrap().success());
    }
    assert_eq!(listed_paths(&list).len(), 30);
}
