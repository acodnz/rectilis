// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis render --view` against the window's own picture of the same saved view, drawn from a
//! layer properties file. The window opens the view as `--view` opens it (`ViewerApp::open_view`,
//! which reads the layer file and applies the view's layers over it), and its still is drawn from
//! the window's source and the styles the window shows, at the view's own box: what is compared is
//! what a person opening the view would see, not a copy of how the window would style it.
//!
//! The `rectilis` binary of this build is needed (`cargo build -p rectilis-cli` makes it); without
//! it the tests fail, unless `RECTILIS_SKIP_RENDER_PARITY=1` says to skip them. With no GPU adapter
//! they skip, unless `RECTILIS_REQUIRE_GPU=1`.
mod common;

use std::fs;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use common::pictures::{
    EIGHTH_LIMIT, OUTLINE_LIMIT, SIDE, difference, failure_dir, mismatch, outline_mismatch,
    read_png, rule, write_png,
};
use eframe::egui;
use eframe::egui_wgpu::{self, RenderState};
use egui_kittest::Harness;
use egui_kittest::wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup};
use rectilis_fixtures::{cases, library_bytes, viewer_cases};
use rectilis_index::model::LayerKey;
use rectilis_index::view::{LayerFile, View};
use rectilis_index::{Index, IndexOptions, open_or_build};
use rectilis_viewer::app::{BACKGROUND, ViewerApp, ViewerArgs};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::camera::Camera;
use rectilis_viewer::document::DocState;
use rectilis_viewer::still::render_still_with;
use rectilis_viewer::ui::layers::LayerCount;

const WAIT: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------------------
// The window: one device for the binary, taken in turns, as `tests/lyp.rs` has it.
// ---------------------------------------------------------------------------------------

static TURN: Mutex<()> = Mutex::new(());
static BASE: OnceLock<Option<RenderState>> = OnceLock::new();

fn shared_state() -> Option<(RenderState, MutexGuard<'static, ()>)> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let base = BASE.get_or_init(|| {
        catch_unwind(|| {
            create_render_state(
                default_wgpu_setup(),
                egui_wgpu::RendererOptions::PREDICTABLE,
            )
        })
        .ok()
    });
    if base.is_none() {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found"
        );
        eprintln!("skipped: no GPU adapter");
    }
    let base = base.as_ref()?;
    let renderer = egui_wgpu::Renderer::new(
        &base.device,
        base.target_format,
        egui_wgpu::RendererOptions::PREDICTABLE,
    );
    let state = RenderState {
        renderer: Arc::new(egui::mutex::RwLock::new(renderer)),
        ..base.clone()
    };
    Some((state, turn))
}

struct Window {
    h: Harness<'static, ViewerApp>,
    rs: RenderState,
    _turn: MutexGuard<'static, ()>,
}

impl Window {
    /// The window opened on `state`'s device on the view document `doc`, the layout's index at
    /// `index`, with `--lyp` when `lyp` is given, settled.
    fn on_view(
        (rs, turn): (RenderState, MutexGuard<'static, ()>),
        doc: &Path,
        index: &Path,
        lyp: Option<&Path>,
    ) -> Window {
        let args = ViewerArgs {
            file: None,
            index: Some(index.to_path_buf()),
            budget: ViewerBudget::split(1 << 30).expect("the minimum budget"),
            threads: 2,
            lyp: lyp.map(Path::to_path_buf),
            view: Some(doc.to_path_buf()),
            views: None,
            findings: None,
            against: None,
        };
        let app = ViewerApp::with_render_state(args, &rs);
        let h = Harness::builder()
            .renderer(WgpuTestRenderer::from_render_state(rs.clone()))
            .with_size(egui::vec2(800.0, 600.0))
            .with_pixels_per_point(1.0)
            .with_render_every_step(true)
            .with_render_cursor(false)
            .build_ui_state(|ui, app: &mut ViewerApp| app.show(ui), app);
        let mut w = Window { h, rs, _turn: turn };
        w.settle();
        w
    }

    fn app(&self) -> &ViewerApp {
        self.h.state()
    }

    fn settle(&mut self) {
        let started = Instant::now();
        loop {
            self.h.step();
            let app = self.h.state();
            if matches!(app.document_state(), Some(DocState::Ready))
                && app.settled()
                && app.layer_panel().is_some_and(|p| {
                    p.rows()
                        .iter()
                        .all(|r| matches!(r.count, LayerCount::Known(_)))
                })
            {
                return;
            }
            assert!(
                started.elapsed() < WAIT,
                "gave up waiting for a settled view"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The window's still of `window` (`[x1, y1, x2, y2]` dbu) at `SIDE` x `SIDE`, drawn from the
    /// source and the styles the window shows.
    fn still(&self, window: [i64; 4]) -> Vec<u8> {
        let app = self.app();
        let [x1, y1, x2, y2] = window;
        // The box's centre, exact: in 1/65,536 of a dbu, half the sum is `sum << 15`.
        let centre = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi)) << 15;
        let cam = Camera::new(
            (centre(x1, x2), centre(y1, y2)),
            (x2 - x1) as f64 / f64::from(SIDE),
            [SIDE, SIDE],
        );
        render_still_with(
            &self.rs.device,
            &self.rs.queue,
            app.error_sink(),
            app.source().expect("a source"),
            &app.shape().expect("a shape"),
            &cam,
            app.styles(),
            BACKGROUND,
        )
        .expect("a still")
    }
}

// ---------------------------------------------------------------------------------------
// The command line.
// ---------------------------------------------------------------------------------------

/// The `rectilis` binary of this build: the one beside this test's own profile (a test binary is
/// `target/<profile>/deps/<name>`), so a release test is never compared with a debug binary built
/// later, or the other way round. Its absence fails the test, since a parity test that passes
/// without the picture it compares against says nothing; `RECTILIS_SKIP_RENDER_PARITY=1` skips
/// instead, with a note.
fn rectilis_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().expect("the test binary's path");
    let profile = exe
        .parent()
        .and_then(Path::parent)
        .expect("a test binary under target/<profile>/deps");
    let found = Some(profile.join(format!("rectilis{}", std::env::consts::EXE_SUFFIX)))
        .filter(|p| p.is_file());
    if found.is_none() {
        assert!(
            std::env::var("RECTILIS_SKIP_RENDER_PARITY").as_deref() == Ok("1"),
            "no rectilis binary in {}: build it with cargo build -p rectilis-cli (with --release \
             for a release test), or set RECTILIS_SKIP_RENDER_PARITY=1 to skip the comparison",
            profile.display()
        );
        eprintln!("skipped: no rectilis binary, and RECTILIS_SKIP_RENDER_PARITY=1");
    }
    found
}

/// `rectilis render --view` of `doc` at `SIDE` pixels across, with `--lyp` when `lyp` is given,
/// as RGBA8.
fn render(binary: &Path, index: &Path, doc: &Path, dir: &Path, lyp: Option<&Path>) -> Vec<u8> {
    let png = dir.join("render.png");
    let mut command = std::process::Command::new(binary);
    command
        .arg("--quiet")
        .arg("--index")
        .arg(index)
        .args(["--json", "render", "--view"])
        .arg(doc)
        .args(["--width", &SIDE.to_string(), "--png"])
        .arg(&png);
    if let Some(lyp) = lyp {
        command.arg("--lyp").arg(lyp);
    }
    let out = command.output().expect("rectilis runs");
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{report} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !report.contains("\"colours\""),
        "render reports colours as not drawn: {report}"
    );
    read_png(&png)
}

// ---------------------------------------------------------------------------------------
// The comparison.
// ---------------------------------------------------------------------------------------

/// A fixture written out and indexed, for a view of it.
struct Layout {
    dir: tempfile::TempDir,
    gds: PathBuf,
    idx: PathBuf,
    index: Index,
}

impl Layout {
    fn new(fixture: &str) -> Layout {
        let case = cases()
            .into_iter()
            .chain(viewer_cases())
            .find(|c| c.name == fixture)
            .unwrap_or_else(|| panic!("no fixture named {fixture}"));
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let gds = dir.path().join(format!("{fixture}.gds"));
        fs::write(&gds, library_bytes(&case.library).unwrap()).unwrap();
        Layout::at(dir, gds)
    }

    fn at(dir: tempfile::TempDir, gds: PathBuf) -> Layout {
        let idx = gds.with_extension("rctidx");
        let (index, _) =
            open_or_build(&gds, Some(&idx), &IndexOptions::default(), &mut |_| {}).unwrap();
        Layout {
            dir,
            gds,
            idx,
            index,
        }
    }

    fn layers(&self) -> Vec<LayerKey> {
        self.index.layers().unwrap()
    }

    /// The top's box.
    fn bbox(&self) -> rectilis_geom::Rect {
        let top = self.index.top_cells()[0];
        self.index
            .cell(top)
            .unwrap()
            .bbox
            .expect("a box for the top")
    }

    /// The central eighth of the top's box, as the golden views take it.
    fn eighth(&self) -> [i64; 4] {
        let b = self.bbox();
        rule([b.min.x, b.min.y, b.max.x, b.max.y])[1]
    }
}

/// A layer properties file for `keys`: a fill and a stipple by turn on every layer, built in or
/// the file's own, and an outline on every other one, of widths 1 to 4 by turn; with `lines`,
/// each outline dashed by a built-in line style or the file's own.
fn kit(keys: &[LayerKey], lines: bool) -> String {
    let mut text = String::from("<layer-properties>\n");
    for (i, k) in keys.iter().enumerate() {
        let stipple = ["I0", "I3", "I5", "C0", "I9"][i % 5];
        let mut frame = String::new();
        if i % 2 == 0 {
            frame = format!(
                "<frame-color>#ffffff</frame-color><width>{}</width>",
                1 + (i / 2) % 4
            );
            if lines {
                let line = ["I1", "I2", "C0", "I3"][(i / 2) % 4];
                frame.push_str(&format!("<line-style>{line}</line-style>"));
            }
        }
        text.push_str(&format!(
            "<properties><source>{}/{}</source><fill-color>#{:02x}80{:02x}</fill-color>\
             <dither-pattern>{stipple}</dither-pattern>{frame}</properties>\n",
            k.layer,
            k.datatype,
            (i * 37) % 256,
            255 - (i * 53) % 256
        ));
    }
    text.push_str(
        "<custom-dither-pattern><pattern><line>**..</line><line>.**.</line><line>..**</line>\
         <line>*..*</line></pattern><order>1</order></custom-dither-pattern>\n\
         <custom-line-style><pattern>***..*..</pattern><order>1</order></custom-line-style>\n\
         </layer-properties>\n",
    );
    text
}

/// `kit` with every outline taken out: the same layer file but for its frame colours.
fn without_outlines(kit: &str) -> String {
    let mut out = String::with_capacity(kit.len());
    let mut rest = kit;
    while let Some(at) = rest.find("<frame-color>") {
        out.push_str(&rest[..at]);
        let end = rest[at..]
            .find("</frame-color>")
            .expect("a closed frame colour");
        rest = &rest[at + end + "</frame-color>".len()..];
    }
    out.push_str(rest);
    out
}

/// `kit` with every fill colour turned to its opposite.
fn recoloured(kit: &str) -> String {
    const TAG: &str = "<fill-color>#";
    let mut out = String::with_capacity(kit.len());
    let mut rest = kit;
    while let Some(at) = rest.find(TAG) {
        let start = at + TAG.len();
        let colour = u32::from_str_radix(&rest[start..start + 6], 16).expect("#rrggbb");
        out.push_str(&rest[..start]);
        out.push_str(&format!("{:06x}", colour ^ 0xff_ffff));
        rest = &rest[start + 6..];
    }
    out.push_str(rest);
    out
}

/// How far a view drawn by the window is from `rectilis render --view` of it.
#[derive(Debug)]
struct Parity {
    /// The share of the picture's pixels that differ over the tolerance, in per cent.
    picture: f64,
    /// The share of the outline band one of the two outlines alone ([`outline_mismatch`]), and
    /// the band's pixels; `None` when neither draws an outline in the view.
    outline: Option<(f64, usize)>,
}

/// Saves a view of `window` on `layout` drawn from the layer properties file holding `kit`, draws
/// it with `rectilis render --view` and with the window that opened it, and measures how far the
/// two are apart: over the whole picture, and over the pixels the outlines change, found by
/// rendering the view a second time from the same file without its outlines. The pictures are
/// written under `target/golden-failures/` when either share is over its limit. `None` when the
/// test is skipped.
fn parity(name: &str, layout: &Layout, kit: &str, window: [i64; 4]) -> Option<Parity> {
    // A missing adapter skips (or fails, as it is asked to) before a missing binary fails.
    let state = shared_state()?;
    let binary = rectilis_binary()?;
    let [x1, y1, x2, y2] = window;
    let rect = rectilis_geom::Rect {
        min: rectilis_geom::Point::new(x1, y1),
        max: rectilis_geom::Point::new(x2, y2),
    };
    let save = |stem: &str, kit: &str| {
        let lyp = layout.dir.path().join(format!("{stem}.lyp"));
        fs::write(&lyp, kit).unwrap();
        let mut view = View::of_index(&layout.index, layout.gds.to_str().unwrap(), rect);
        view.layer_file = Some(LayerFile::of(lyp.to_str().unwrap()).unwrap());
        let doc = layout.dir.path().join(format!("{stem}.view.json"));
        view.write(&doc).unwrap();
        doc
    };
    let doc = save(name, kit);
    let plain_doc = save(&format!("{name}-plain"), &without_outlines(kit));
    let rendered = render(&binary, &layout.idx, &doc, layout.dir.path(), None);
    let plain = render(&binary, &layout.idx, &plain_doc, layout.dir.path(), None);
    let w = Window::on_view(state, &doc, &layout.idx, None);
    assert_eq!(w.app().lyp_error(), None, "{name}");
    let styles = w.app().styles();
    assert!(
        styles.iter().any(|s| s.frame.is_some()),
        "{name}: the window draws the file's outlines"
    );
    let still = w.still(window);
    let out = Parity {
        picture: mismatch(&still, &rendered),
        outline: outline_mismatch(&still, &rendered, &plain),
    };
    eprintln!(
        "{name}: {:.3} % of the picture mismatched (limit {EIGHTH_LIMIT} %), {} of the outline \
         band (limit {OUTLINE_LIMIT} %)",
        out.picture,
        out.outline.map_or("none".to_string(), |(s, n)| format!(
            "{s:.3} % of {n} pixels"
        )),
    );
    if out.picture > EIGHTH_LIMIT || out.outline.is_some_and(|(s, _)| s > OUTLINE_LIMIT) {
        let dir = failure_dir();
        write_png(&dir.join(format!("{name}-viewer.png")), &still);
        write_png(&dir.join(format!("{name}-render.png")), &rendered);
        write_png(&dir.join(format!("{name}-plain.png")), &plain);
        write_png(
            &dir.join(format!("{name}-diff.png")),
            &difference(&still, &rendered),
        );
    }
    Some(out)
}

/// [`parity`] held to the limits of a view inside a top, over the picture and over the outline
/// band; what it measured, or `None` when the test is skipped.
fn check(name: &str, layout: &Layout, kit: &str, window: [i64; 4]) -> Option<Parity> {
    let p = parity(name, layout, kit, window)?;
    let pictures = failure_dir();
    assert!(
        p.picture <= EIGHTH_LIMIT,
        "{name}: {:.3} % of the picture; pictures in {}",
        p.picture,
        pictures.display()
    );
    if let Some((share, band)) = p.outline {
        assert!(
            share <= OUTLINE_LIMIT,
            "{name}: {share:.3} % of the {band} pixels of the outline band; pictures in {}",
            pictures.display()
        );
    }
    Some(p)
}

/// [`check`], with an outline drawn in the view by at least one of the two.
fn check_outlined(name: &str, layout: &Layout, kit: &str, window: [i64; 4]) {
    if let Some(p) = check(name, layout, kit, window) {
        assert!(
            p.outline.is_some(),
            "{name}: neither surface outlines anything in the view"
        );
    }
}

/// A view saved with a layer file of this repository's own (stipples built in and the file's
/// own, outlines of several widths) on the boxes fixture: `rectilis render --view` draws what the
/// window draws, within the limit of a view inside a top.
#[test]
fn a_saved_view_with_stipples_and_outlines_renders_as_the_window_draws_it() {
    let layout = Layout::new("boxes_layers");
    let kit = kit(&layout.layers(), false);
    // The central eighth holds one box, of a layer the file gives no outline.
    check("boxes-styled-eighth", &layout, &kit, layout.eighth());
}

/// The sky130 kit's own layer file over the Caravel user project (both external fixtures,
/// `scripts/fetch-fixtures.sh`): a saved view drawn by `rectilis render --view` matches the
/// window within the limit of a view inside a top.
#[test]
fn a_saved_view_with_the_sky130_layers_renders_as_the_window_draws_it() {
    let root = rectilis_fixtures::external_dir::external_fixtures_dir();
    let gds = root.join("caravel_user_project/gds/user_proj_example.gds");
    let lyp = root.join("open_pdks_sky130/sky130.lyp");
    if !gds.is_file() || !lyp.is_file() {
        eprintln!("skipped: {} or {} is missing", gds.display(), lyp.display());
        return;
    }
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let copy = dir.path().join("caravel.gds");
    fs::copy(&gds, &copy).unwrap();
    let layout = Layout::at(dir, copy);
    let bbox = layout.bbox();
    let (cx, cy) = (
        (bbox.min.x + bbox.max.x).div_euclid(2),
        (bbox.min.y + bbox.max.y).div_euclid(2),
    );
    // 2^15 dbu across, 64 dbu a pixel: standard cells a few pixels across, outlines on most of
    // them, on the tile grid.
    let half = 1 << 14;
    let (cx, cy) = (cx - cx.rem_euclid(64), cy - cy.rem_euclid(64));
    let kit = fs::read_to_string(&lyp).unwrap();
    check_outlined(
        "caravel-sky130",
        &layout,
        &kit,
        [cx - half, cy - half, cx + half, cy + half],
    );
}

/// `[x1, y1, x2, y2]` of a square `side` dbu across centred on `(cx, cy)`.
fn square(cx: i64, cy: i64, side: i64) -> [i64; 4] {
    [
        cx - side / 2,
        cy - side / 2,
        cx + side - side / 2,
        cy + side - side / 2,
    ]
}

/// Off the tile grid by a fraction of a pixel, and at zooms that are not a power of two (three
/// and one and a half dbu a pixel, which no tile level draws one to one), the window places and
/// rounds every outline as `rectilis render` does: the ends of an edge are placed in the
/// picture's own pixels by one rule, not in a tile's.
#[test]
fn outlines_agree_off_the_tile_grid_and_at_any_zoom() {
    let layout = Layout::new("boxes_layers");
    let kit = kit(&layout.layers(), false);
    // Four dbu a pixel, the box moved by three dbu and one: three quarters and a quarter of a
    // pixel off the tile grid.
    check_outlined("boxes-off-grid", &layout, &kit, square(353, 201, 2048));
    check_outlined("boxes-three-a-pixel", &layout, &kit, square(351, 200, 1536));
    check_outlined("boxes-one-and-a-half", &layout, &kit, square(350, 199, 768));
}

/// Slanted outlined edges, at 45 degrees and at any angle, on and off the grid: both draw a
/// slanted edge's band the width across and run on by half the width past each end, the caps an
/// axis-aligned edge has.
#[test]
fn slanted_outlines_agree_and_end_as_square_ones_do() {
    for (fixture, centre) in [
        ("polygons_45", (525, 400)),
        ("polygons_any_angle", (770, 50)),
    ] {
        let layout = Layout::new(fixture);
        let kit = kit(&layout.layers(), false);
        let (cx, cy) = centre;
        check_outlined(
            &format!("{fixture}-on-grid"),
            &layout,
            &kit,
            square(cx, cy, 2048),
        );
        check_outlined(
            &format!("{fixture}-off-grid"),
            &layout,
            &kit,
            square(cx + 1, cy + 2, 1536),
        );
    }
}

/// Every copy of an array on an outlined layer is outlined in the window, instanced, as `rectilis
/// render` outlines it; at a zoom where the copies are under four pixels across, neither outlines
/// them.
#[test]
fn every_copy_of_an_outlined_array_is_outlined_alike() {
    let layout = Layout::new("aref_grid");
    let kit = kit(&layout.layers(), false);
    check_outlined("aref-outlined", &layout, &kit, square(20, 15, 512));
    check_outlined("aref-outlined-wide", &layout, &kit, square(470, 290, 2048));
    // Twelve dbu a pixel: each copy is about three pixels across on screen, though five pixels
    // of its tile, and neither surface outlines it.
    if let Some(p) = check("aref-small-copies", &layout, &kit, square(470, 290, 6144)) {
        assert_eq!(p.outline, None, "no copy under four pixels is outlined");
    }
}

/// Outlines with a line style: built-in dashes, dots and a dash and dot, and the file's own
/// pattern, drawn alike by the window and `rectilis render`, on and off the tile grid.
#[test]
fn dashed_outlines_agree() {
    let layout = Layout::new("boxes_layers");
    let kit = kit(&layout.layers(), true);
    check_outlined("boxes-dashed", &layout, &kit, square(350, 200, 1024));
    check_outlined(
        "boxes-dashed-off-grid",
        &layout,
        &kit,
        square(353, 201, 1536),
    );
    let slanted = Layout::new("polygons_45");
    let dashed = self::kit(&slanted.layers(), true);
    check_outlined(
        "polygons-45-dashed",
        &slanted,
        &dashed,
        square(525, 400, 1024),
    );
}

/// A GDSII library of one top cell `TOP` holding the rectangles `rects` (`[x0, y0, x1, y1]` in
/// dbu, 1 nm each) on layer 1/0, written out as bytes.
fn rects_gds(rects: &[[i32; 4]]) -> Vec<u8> {
    fn record(out: &mut Vec<u8>, kind: u8, data_type: u8, data: &[u8]) {
        out.extend(((4 + data.len()) as u16).to_be_bytes());
        out.extend([kind, data_type]);
        out.extend(data);
    }
    // An excess-64 real of eight bytes: a sign and exponent byte, then 56 bits of fraction.
    fn real8(mut v: f64) -> [u8; 8] {
        let mut e = 64u8;
        while v >= 1.0 {
            v /= 16.0;
            e += 1;
        }
        while v < 1.0 / 16.0 {
            v *= 16.0;
            e -= 1;
        }
        let m = (v * (1u64 << 56) as f64) as u64;
        let mut out = [0; 8];
        out[0] = e;
        out[1..].copy_from_slice(&m.to_be_bytes()[1..]);
        out
    }
    let date: Vec<u8> = [2026u16, 1, 1, 0, 0, 0]
        .repeat(2)
        .iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    let mut out = Vec::new();
    record(&mut out, 0x00, 0x02, &600u16.to_be_bytes());
    record(&mut out, 0x01, 0x02, &date);
    record(&mut out, 0x02, 0x06, b"LIB\0");
    let units: Vec<u8> = real8(1e-3).into_iter().chain(real8(1e-9)).collect();
    record(&mut out, 0x03, 0x05, &units);
    record(&mut out, 0x05, 0x02, &date);
    record(&mut out, 0x06, 0x06, b"TOP\0");
    for &[x0, y0, x1, y1] in rects {
        record(&mut out, 0x08, 0x00, &[]);
        record(&mut out, 0x0d, 0x02, &1u16.to_be_bytes());
        record(&mut out, 0x0e, 0x02, &0u16.to_be_bytes());
        let xy: Vec<u8> = [x0, y0, x1, y0, x1, y1, x0, y1, x0, y0]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        record(&mut out, 0x10, 0x03, &xy);
        record(&mut out, 0x11, 0x00, &[]);
    }
    record(&mut out, 0x07, 0x00, &[]);
    record(&mut out, 0x04, 0x00, &[]);
    out
}

/// An outline of `width` pixels on layer 1/0, over a blue fill.
fn wide_kit(width: u32) -> String {
    format!(
        "<layer-properties><properties><source>1/0</source><fill-color>#3366cc</fill-color>\
         <frame-color>#ffffff</frame-color><width>{width}</width></properties></layer-properties>\n"
    )
}

/// A wide outline lands whole on the pixels of the tiles beside its polygon at a zoom that is not
/// a power of two, where a tile pixel is smaller than a pixel of the screen: rectangles that
/// start 10 dbu past each seam of the 256-dbu tiles, outlined 16 pixels wide at 1.9 and 1.5 dbu
/// a pixel, draw as `rectilis render` draws them. The outline's reach is in pixels of the screen,
/// so a tile takes in twice as many of its own.
#[test]
fn wide_outlines_land_whole_at_tile_seams_at_any_zoom() {
    let rects: Vec<[i32; 4]> = (0..4)
        .flat_map(|k| {
            (0..4).map(move |j| [256 * k + 10, 256 * j + 10, 256 * k + 200, 256 * j + 200])
        })
        .collect();
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let gds = dir.path().join("seams.gds");
    fs::write(&gds, rects_gds(&rects)).unwrap();
    let layout = Layout::at(dir, gds);
    for width in [16, 9] {
        let kit = wide_kit(width);
        check_outlined(
            &format!("seams-w{width}-1.9"),
            &layout,
            &kit,
            [26, 26, 999, 999],
        );
        check_outlined(
            &format!("seams-w{width}-1.5"),
            &layout,
            &kit,
            square(500, 500, 768),
        );
    }
}

/// A view that names no layer file, opened in a window that loads one with `--lyp`, is drawn from
/// that file, and `rectilis render --view --lyp` draws it alike; a view that names another file is
/// drawn from the `--lyp` one by both, since it was asked for by name.
#[test]
fn a_view_without_a_layer_file_keeps_the_one_loaded_as_render_lyp_draws_it() {
    let Some(state) = shared_state() else { return };
    let Some(binary) = rectilis_binary() else {
        return;
    };
    let layout = Layout::new("boxes_layers");
    let kit = kit(&layout.layers(), false);
    let lyp = layout.dir.path().join("loaded.lyp");
    fs::write(&lyp, &kit).unwrap();
    // Another look for the same layers, which the view names and `--lyp` overrides.
    let other = layout.dir.path().join("named.lyp");
    fs::write(&other, recoloured(&without_outlines(&kit))).unwrap();
    let window = square(350, 200, 1024);
    let [x1, y1, x2, y2] = window;
    let rect = rectilis_geom::Rect {
        min: rectilis_geom::Point::new(x1, y1),
        max: rectilis_geom::Point::new(x2, y2),
    };
    let mut view = View::of_index(&layout.index, layout.gds.to_str().unwrap(), rect);
    let plain_doc = layout.dir.path().join("plain.view.json");
    view.write(&plain_doc).unwrap();
    view.layer_file = Some(LayerFile::of(other.to_str().unwrap()).unwrap());
    let named_doc = layout.dir.path().join("named.view.json");
    view.write(&named_doc).unwrap();
    let mut state = Some(state);
    let mut pictures = Vec::new();
    for (name, doc) in [("plain", &plain_doc), ("named", &named_doc)] {
        let rendered = render(&binary, &layout.idx, doc, layout.dir.path(), Some(&lyp));
        let w = Window::on_view(
            state.take().or_else(shared_state).expect("the device"),
            doc,
            &layout.idx,
            Some(&lyp),
        );
        assert_eq!(w.app().lyp_error(), None, "{name}");
        assert!(
            w.app().styles().iter().any(|s| s.frame.is_some()),
            "{name}: the window draws the outlines of the file --lyp loads"
        );
        let still = w.still(window);
        drop(w);
        let share = mismatch(&still, &rendered);
        eprintln!("lyp-{name}: {share:.3} % mismatched");
        assert!(share <= EIGHTH_LIMIT, "lyp-{name}: {share:.3} %");
        pictures.push(rendered);
    }
    assert_eq!(
        mismatch(&pictures[0], &pictures[1]),
        0.0,
        "--lyp wins over the view's own file"
    );
}
