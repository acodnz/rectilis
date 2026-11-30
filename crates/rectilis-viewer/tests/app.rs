// SPDX-License-Identifier: MIT OR Apache-2.0
//! The viewer window under `egui_kittest`, drawing with the harness's own device (I8).
//!
//! The harness gets a `RenderState` made here (Task 0's route 1): one device for the whole binary,
//! with a fresh egui renderer for each window, and the tests take turns on it, as Mesa's software
//! Vulkan driver crashes when several draw at once. Every window renders every step, so the
//! canvas's `prepare` (uploads, eviction, the frame) runs as it does in a real window.
//!
//! Waits are until-style: a test steps the window until a condition holds, with a ceiling, and
//! never sleeps on the hope that something has happened.
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::{self, RenderState};
use egui_kittest::kittest::Queryable;
use egui_kittest::wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup};
use egui_kittest::{Harness, SnapshotOptions};
use rectilis_fixtures::{
    LargeMode, LargeOptions, cases, generate_large, library_bytes, named_layers_oasis,
};
use rectilis_geom::{Point, Rect};
use rectilis_index::diff::Which;
use rectilis_index::locate::{Found, point_span};
use rectilis_index::model::LayerKey;
use rectilis_index::pick::{RepCopy, Target};
use rectilis_index::style::{DEPTH_CUT, FIRST_ONLY, SECOND_ONLY, SHARED_DIM, SIDE_FILL_ALPHA};
use rectilis_index::view::{
    Depth, LayerView, Measure, Show, View, ViewEntry, ViewList, full_path, portable_path,
};
use rectilis_viewer::app::{
    BACKGROUND, FIT_MARGIN, OUTLINE, PLACEMENTS, SELECTED, ViewerApp, ViewerArgs, ZOOM_BOX_MIN,
};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::camera::Camera;
use rectilis_viewer::difference::DifferenceState;
use rectilis_viewer::document::DocState;
use rectilis_viewer::gpu::DEVICE_LOST;
use rectilis_viewer::scene::SceneBuilder;
use rectilis_viewer::scene::SlotTable;
use rectilis_viewer::scheduler::DrawTile;
use rectilis_viewer::still::render_still_with;
use rectilis_viewer::tilekey::{TileKey, children, level_for_scale, parent, tiles_covering};
use rectilis_viewer::ui::canvas::tile_draws;
use rectilis_viewer::ui::commands::Command;
use rectilis_viewer::ui::findings::framing;
use rectilis_viewer::ui::inspect::rows;
use rectilis_viewer::ui::layers::LayerCount;

const WAIT: Duration = Duration::from_secs(120);

// ---------------------------------------------------------------------------------------
// The device and the windows.
// ---------------------------------------------------------------------------------------

static TURN: Mutex<()> = Mutex::new(());
static BASE: OnceLock<Option<RenderState>> = OnceLock::new();

fn require(found: bool) {
    if !found {
        assert!(
            std::env::var("RECTILIS_REQUIRE_GPU").as_deref() != Ok("1"),
            "RECTILIS_REQUIRE_GPU=1 and no GPU adapter was found"
        );
        eprintln!("skipped: no GPU adapter");
    }
}

/// A render state the harness can make, or `None` when there is no adapter (the harness's own
/// constructor panics then).
fn make_state() -> Option<RenderState> {
    catch_unwind(|| {
        create_render_state(
            default_wgpu_setup(),
            egui_wgpu::RendererOptions::PREDICTABLE,
        )
    })
    .ok()
}

/// The binary's device with a renderer no window has used, and the turn to use it.
fn shared_state() -> Option<(RenderState, MutexGuard<'static, ()>)> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let base = BASE.get_or_init(make_state);
    require(base.is_some());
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

fn build(
    rs: RenderState,
    turn: MutexGuard<'static, ()>,
    args: ViewerArgs,
    size: egui::Vec2,
    ppp: f32,
) -> Window {
    let app = ViewerApp::with_render_state(args, &rs);
    let h = Harness::builder()
        .renderer(WgpuTestRenderer::from_render_state(rs.clone()))
        .with_size(size)
        .with_pixels_per_point(ppp)
        .with_render_every_step(true)
        .with_render_cursor(false)
        .build_ui_state(|ui, app: &mut ViewerApp| app.show(ui), app);
    Window { h, rs, _turn: turn }
}

fn window_at(args: ViewerArgs, size: egui::Vec2, ppp: f32) -> Option<Window> {
    let (rs, turn) = shared_state()?;
    Some(build(rs, turn, args, size, ppp))
}

fn window(args: ViewerArgs) -> Option<Window> {
    window_at(args, egui::vec2(640.0, 480.0), 1.0)
}

fn args(file: Option<PathBuf>, index: Option<PathBuf>) -> ViewerArgs {
    ViewerArgs {
        file,
        index,
        budget: ViewerBudget::split(1 << 30).expect("the minimum budget"),
        threads: 2,
        lyp: None,
        view: None,
        views: None,
        findings: None,
        against: None,
    }
}

impl Window {
    fn app(&self) -> &ViewerApp {
        self.h.state()
    }

    fn app_mut(&mut self) -> &mut ViewerApp {
        self.h.state_mut()
    }

    /// Steps until `done` holds, or fails after [`WAIT`].
    fn until(&mut self, what: &str, done: impl Fn(&mut Harness<'static, ViewerApp>) -> bool) {
        let started = Instant::now();
        loop {
            self.h.step();
            if done(&mut self.h) {
                return;
            }
            assert!(
                started.elapsed() < WAIT,
                "gave up waiting for {what}; state {:?}, status {:?}",
                self.app().document_state(),
                self.app().status()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Until the index is in use, every visible tile is drawn exactly and the layer panel's counts
    /// are in (the panel is in the window's pictures).
    fn settle(&mut self) {
        self.until("a settled view", |h| {
            matches!(h.state().document_state(), Some(DocState::Ready))
                && h.state().settled()
                && h.state().layer_panel().is_some_and(|p| {
                    p.rows()
                        .iter()
                        .all(|r| matches!(r.count, LayerCount::Known(_)))
                })
        });
    }

    /// The physical pixel of the canvas under `pos` (points).
    fn px(&self, pos: egui::Pos2) -> [f32; 2] {
        let [left, top, _, _] = self.app().canvas_pixels().expect("a canvas");
        let ppp = self.h.ctx.pixels_per_point();
        [pos.x * ppp - left as f32, pos.y * ppp - top as f32]
    }

    fn world_at(&self, pos: egui::Pos2) -> Point {
        self.app().camera().screen_to_world(self.px(pos))
    }

    /// The point of the window, in points, over the world point `p`.
    fn pos_of(&self, p: Point) -> egui::Pos2 {
        let [left, top, _, _] = self.app().canvas_pixels().expect("a canvas");
        let ppp = self.h.ctx.pixels_per_point();
        let [x, y] = self.app().camera().world_to_screen(p);
        egui::pos2(
            (left as f32 + x as f32) / ppp,
            (top as f32 + y as f32) / ppp,
        )
    }

    /// A primary click at `pos`, pressed and let go without moving.
    fn click(&mut self, pos: egui::Pos2) {
        self.h.hover_at(pos);
        self.h.step();
        for pressed in [true, false] {
            self.h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            self.h.step();
        }
    }

    /// Clicks over the world point `p` and waits for the pick to answer.
    fn click_at(&mut self, p: Point) {
        let pos = self.pos_of(p);
        self.click(pos);
        self.until("the pick to answer", |h| !h.state().picking());
    }

    /// The middle of the canvas, in points.
    fn canvas_centre(&self) -> egui::Pos2 {
        let [left, top, w, h] = self.app().canvas_pixels().expect("a canvas");
        let ppp = self.h.ctx.pixels_per_point();
        egui::pos2(
            (left as f32 + w as f32 / 2.0) / ppp,
            (top as f32 + h as f32 / 2.0) / ppp,
        )
    }
}

// ---------------------------------------------------------------------------------------
// Files.
// ---------------------------------------------------------------------------------------

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn gds_case(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(format!("{name}.gds"));
    write_case(&path, name);
    path
}

fn write_case(path: &Path, name: &str) {
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .expect("a fixture case");
    fs::write(path, library_bytes(&case.library).unwrap()).unwrap();
}

/// A strict OASIS file of hierarchical copies of a small design, about `bytes` long.
fn strict_hierarchical(dir: &Path, bytes: u64) -> PathBuf {
    let seed = gds_case(dir, "deep_hierarchy");
    let out = dir.join("hier.oas");
    generate_large(
        &seed,
        &out,
        &LargeOptions {
            target_bytes: bytes,
            mode: LargeMode::Hierarchical,
            seed: 5,
            fill: false,
        },
    )
    .unwrap();
    out
}

/// A window on the `boxes_layers` fixture, with its index in the scratch directory.
fn boxes_window(dir: &Path) -> Option<Window> {
    boxes_window_at(dir, 1.0)
}

/// The same at a scale factor of `ppp`.
fn boxes_window_at(dir: &Path, ppp: f32) -> Option<Window> {
    let file = gds_case(dir, "boxes_layers");
    window_at(
        args(Some(file), Some(dir.join("boxes.rctidx"))),
        egui::vec2(640.0, 480.0),
        ppp,
    )
}

fn close(a: f64, b: f64, within: f64) -> bool {
    (a - b).abs() <= within
}

// ---------------------------------------------------------------------------------------
// Pan and zoom.
// ---------------------------------------------------------------------------------------

#[test]
fn drag_pans_view() {
    let dir = scratch();
    // Not a whole scale factor, so a drag that is not turned into physical pixels shows.
    let Some(mut w) = boxes_window_at(dir.path(), 1.5) else {
        return;
    };
    w.settle();
    let start = w.canvas_centre();
    let end = start + egui::vec2(60.0, 40.0);
    let grabbed = w.world_at(start);
    let before = w.app().camera().centre();
    w.h.hover_at(start);
    w.h.step();
    w.h.drag_at(start);
    w.h.step();
    for i in 1..=6 {
        w.h.hover_at(start + (end - start) * (i as f32 / 6.0));
        w.h.step();
    }
    w.h.drop_at(end);
    w.h.step();
    let cam = *w.app().camera();
    assert_ne!(cam.centre(), before, "the view moved");
    // The point that was grabbed is under the pointer where it was let go, within a pixel.
    let under = cam.screen_to_world(w.px(end));
    let pixel = cam.scale().max(1.0);
    assert!(
        close(under.x as f64, grabbed.x as f64, 1.5 * pixel)
            && close(under.y as f64, grabbed.y as f64, 1.5 * pixel),
        "grabbed {grabbed:?}, now under the pointer {under:?}, {pixel} dbu a pixel"
    );
}

#[test]
fn wheel_zooms_about_pointer() {
    let dir = scratch();
    let Some(mut w) = boxes_window_at(dir.path(), 1.5) else {
        return;
    };
    w.settle();
    let at = w.canvas_centre() + egui::vec2(-90.0, 50.0);
    w.h.hover_at(at);
    w.h.step();
    let wheel = |delta: f32| egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, delta),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    };
    for (delta, factor) in [(480.0, 2.0), (-240.0, 2f64.sqrt().recip())] {
        let before = *w.app().camera();
        let held = before.screen_to_world(w.px(at));
        w.h.event(wheel(delta));
        w.h.step();
        let cam = *w.app().camera();
        // 2^(delta / 480): 480 points up zooms in by two.
        assert!(
            close(cam.scale(), before.scale() / factor, before.scale() * 1e-9),
            "scale {} after {}, delta {delta}",
            cam.scale(),
            before.scale()
        );
        let now = cam.screen_to_world(w.px(at));
        let pixel = cam.scale().max(before.scale()).max(1.0);
        assert!(
            close(now.x as f64, held.x as f64, pixel) && close(now.y as f64, held.y as f64, pixel),
            "{held:?} moved to {now:?} under the pointer"
        );
    }
}

/// Drags from `from` to `to` with `button` and `modifiers` held, stepping between moves; `mid`
/// runs halfway, while the button is still down.
fn box_drag(
    w: &mut Window,
    from: egui::Pos2,
    to: egui::Pos2,
    button: egui::PointerButton,
    modifiers: egui::Modifiers,
    mut mid: impl FnMut(&mut Window),
) {
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    };
    w.h.hover_at(from);
    w.h.event(egui::Event::ModifiersChanged(modifiers));
    w.h.step();
    w.h.event(press(from, true));
    w.h.step();
    for i in 1..=6 {
        w.h.hover_at(from + (to - from) * (i as f32 / 6.0));
        w.h.step();
        if i == 3 {
            mid(w);
        }
    }
    w.h.event(press(to, false));
    w.h.step();
    w.h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    w.h.step();
}

#[test]
fn zoom_box_zooms_by_its_direction() {
    let dir = scratch();
    let Some(mut w) = boxes_window_at(dir.path(), 1.5) else {
        return;
    };
    w.settle();
    let c = w.canvas_centre();
    let min = ZOOM_BOX_MIN * w.h.ctx.pixels_per_point();

    // The secondary button down and to the right zooms into the box, and does not pan meanwhile.
    let before = *w.app().camera();
    let (from, to) = (c - egui::vec2(120.0, 40.0), c + egui::vec2(40.0, 60.0));
    let mut want = before;
    want.zoom_box(w.px(from), w.px(to), min);
    box_drag(
        &mut w,
        from,
        to,
        egui::PointerButton::Secondary,
        egui::Modifiers::NONE,
        |w| {
            assert_eq!(
                *w.app().camera(),
                before,
                "the view holds while the box is drawn"
            );
            assert!(
                w.app().zoom_box().is_some_and(|z| !z.out),
                "the box shows a zoom in"
            );
        },
    );
    assert!(w.app().camera().scale() < before.scale());
    assert_eq!(*w.app().camera(), want);
    assert_eq!(w.app().zoom_box(), None);

    // Option and the primary button up and to the left zooms out by the same rule.
    let before = *w.app().camera();
    let (from, to) = (c + egui::vec2(80.0, 50.0), c - egui::vec2(60.0, 30.0));
    let mut want = before;
    want.zoom_box(w.px(from), w.px(to), min);
    box_drag(
        &mut w,
        from,
        to,
        egui::PointerButton::Primary,
        egui::Modifiers::ALT,
        |w| {
            assert!(
                w.app().zoom_box().is_some_and(|z| z.out),
                "the box shows a zoom out"
            );
        },
    );
    assert!(w.app().camera().scale() > before.scale());
    assert_eq!(*w.app().camera(), want);

    // With the ruler on, the box still zooms and draws no ruler.
    w.h.key_press(egui::Key::R);
    w.h.step();
    assert!(w.app().measuring());
    let before = *w.app().camera();
    box_drag(
        &mut w,
        from,
        to,
        egui::PointerButton::Secondary,
        egui::Modifiers::NONE,
        |_| {},
    );
    assert_ne!(*w.app().camera(), before);
    assert!(w.app().rulers().is_empty(), "no ruler from a zoom box");

    // Esc while drawing drops the box.
    let before = *w.app().camera();
    box_drag(
        &mut w,
        from,
        to,
        egui::PointerButton::Secondary,
        egui::Modifiers::NONE,
        |w| {
            w.h.key_press(egui::Key::Escape);
            w.h.step();
        },
    );
    assert_eq!(*w.app().camera(), before, "Esc cancels the zoom box");
}

/// The help window lists every command; each key does what its menu item does, and a menu item
/// runs its command.
#[test]
fn menu_keys_and_help_agree() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();

    // `?` and Help > Keys and mouse open the same window, listing every command.
    w.h.event(egui::Event::Text("?".into()));
    w.h.step();
    assert!(w.app().help_open());
    // A window is laid out unseen on its first frame.
    w.h.step();
    w.h.step();
    for cmd in Command::ALL {
        assert!(
            w.h.query_all_by_label(cmd.label()).next().is_some(),
            "{} is not in the help window",
            cmd.label()
        );
    }
    w.app_mut().run(Command::Shortcuts);
    w.h.step();
    assert!(!w.app().help_open());

    // The ruler: `R` turns it on, the menu item off; the status says it is on.
    w.h.key_press(egui::Key::R);
    w.h.step();
    assert!(w.app().measuring());
    assert!(
        w.app().status().mode.is_some(),
        "the status shows the ruler is on"
    );
    w.app_mut().run(Command::Ruler);
    w.h.step();
    assert!(!w.app().measuring());
    assert_eq!(w.app().status().mode, None);

    // Zoom: the key and the menu item each zoom by two about the middle.
    let start = w.app().camera().scale();
    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Equals);
    w.h.step();
    w.app_mut().run(Command::ZoomIn);
    w.h.step();
    assert!(close(w.app().camera().scale(), start / 4.0, start * 1e-9));
    w.app_mut().run(Command::ZoomOut);
    w.h.step();
    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Minus);
    w.h.step();
    assert!(close(w.app().camera().scale(), start, start * 1e-9));

    // Fit: the menu item gives the view `F` gives.
    w.h.key_press(egui::Key::ArrowLeft);
    w.h.key_press(egui::Key::F);
    w.h.step();
    let fitted = *w.app().camera();
    w.h.key_press(egui::Key::ArrowLeft);
    w.h.step();
    w.app_mut().run(Command::Fit);
    w.h.step();
    assert_eq!(*w.app().camera(), fitted);

    // Cmd O puts the keyboard in the file field.
    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::O);
    w.h.step();
    w.h.step();
    assert!(
        w.h.ctx.memory(|m| m.focused()).is_some(),
        "the file field has focus"
    );

    // A click on Tools then on its Ruler item turns the ruler on.
    w.h.key_press(egui::Key::Escape);
    w.h.step();
    w.h.get_by_label("Tools").click();
    // A menu, like a window, is laid out unseen on its first frame.
    w.h.step();
    w.h.step();
    w.h.get_by_label_contains("Ruler").click();
    w.h.step();
    assert!(w.app().measuring(), "the menu item turned the ruler on");
}

#[test]
fn fit_key_fits_top() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let bbox = w.app().top_bbox().expect("the top has a box");
    let ppp = f64::from(w.h.ctx.pixels_per_point());
    let mut fitted = *w.app().camera();
    fitted.fit(bbox, FIT_MARGIN * ppp);
    assert_eq!(*w.app().camera(), fitted, "the first view is the fit");

    // Arrows pan a quarter of the window.
    let [width, height] = fitted.size();
    w.h.key_press(egui::Key::ArrowRight);
    w.h.step();
    let moved = *w.app().camera();
    let mut want = fitted;
    want.pan_px([-(width as f32) / 4.0, 0.0]);
    assert_eq!(moved, want);
    w.h.key_press(egui::Key::ArrowUp);
    w.h.step();
    want.pan_px([0.0, height as f32 / 4.0]);
    assert_eq!(*w.app().camera(), want);

    // Cmd (Ctrl) `=` and `-` zoom about the middle by two.
    let cmd = egui::Modifiers::COMMAND;
    w.h.key_press_modifiers(cmd, egui::Key::Equals);
    w.h.step();
    assert!(close(
        w.app().camera().scale(),
        want.scale() / 2.0,
        1e-9 * want.scale()
    ));
    w.h.key_press_modifiers(cmd, egui::Key::Minus);
    w.h.step();
    w.h.key_press_modifiers(cmd, egui::Key::Minus);
    w.h.step();
    assert!(close(
        w.app().camera().scale(),
        want.scale() * 2.0,
        1e-9 * want.scale()
    ));

    for key in [egui::Key::F, egui::Key::Home] {
        w.h.key_press(egui::Key::ArrowLeft);
        w.h.step();
        assert_ne!(*w.app().camera(), fitted);
        w.h.key_press(key);
        w.h.step();
        assert_eq!(*w.app().camera(), fitted, "{key:?} fits the top");
    }
}

// ---------------------------------------------------------------------------------------
// The status bar.
// ---------------------------------------------------------------------------------------

#[test]
fn status_shows_microns() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let at = w.canvas_centre() + egui::vec2(37.0, -21.0);
    w.h.hover_at(at);
    w.h.step();
    w.h.step();
    let p = w.world_at(at);
    let um = w.app().source().expect("a source").meters_per_dbu() * 1e6;
    let line = w.app().status();
    let pointer = line
        .pointer
        .clone()
        .expect("the pointer is over the canvas");
    let want = format!(
        "x {} dbu = {:.3} µm   y {} dbu = {:.3} µm",
        p.x,
        p.x as f64 * um,
        p.y,
        p.y as f64 * um
    );
    assert_eq!(pointer, want);
    // The same text is on the screen.
    assert!(w.h.query_all_by_label_contains(&pointer).count() > 0);
    assert!(line.scale.contains("dbu/px"), "{}", line.scale);
    assert!(line.document.contains("Indexed"), "{}", line.document);
    assert_eq!(line.loading, None);
    assert_eq!(line.error, None);

    // Off the canvas there is no pointer position.
    w.h.remove_cursor();
    w.h.step();
    w.h.step();
    assert_eq!(w.app().status().pointer, None);
}

// ---------------------------------------------------------------------------------------
// Opening files.
// ---------------------------------------------------------------------------------------

/// A file dropped on the window.
#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        fs::read(&self.0).map_err(|e| e.to_string())
    }
}

#[test]
fn dropped_file_opens() {
    let dir = scratch();
    let first = gds_case(dir.path(), "boxes_layers");
    let second = gds_case(dir.path(), "aref_grid");
    let Some(mut w) = window(args(None, None)) else {
        return;
    };
    w.h.step();
    assert!(w.app().path().is_none());
    assert!(w.app().document_state().is_none());

    for file in [&first, &second] {
        w.h.input_mut()
            .dropped_files
            .push(Arc::new(Dropped(file.clone())));
        w.until("the dropped file", |h| {
            h.state().path() == Some(file.as_path())
                && matches!(h.state().document_state(), Some(DocState::Ready))
        });
        // Opening the second closed the first: the source is the second file's.
        let src = w.app().source().expect("a source");
        let name = src.cell_name(src.top_cells()[0]).expect("a name");
        let want = cases()
            .into_iter()
            .find(|c| file.file_stem().is_some_and(|s| s == c.name))
            .expect("a case")
            .top;
        assert_eq!(name, want);
    }

    // And from the path field.
    let field = w.h.get_by_label("Path");
    field.focus();
    field.type_text(first.to_str().unwrap());
    w.h.step();
    w.h.get_by_label("Open").click();
    w.until("the typed file", |h| {
        h.state().path() == Some(first.as_path())
            && matches!(h.state().document_state(), Some(DocState::Ready))
    });

    // A path that is not a file is refused and the open file stays.
    let field = w.h.get_by_label("Path");
    field.focus();
    field.type_text("/no/such/layout.gds");
    w.h.step();
    w.h.get_by_label("Open").click();
    w.h.step();
    w.h.step();
    assert_eq!(w.app().path(), Some(first.as_path()));
    assert!(
        w.app()
            .status()
            .error
            .is_some_and(|e| e.contains("no/such/layout.gds")),
        "{:?}",
        w.app().status()
    );
}

// ---------------------------------------------------------------------------------------
// Banners.
// ---------------------------------------------------------------------------------------

#[test]
fn failed_build_shows_banner() {
    let dir = scratch();
    let file = strict_hierarchical(dir.path(), 1 << 20);
    let mut a = args(Some(file), Some(dir.path().join("hier.rctidx")));
    // A build share too small for the file's tables; the preview's share is not.
    a.budget.build = 64 << 10;
    let Some(mut w) = window(a) else { return };
    w.until("the banner", |h| {
        h.query_all_by_label_contains("the preview stays as it is")
            .count()
            > 0
    });
    let Some(DocState::Failed { message, preview }) = w.app().document_state().cloned() else {
        panic!("the build failed: {:?}", w.app().document_state());
    };
    assert!(preview, "{message}");
    assert!(w.h.query_all_by_label_contains(&message).count() > 0);
    // The preview is still drawn.
    let src = w.app().source().expect("the preview");
    assert!(!src.is_indexed());
    w.until("a drawn preview", |h| h.state().settled());
    assert!(w.app().frames_drawn() > 0);
}

#[test]
fn changed_file_shows_reload() {
    let dir = scratch();
    let file = gds_case(dir.path(), "boxes_layers");
    let Some(mut w) = window(args(
        Some(file.clone()),
        Some(dir.path().join("boxes.rctidx")),
    )) else {
        return;
    };
    w.settle();
    let old = w.app().source().expect("a source").generation();
    assert!(w.h.query_by_label("Reload").is_none());

    // Replaced by a rename, as an editor saves.
    let next = dir.path().join("next.gds");
    write_case(&next, "aref_grid");
    fs::rename(&next, &file).unwrap();
    w.until("the reload banner", |h| {
        h.query_by_label("Reload").is_some()
    });
    w.h.get_by_label_contains("changed on disk");
    w.h.get_by_label("Reload").click();
    w.until("the reloaded file", |h| {
        h.state()
            .source()
            .is_some_and(|s| s.is_indexed() && s.generation() > old)
    });
    w.h.step();
    assert!(
        w.h.query_by_label("Reload").is_none(),
        "the banner went with the reload"
    );
    let src = w.app().source().unwrap();
    let want = cases()
        .into_iter()
        .find(|c| c.name == "aref_grid")
        .unwrap()
        .top;
    assert_eq!(src.cell_name(src.top_cells()[0]).unwrap(), want);
    w.settle();
}

// ---------------------------------------------------------------------------------------
// Pictures.
// ---------------------------------------------------------------------------------------

/// The RGB bytes of the canvas in a rendered window.
fn canvas_rgb(w: &mut Window) -> (Vec<u8>, [u32; 2]) {
    let [left, top, width, height] = w.app().canvas_pixels().expect("a canvas");
    let image = w.h.render().expect("a picture");
    let mut out = Vec::new();
    for y in top..top + height {
        for x in left..left + width {
            out.extend_from_slice(&image.get_pixel(x, y).0[..3]);
        }
    }
    (out, [width, height])
}

#[test]
fn hidpi_scale_factors_render_alike() {
    let dir = scratch();
    let file = gds_case(dir.path(), "boxes_layers");
    let mut scales = Vec::new();
    for ppp in [1.0f32, 1.5, 2.0] {
        let Some(mut w) = window_at(
            args(Some(file.clone()), Some(dir.path().join("boxes.rctidx"))),
            egui::vec2(480.0, 360.0),
            ppp,
        ) else {
            return;
        };
        w.settle();
        let cam = *w.app().camera();
        let [_, _, cw, ch] = w.app().canvas_pixels().unwrap();
        assert_eq!(
            cam.size(),
            [cw, ch],
            "the camera is in physical pixels at {ppp}"
        );
        let (got, _) = canvas_rgb(&mut w);
        let app = w.app();
        let still = render_still_with(
            &w.rs.device,
            &w.rs.queue,
            app.error_sink(),
            app.source().unwrap(),
            &app.shape().unwrap(),
            &cam,
            app.styles(),
            BACKGROUND,
        )
        .expect("a still");
        let still: Vec<u8> = still.chunks(4).flat_map(|p| p[..3].to_vec()).collect();
        assert_eq!(got.len(), still.len());
        let differ = got.iter().zip(&still).filter(|(a, b)| a != b).count();
        assert_eq!(differ, 0, "the window at {ppp} is the still of its camera");
        assert!(got.iter().any(|&b| b != 0), "something is drawn at {ppp}");
        scales.push(cam.scale() * f64::from(ppp));
    }
    // The same layout fills the same share of the window at every scale factor.
    for s in &scales {
        assert!(close(*s, scales[0], 0.03 * scales[0]), "{scales:?}");
    }
}

#[test]
fn snapshot_of_boxes_layers() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    w.h.remove_cursor();
    w.h.step();
    // `run` also checks that every input has an accessible name.
    w.h.run();
    // The reference is in the crate; the comparison writes its `.new` and `.diff` pictures into
    // the scratch directory, so the gate can run on a read-only checkout.
    let name = "boxes_layers";
    let kept = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let out = dir.path().join("snapshots");
    fs::create_dir_all(&out).unwrap();
    let reference = kept.join(format!("{name}.png"));
    let updating = std::env::var("UPDATE_SNAPSHOTS").is_ok_and(|v| v != "0" && v != "false");
    if reference.exists() {
        fs::copy(&reference, out.join(format!("{name}.png"))).unwrap();
    } else {
        assert!(
            updating,
            "no reference {}; run with UPDATE_SNAPSHOTS=1",
            reference.display()
        );
    }
    // Text and the layout are drawn by different GPUs on macOS and in the Linux gate; a few
    // pixels of antialiasing may differ.
    let options = SnapshotOptions::new()
        .output_path(&out)
        .threshold(0.6)
        .max_failed_pixels(64);
    let result = w.h.try_snapshot_options(name, &options);
    if updating {
        fs::create_dir_all(&kept).unwrap();
        fs::copy(out.join(format!("{name}.png")), &reference).unwrap();
    } else {
        result.expect("the window matches its snapshot");
    }
}

// ---------------------------------------------------------------------------------------
// The device.
// ---------------------------------------------------------------------------------------

#[test]
fn lost_device_is_reported_without_a_panic() {
    let dir = scratch();
    let file = gds_case(dir.path(), "boxes_layers");
    // A device of the test's own, as this one is destroyed. It still takes its turn.
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let rs = make_state();
    require(rs.is_some());
    let Some(rs) = rs else { return };
    let mut w = build(
        rs,
        turn,
        args(Some(file), Some(dir.path().join("boxes.rctidx"))),
        egui::vec2(320.0, 240.0),
        1.0,
    );
    w.settle();
    w.h.set_render_every_step(false);
    w.rs.device.destroy();
    let stepped = catch_unwind(AssertUnwindSafe(|| {
        w.until("the loss to be noticed", |h| {
            h.state().status().error.as_deref() == Some(DEVICE_LOST)
        });
    }));
    assert!(stepped.is_ok(), "no panic after the loss");
    assert!(w.app().gpu_lost());
}

// ---------------------------------------------------------------------------------------
// Stand-ins (no GPU).
// ---------------------------------------------------------------------------------------

fn scene(key: TileKey, generation: u64) -> Arc<rectilis_viewer::scene::TileScene> {
    let slots = SlotTable::default();
    let charge = |_: u64| true;
    Arc::new(SceneBuilder::new(key, generation, &slots, &charge).finish())
}

#[test]
fn stand_ins_are_clipped_to_the_tiles_they_stand_for() {
    use rectilis_viewer::gpu::tile_pixels;
    let cam = Camera::new((1000 << 16, -300 << 16), 3.0, [700, 500]);
    let level = level_for_scale(cam.scale());
    let visible: Vec<TileKey> = tiles_covering(cam.visible(), level).collect();
    assert!(visible.len() > 6);
    let generation = 7;
    // Some tiles are exact; of the rest, some have a parent, some children, some an older
    // generation's scene, and one has nothing at all.
    let none = visible[4];
    let mut list = Vec::new();
    let mut parents = std::collections::BTreeSet::new();
    let mut exact = Vec::new();
    for (i, &k) in visible.iter().enumerate() {
        if k == none {
            continue;
        }
        match i % 5 {
            0 | 3 => {
                exact.push(k);
                list.push(DrawTile::Exact(scene(k, generation)));
            }
            1 if parent(k) != parent(none) => {
                parents.insert(parent(k).unwrap());
            }
            2 => {
                for c in children(k).unwrap() {
                    list.push(DrawTile::Stand(scene(c, generation)));
                }
            }
            _ => list.push(DrawTile::Stand(scene(k, generation - 1))),
        }
    }
    // A parent is drawn only in the tiles it stands for, never over an exact one, and it wins
    // over children and older scenes, as in the scheduler.
    for p in parents {
        list.insert(0, DrawTile::Stand(scene(p, generation)));
    }
    let want_covered: Vec<TileKey> = visible
        .iter()
        .copied()
        .filter(|k| *k != none && !exact.contains(k))
        .collect();
    let (draws, missing) = tile_draws(&cam, generation, &list);
    assert_eq!(missing, visible.len() - exact.len());
    // Count how often each pixel is drawn.
    let [w, h] = cam.size();
    let mut drawn = vec![0u8; (w * h) as usize];
    for d in &draws {
        let own = tile_pixels(&cam, d.scene.key);
        let rect = match (d.clip, own) {
            (Some(c), Some(o)) => intersect(c, o),
            (None, o) => o,
            (Some(_), None) => None,
        };
        let Some([x, y, cw, ch]) = rect else { continue };
        for yy in y..y + ch {
            for xx in x..x + cw {
                drawn[(yy * w + xx) as usize] += 1;
            }
        }
    }
    assert!(drawn.iter().all(|&n| n <= 1), "no pixel is drawn twice");
    let covered = |k: &TileKey| {
        tile_pixels(&cam, *k).is_none_or(|[x, y, cw, ch]| {
            (y..y + ch).all(|yy| (x..x + cw).all(|xx| drawn[(yy * w + xx) as usize] == 1))
        })
    };
    for k in exact.iter().chain(&want_covered) {
        assert!(covered(k), "{k:?} is drawn");
    }
    // The tile with nothing stays empty.
    if let Some([x, y, cw, ch]) = tile_pixels(&cam, visible[4]) {
        assert!((y..y + ch).all(|yy| (x..x + cw).all(|xx| drawn[(yy * w + xx) as usize] == 0)));
    }
}

fn intersect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = (a[0] + a[2]).min(b[0] + b[2]);
    let y1 = (a[1] + a[3]).min(b[1] + b[3]);
    (x0 < x1 && y0 < y1).then(|| [x0, y0, x1 - x0, y1 - y0])
}

// ---------------------------------------------------------------------------------------
// Views.
// ---------------------------------------------------------------------------------------

/// A view of a quarter of the `boxes_layers` fixture at one level, one layer hidden, one
/// recoloured, one ruler: everything a view document holds.
fn a_view_of(w: &Window) -> View {
    let mut v = w
        .app()
        .current_view()
        .expect("a view once the index is ready");
    let top = w.app().top_bbox().expect("a top box");
    v.window = Rect {
        min: top.min,
        max: Point::new(
            top.min.x + (top.width() / 4) as i64,
            top.min.y + (top.height() / 4) as i64,
        ),
    };
    v.depth = Depth::Levels(1);
    let keys = w.app().layer_keys();
    v.layers = vec![
        LayerView {
            key: keys[0],
            visible: Some(false),
            colour: None,
        },
        LayerView {
            key: keys[1],
            visible: None,
            colour: Some([0x12, 0x34, 0x56]),
        },
    ];
    // A distance, which the viewer draws as a ruler, and a chain and a box, which it keeps and
    // writes back as they came.
    v.rulers = vec![
        Measure::Distance {
            a: top.min,
            b: Point::new(top.min.x + 10, top.min.y),
        },
        Measure::Chain {
            points: vec![top.min, Point::new(top.min.x + 5, top.min.y + 5), top.max],
        },
        Measure::Box { rect: top },
    ];
    v
}

#[test]
fn a_view_applied_is_the_view_taken() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let wanted = a_view_of(&w);
    w.app_mut().apply_view(&wanted);
    w.settle();
    let got = w.app().current_view().unwrap();
    // Not moved since the view was applied: the box is the view's, not what the window shows...
    assert_eq!(got.window, wanted.window);
    // ...and the window does show it.
    let seen = w.app().camera().visible();
    assert!(
        seen.min.x <= wanted.window.min.x
            && seen.min.y <= wanted.window.min.y
            && seen.max.x >= wanted.window.max.x
            && seen.max.y >= wanted.window.max.y,
        "{seen:?} does not show {:?}",
        wanted.window
    );
    // The top shown is named, though nobody picked it.
    assert!(got.cell.is_some(), "{got:?}");
    assert_eq!(got.depth, wanted.depth);
    assert_eq!(got.layers, wanted.layers);
    assert_eq!(got.rulers, wanted.rulers);
    assert_eq!(got.source, wanted.source);
    assert!(w.app().view_warnings().is_empty());
}

#[test]
fn a_saved_view_reopens_in_another_window() {
    let dir = scratch();
    let wanted = {
        let Some(mut w) = boxes_window(dir.path()) else {
            return;
        };
        w.settle();
        let v = a_view_of(&w);
        w.app_mut().apply_view(&v);
        w.settle();
        w.app_mut().save_view();
        assert!(
            w.app().view_notice().is_some_and(|n| n.contains("saved")),
            "{:?}",
            w.app().view_notice()
        );
        v
    };
    let doc = dir.path().join("boxes_layers.gds.view.json");
    // Saved beside the layout, the path is its name; copied, it is the full path, which is what a
    // colleague on the same disk can open.
    assert!(Path::new(&wanted.path).is_absolute(), "{}", wanted.path);
    let text = fs::read_to_string(&doc).unwrap();
    assert!(text.contains("\"path\": \"boxes_layers.gds\""), "{text}");
    let mut a = args(None, Some(dir.path().join("boxes.rctidx")));
    a.view = Some(doc);
    let Some(mut w) = window(a) else { return };
    w.settle();
    let got = w.app().current_view().unwrap();
    assert_eq!(got.window, wanted.window);
    assert_eq!(
        (got.depth, &got.layers, &got.rulers),
        (wanted.depth, &wanted.layers, &wanted.rulers)
    );
    assert!(w.app().view_warnings().is_empty());
}

/// Save view writes the document as a view document is written: a link where it goes is followed
/// and stays a link, and a link that names the layout itself is refused, the layout untouched.
#[cfg(unix)]
#[test]
fn a_view_is_saved_through_a_link_but_never_over_the_layout() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let layout = dir.path().join("boxes_layers.gds");
    let before = fs::read(&layout).unwrap();
    let doc = dir.path().join("boxes_layers.gds.view.json");
    std::os::unix::fs::symlink("boxes_layers.gds", &doc).unwrap();
    w.app_mut().save_view();
    assert!(
        w.app()
            .view_notice()
            .is_some_and(|n| n.contains("overwrite")),
        "{:?}",
        w.app().view_notice()
    );
    assert_eq!(fs::read(&layout).unwrap(), before);

    fs::remove_file(&doc).unwrap();
    let real = dir.path().join("kept.view.json");
    fs::write(&real, "").unwrap();
    std::os::unix::fs::symlink("kept.view.json", &doc).unwrap();
    w.app_mut().save_view();
    assert!(
        w.app().view_notice().is_some_and(|n| n.contains("saved")),
        "{:?}",
        w.app().view_notice()
    );
    assert!(fs::symlink_metadata(&doc).unwrap().is_symlink());
    let text = fs::read_to_string(&real).unwrap();
    assert!(text.contains("\"path\": \"boxes_layers.gds\""), "{text}");
}

#[test]
fn a_view_of_other_bytes_says_so() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let mut v = a_view_of(&w);
    v.source.hash[0] ^= 1;
    let doc = dir.path().join("other.view.json");
    v.path = "boxes_layers.gds".into();
    fs::write(&doc, v.to_json()).unwrap();
    drop(w);
    let mut a = args(None, Some(dir.path().join("boxes.rctidx")));
    a.view = Some(doc);
    let Some(mut w) = window(a) else { return };
    w.settle();
    let warnings = w.app().view_warnings();
    assert!(
        warnings.len() == 1 && warnings[0].contains("other bytes"),
        "{warnings:?}"
    );
}

#[test]
fn no_view_is_taken_with_no_file_open() {
    let Some(w) = window(args(None, None)) else {
        return;
    };
    assert_eq!(w.app().current_view().unwrap_err(), "no file is open");
}

/// The view round trip on a real layout named by `RECTILIS_VIEW_FILE`, with pictures of both
/// windows written to `RECTILIS_VIEW_OUT`: a check to run by hand, not a gate.
#[test]
#[ignore = "needs RECTILIS_VIEW_FILE and RECTILIS_VIEW_OUT"]
fn a_view_round_trips_on_a_real_layout() {
    let file = PathBuf::from(std::env::var("RECTILIS_VIEW_FILE").unwrap());
    let out = PathBuf::from(std::env::var("RECTILIS_VIEW_OUT").unwrap());
    let Some(mut w) = window(args(Some(file.clone()), None)) else {
        return;
    };
    w.settle();
    let mut v = a_view_of(&w);
    v.depth = Depth::Levels(2);
    w.app_mut().apply_view(&v);
    w.settle();
    w.h.render().unwrap().save(out.join("first.png")).unwrap();
    w.app_mut().save_view();
    let taken = w.app().current_view().unwrap();
    drop(w);
    let mut a = args(None, None);
    let mut doc = file.clone().into_os_string();
    doc.push(".view.json");
    a.view = Some(PathBuf::from(doc));
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.h.render().unwrap().save(out.join("second.png")).unwrap();
    let got = w.app().current_view().unwrap();
    assert_eq!(got, taken);
    eprintln!("{}", got.to_json());
}

#[test]
fn a_view_of_a_cell_the_file_lacks_says_so() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let mut v = a_view_of(&w);
    v.cell = Some("NO_SUCH_CELL".into());
    let doc = dir.path().join("nocell.view.json");
    v.path = "boxes_layers.gds".into();
    fs::write(&doc, v.to_json()).unwrap();
    drop(w);
    let mut a = args(None, Some(dir.path().join("boxes.rctidx")));
    a.view = Some(doc);
    let Some(mut w) = window(a) else { return };
    w.settle();
    let warnings = w.app().view_warnings();
    assert!(
        warnings.iter().any(|m| m.contains("NO_SUCH_CELL")),
        "{warnings:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Selecting and inspecting.
// ---------------------------------------------------------------------------------------

/// A window on `named_layers_oasis`: `LEAF` (two 40 x 30 rectangles on 1/0, `METAL1`, at x 0 and
/// 50, one on 2/0 at y 40) as a 3 x 2 grid of pitch 100 in `MID`, which `TOP` places at (0, 0)
/// and (1000, 0); `TOP` has a rectangle of its own on 1/0 at (-200, -200).
fn named_window(dir: &Path) -> Option<Window> {
    let file = dir.join("named.oas");
    fs::write(&file, named_layers_oasis().unwrap()).unwrap();
    window(args(Some(file), Some(dir.join("named.rctidx"))))
}

fn layer(hit: &rectilis_index::pick::PickHit) -> Option<LayerKey> {
    match &hit.target {
        Target::Shape { key, .. } => Some(*key),
        Target::Placement => None,
    }
}

#[test]
fn a_click_selects_the_shape_under_it() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    w.click_at(Point::new(-180, -185));
    let sel = w.app().selection().expect("a selection").clone();
    let hit = sel.hit();
    assert_eq!(
        layer(hit),
        Some(LayerKey {
            layer: 1,
            datatype: 0
        })
    );
    assert!(hit.path.is_empty(), "TOP's own shape: {hit:?}");
    assert_eq!(sel.cell(), sel.top);
    assert_eq!(hit.area(), 1200.0);
    let src = w.app().source().expect("a source");
    let text = rows(&sel, src);
    assert!(
        text.iter()
            .any(|(what, t)| *what == "Layer" && t == "1/0 METAL1"),
        "{text:?}"
    );
    // Micrometres to three places, as the status bar and the ruler give them, and square
    // micrometres to six.
    let row = |name: &str| {
        text.iter()
            .find(|(what, _)| *what == name)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(row("Box"), "(-200, -200) to (-160, -170), 0.040 × 0.030 µm");
    assert_eq!(row("Area"), "1,200 dbu², 0.001200 µm²");
    // Outlined, edge by edge, in the selection's colour.
    let edges = w
        .app()
        .overlay()
        .lines
        .iter()
        .filter(|l| l.colour == SELECTED)
        .count();
    assert_eq!(edges, 4);
    // Esc lets it go.
    w.h.key_press(egui::Key::Escape);
    w.h.step();
    assert!(w.app().selection().is_none());
}

#[test]
fn a_click_in_a_placed_cell_has_the_placements_down_to_it() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    // Copy (1, 1) of LEAF in the MID at (1000, 0) sits at (1100, 100).
    w.click_at(Point::new(1120, 115));
    let sel = w.app().selection().expect("a selection").clone();
    let hit = sel.hit();
    assert_eq!(
        layer(hit),
        Some(LayerKey {
            layer: 1,
            datatype: 0
        })
    );
    assert_eq!(hit.path.len(), 2, "{hit:?}");
    let src = w.app().source().expect("a source");
    let names: Vec<_> = hit
        .path
        .iter()
        .map(|s| src.cell_name(s.cell).unwrap())
        .collect();
    assert_eq!(names, ["MID", "LEAF"]);
    assert_eq!(hit.path[0].copy, RepCopy::Single);
    assert_eq!(hit.path[1].copy, RepCopy::Grid { col: 1, row: 1 });
    let t = hit.path[1].transform;
    assert_eq!((t.dx, t.dy), (1100.0, 100.0));
    assert_eq!(hit.area(), 1200.0);
    // Every placement of LEAF under TOP is outlined once the placement search has them: six in
    // each MID.
    w.until("the placements of LEAF", |h| {
        h.state()
            .overlay()
            .boxes
            .iter()
            .filter(|b| b.colour == PLACEMENTS)
            .count()
            == 12
    });
}

#[test]
fn the_inspect_panel_leaves_most_of_a_small_window_to_the_layout() {
    let dir = scratch();
    let file = dir.path().join("named.oas");
    fs::write(&file, named_layers_oasis().unwrap()).unwrap();
    let a = args(Some(file), Some(dir.path().join("named.rctidx")));
    let Some(mut w) = window_at(a, egui::vec2(400.0, 300.0), 1.0) else {
        return;
    };
    w.settle();
    w.click_at(Point::new(1120, 115));
    assert!(w.app().selection().is_some());
    w.h.step();
    let screen = w.h.ctx.content_rect();
    // The only window open is the inspect panel.
    let windows: Vec<egui::Rect> = w.h.ctx.memory(|m| {
        m.layer_ids()
            .filter(|l| l.order == egui::Order::Middle)
            .filter_map(|l| m.area_rect(l.id))
            .collect()
    });
    let [panel] = windows[..] else {
        panic!("one window: {windows:?}")
    };
    assert!(screen.contains_rect(panel), "{panel:?} in {screen:?}");
    assert!(
        panel.width() <= screen.width() / 2.0 && panel.height() <= screen.height(),
        "{panel:?} in {screen:?}"
    );
}

#[test]
fn a_click_on_nothing_selects_nothing() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    w.click_at(Point::new(-180, -185));
    assert!(w.app().selection().is_some());
    // Between TOP's own rectangles and the first MID, clear of the inspect panel at the right.
    w.click_at(Point::new(-100, 100));
    assert!(w.app().selection().is_none());
    assert!(w.app().inspect_notice().is_none());
}

#[test]
fn a_click_with_the_ruler_on_selects_nothing() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    w.app_mut().run(Command::Ruler);
    let pos = w.pos_of(Point::new(-180, -185));
    w.click(pos);
    assert!(!w.app().picking());
    assert!(w.app().selection().is_none());
}

/// Clicks on a real layout named by `RECTILIS_PICK_FILE` at the points `RECTILIS_PICK_AT` lists
/// (`x,y;x,y` in database units), each in a window 10,000 units across about it, and holds what
/// the window selected to the engine's own pick there: a check to run by hand, not a gate.
#[test]
#[ignore = "needs RECTILIS_PICK_FILE and RECTILIS_PICK_AT"]
fn a_click_selects_what_the_engine_picks_on_a_real_layout() {
    use rectilis_index::pick::Pick;
    use rectilis_index::query::{LayerFilter, QueryContext, QueryOptions};
    use rectilis_viewer::source::DataSource;
    use rectilis_viewer::ui::inspect::PICK_PX;

    let file = PathBuf::from(std::env::var("RECTILIS_PICK_FILE").unwrap());
    let points: Vec<Point> = std::env::var("RECTILIS_PICK_AT")
        .unwrap()
        .split(';')
        .map(|p| {
            let (x, y) = p.split_once(',').unwrap();
            Point::new(x.trim().parse().unwrap(), y.trim().parse().unwrap())
        })
        .collect();
    let dir = scratch();
    let a = args(Some(file), Some(dir.path().join("real.rctidx")));
    let Some(mut w) = window_at(a, egui::vec2(1280.0, 800.0), 1.0) else {
        return;
    };
    w.settle();
    for p in points {
        let mut v = w.app().current_view().unwrap();
        v.window = Rect {
            min: Point::new(p.x - 5_000, p.y - 5_000),
            max: Point::new(p.x + 5_000, p.y + 5_000),
        };
        v.depth = Depth::All;
        w.app_mut().apply_view(&v);
        w.settle();
        let started = Instant::now();
        w.click_at(p);
        let took = started.elapsed();
        let src = w.app().source().unwrap();
        let DataSource::Indexed { index, .. } = src else {
            panic!("an index")
        };
        let sel = w.app().selection();
        let pick = Pick {
            top: index.top_cells()[0],
            at: sel.map_or(p, |s| s.at),
            tolerance: (PICK_PX * w.app().camera().scale()).ceil() as u64,
            depth: u32::MAX,
            layers: LayerFilter::All,
        };
        let want = index
            .pick(&pick, &QueryOptions::default(), QueryContext::default())
            .unwrap();
        let Some(sel) = sel else {
            assert!(want.hits.is_empty(), "at {p:?}: {want:?}");
            eprintln!("at {p:?}: nothing selected, in {took:?}");
            continue;
        };
        assert_eq!(sel.top, pick.top);
        assert_eq!(sel.picked, want, "at {p:?}");
        let t = pick.tolerance as i64;
        assert!(
            (sel.at.x - p.x).abs() <= t && (sel.at.y - p.y).abs() <= t,
            "clicked {:?} for {p:?}",
            sel.at
        );
        eprintln!(
            "at {p:?} (clicked {:?}, within {t}): {} hits, in {took:?}",
            sel.at,
            sel.picked.hits.len()
        );
        for (what, text) in rows(sel, src) {
            eprintln!("  {what}: {text}");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Findings: what a check reported, listed and walked.
// ---------------------------------------------------------------------------------------

/// The colour a finding is outlined in.
const RED: [u8; 3] = [255, 0, 0];

/// A findings file of rectangles `(rule, x0, y0, x1, y1)`.
fn findings_file(dir: &Path, name: &str, rects: &[(&str, i64, i64, i64, i64)]) -> PathBuf {
    let path = dir.join(name);
    let text: String = rects
        .iter()
        .map(|&(rule, x0, y0, x1, y1)| {
            format!(
                "{}\n",
                serde_json::json!({
                    "rule": rule,
                    "piece": [[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]],
                })
            )
        })
        .collect();
    fs::write(&path, text).unwrap();
    path
}

/// The gaps between three pairs of `boxes_layers`' squares, of two rules.
const GAPS: [(&str, i64, i64, i64, i64); 3] = [
    ("S.1", 100, 0, 150, 100),
    ("S.2", 250, 150, 300, 250),
    ("S.1", 400, 300, 450, 400),
];

fn rect_of(g: (&str, i64, i64, i64, i64)) -> Rect {
    Rect::from_points(Point::new(g.1, g.2), Point::new(g.3, g.4))
}

/// The camera that frames a finding with box `bbox` in this window as it is now.
fn framed_at(w: &Window, bbox: Rect) -> Camera {
    let mut cam = *w.app().camera();
    cam.fit(
        framing(bbox, w.app().top_bbox()),
        FIT_MARGIN * f64::from(w.h.ctx.pixels_per_point()),
    );
    cam
}

/// The share of the canvas the box `b` takes on screen, across and down.
fn share_of_canvas(w: &Window, b: Rect) -> (f64, f64) {
    let cam = w.app().camera();
    let [a, z] = [b.min, b.max].map(|p| cam.world_to_screen(p));
    let [cw, ch] = cam.size().map(f64::from);
    ((z[0] - a[0]).abs() / cw, (z[1] - a[1]).abs() / ch)
}

#[test]
fn a_findings_file_lists_its_rows_and_a_click_frames_one() {
    let dir = scratch();
    let file = gds_case(dir.path(), "boxes_layers");
    let findings = findings_file(dir.path(), "drc.jsonl", &GAPS);
    let mut a = args(Some(file), Some(dir.path().join("boxes.rctidx")));
    a.findings = Some(findings);
    let Some(mut w) = window(a) else {
        return;
    };
    w.settle();
    let list = w.app().findings().expect("the file is read");
    assert_eq!(list.all().len(), 3);
    assert_eq!(
        list.rules(),
        [("S.1".to_string(), 2), ("S.2".to_string(), 1)]
    );
    assert!(w.app().findings_shown());

    // A click on the second row frames its box, a third of the view with the squares round it
    // in sight, and outlines it.
    w.h.get_by_label_contains("(250, 150) to (300, 250)")
        .click();
    w.h.step();
    w.h.step();
    assert_eq!(w.app().findings().unwrap().chosen(), Some(1));
    assert_eq!(*w.app().camera(), framed_at(&w, rect_of(GAPS[1])));
    let (across, down) = share_of_canvas(&w, rect_of(GAPS[1]));
    assert!(
        across < 0.4 && (0.25..0.4).contains(&down),
        "{across} x {down} of the canvas"
    );
    let outlined = difference_lines(&w, RED);
    assert_eq!(outlined.len(), 4, "the gap's four edges");
    assert!(outlined.iter().all(|l| rect_of(GAPS[1]).contains(l.0)));
}

#[test]
fn next_and_previous_walk_the_findings_of_the_rule_shown() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let findings = findings_file(dir.path(), "drc.jsonl", &GAPS);
    w.app_mut().open_findings(&findings);
    w.h.step();
    let chosen = |w: &Window| w.app().findings().unwrap().chosen();

    // `N` from nothing chosen is the first; it stops at the last, and `P` at the first.
    let mut seen = Vec::new();
    for _ in 0..4 {
        w.h.key_press(egui::Key::N);
        w.h.step();
        seen.push(chosen(&w));
    }
    assert_eq!(seen, [Some(0), Some(1), Some(2), Some(2)]);
    w.h.step();
    assert_eq!(*w.app().camera(), framed_at(&w, rect_of(GAPS[2])));
    w.app_mut().run(Command::PreviousFinding);
    w.h.step();
    assert_eq!(chosen(&w), Some(1));
    w.h.key_press(egui::Key::P);
    w.h.key_press(egui::Key::P);
    w.h.step();
    assert_eq!(chosen(&w), Some(0));

    // Narrowed to one rule, the walk skips the other's.
    w.app_mut().set_findings_rule(Some("S.1"));
    w.h.step();
    assert_eq!(w.app().findings().unwrap().shown(), [0, 2]);
    w.h.key_press(egui::Key::N);
    w.h.step();
    assert_eq!(chosen(&w), Some(2));
    // And a choice the narrower list no longer holds is let go.
    w.app_mut().set_findings_rule(None);
    w.app_mut().choose_finding(1);
    w.app_mut().set_findings_rule(Some("S.1"));
    assert_eq!(chosen(&w), None);
}

#[test]
fn a_findings_line_that_is_not_one_is_refused_by_its_number() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let bad = dir.path().join("bad.jsonl");
    fs::write(
        &bad,
        "{\"rule\": \"S\", \"piece\": [[[0, 0], [1, 0], [1, 1], [0, 1]]]}\n{\"piece\": 3}\n",
    )
    .unwrap();
    w.app_mut().open_findings(&bad);
    w.h.step();
    let e = w.app().findings_error().expect("an error");
    assert!(e.contains("bad.jsonl:2:"), "{e}");
    assert!(w.app().findings().is_none());
    // The panel says so, where the path was typed.
    w.h.get_by_label_contains("bad.jsonl:2:");
}

/// An imported run lists its tree of categories with the counts under each, narrows by branch,
/// and a waive in the panel writes the line `check --waivers` reads.
#[test]
fn an_imported_run_shows_its_tree_and_a_waive_writes_a_waiver() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let path = dir.path().join("run.jsonl");
    let rows = [
        (["met1", "m1.1"], 100, 0, 150, 100),
        (["met1", "m1.2"], 250, 150, 300, 250),
        (["via", "v.1"], 400, 300, 450, 400),
        (["met1", "m1.1"], 500, 0, 550, 100),
    ];
    let text: String = rows
        .iter()
        .map(|(cat, x0, y0, x1, y1)| {
            format!(
                "{}\n",
                serde_json::json!({
                    "category": [cat[0]],
                    "rule": cat[1],
                    "piece": [[[x0, y0], [x1, y0], [x1, y1], [x0, y1]]],
                })
            )
        })
        .collect();
    fs::write(&path, text).unwrap();
    w.app_mut().open_findings(&path);
    w.h.step();
    let tree: Vec<(Vec<String>, u64)> = w
        .app()
        .findings()
        .unwrap()
        .tree()
        .iter()
        .map(|b| (b.path.clone(), b.under))
        .collect();
    let p = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        tree,
        vec![
            (p(&["met1"]), 3),
            (p(&["met1", "m1.1"]), 2),
            (p(&["met1", "m1.2"]), 1),
            (p(&["via"]), 1),
            (p(&["via", "v.1"]), 1),
        ]
    );
    // The panel shows the tree, and a click on a branch narrows the list to it.
    w.h.get_by_label_contains("met1 (3)").click();
    w.h.step();
    w.h.step();
    assert_eq!(w.app().findings().unwrap().shown(), [0, 1, 3]);
    w.app_mut().set_findings_branch(Some(&p(&["met1", "m1.1"])));
    assert_eq!(w.app().findings().unwrap().shown(), [0, 3]);

    // Choosing marks visited; a waive writes a waived line with the note and the decider.
    w.app_mut().choose_finding(3);
    w.app_mut().set_findings_note("agreed with the foundry");
    w.app_mut().set_findings_decider("reviewer");
    w.app_mut()
        .flag_finding(rectilis_index::findings::Flag::Waived);
    let review = dir.path().join("run.review.jsonl");
    let reviews = rectilis_index::findings::read_reviews(&review).unwrap();
    assert_eq!(reviews.len(), 1, "the later line wins over the visited one");
    assert_eq!(reviews[0].flag, rectilis_index::findings::Flag::Waived);
    assert_eq!(reviews[0].decider.as_deref(), Some("reviewer"));
    let mut waivers = rectilis_index::findings::read_waivers(&review).unwrap();
    assert_eq!(waivers.len(), 1);
    assert_eq!(
        waivers.at(0).reason.as_deref(),
        Some("agreed with the foundry")
    );
    let list = w.app().findings().unwrap();
    assert_eq!(waivers.covering(&list.all()[3]).unwrap(), Some(0));
    assert_eq!(waivers.covering(&list.all()[0]).unwrap(), None);
    // The row says so, and a reopened file reads the review back.
    w.app_mut().open_findings(&path);
    let list = w.app().findings().unwrap();
    assert_eq!(
        list.review(3).map(|r| r.flag),
        Some(rectilis_index::findings::Flag::Waived)
    );
    assert!(list.review(0).is_none());
}

/// A finding in a cell is in that cell's frame, so it is framed and outlined where the cell is
/// placed under the top: `L03` sits three levels down, at (75, 15) in the top's coordinates. A
/// cell placed more than once is shown in its first placement, and the panel says so.
#[test]
fn a_finding_in_a_cell_is_framed_where_the_cell_is_placed() {
    let dir = scratch();
    let file = gds_case(dir.path(), "deep_hierarchy");
    let Some(mut w) = window(args(Some(file), Some(dir.path().join("deep.rctidx")))) else {
        return;
    };
    w.settle();
    let path = dir.path().join("cells.jsonl");
    fs::write(
        &path,
        "{\"rule\":\"r\",\"cell\":\"L03\",\"piece\":[[[0,0],[20,0],[20,10],[0,10]]]}\n",
    )
    .unwrap();
    w.app_mut().open_findings(&path);
    w.h.step();
    w.app_mut().choose_finding(0);
    w.until("the cell's placement", |h| !h.state().finding_placing());
    w.h.step();
    w.h.step();
    let placed = Rect::from_points(Point::new(75, 15), Point::new(95, 25));
    assert_eq!(*w.app().camera(), framed_at(&w, placed));
    assert_eq!(
        w.app().finding_notice(),
        None,
        "one placement, nothing to say"
    );
    let outlined = difference_lines(&w, RED);
    assert_eq!(outlined.len(), 4, "the finding's four edges");
    assert!(
        outlined.iter().all(|l| placed.contains(l.0)),
        "{outlined:?}"
    );
}

/// Where a cell is placed is the layout's: with the other of two layouts shown, the chosen
/// finding is looked for again there, and is not outlined where the first layout placed its cell.
/// `L03` is placed in the first and not in the second.
#[test]
fn a_finding_in_a_cell_is_placed_again_in_the_other_layout() {
    let dir = scratch();
    let first = gds_case(dir.path(), "deep_hierarchy");
    let second = gds_case(dir.path(), "sref_orthogonal");
    let mut a = args(Some(first), Some(dir.path().join("deep.rctidx")));
    a.against = Some(second);
    let Some(mut w) = window(a) else {
        return;
    };
    w.settle();
    let path = dir.path().join("cells.jsonl");
    fs::write(
        &path,
        "{\"rule\":\"r\",\"cell\":\"L03\",\"piece\":[[[0,0],[20,0],[20,10],[0,10]]]}\n",
    )
    .unwrap();
    w.app_mut().open_findings(&path);
    w.h.step();
    w.app_mut().choose_finding(0);
    w.until("the cell's placement", |h| !h.state().finding_placing());
    let placed = Rect::from_points(Point::new(75, 15), Point::new(95, 25));
    let outlined = |w: &Window| {
        w.app().overlay().outlines.iter().any(|o| {
            Rect::bounding(o.piece.iter().flat_map(|r| r.points.iter().copied())) == Some(placed)
        })
    };
    w.h.step();
    assert!(outlined(&w), "outlined where the first layout places L03");

    w.app_mut().show_other();
    w.until("the cell's placement in the second", |h| {
        !h.state().finding_placing()
    });
    w.h.step();
    let notice = w.app().finding_notice().expect("a notice").to_string();
    assert!(notice.contains("L03 is not placed"), "{notice}");
    assert!(
        !outlined(&w),
        "still outlined where the first layout placed it"
    );

    w.app_mut().show_other();
    w.until("the cell's placement in the first again", |h| {
        !h.state().finding_placing()
    });
    w.h.step();
    assert_eq!(w.app().finding_notice(), None);
    assert!(outlined(&w), "outlined in the first layout again");
}

/// A cell placed eight times: the finding is shown in the first placement found, and the panel
/// says how many there are.
#[test]
fn a_finding_in_a_cell_placed_many_times_says_which_placement_it_is_shown_in() {
    let dir = scratch();
    let file = gds_case(dir.path(), "sref_orthogonal");
    let Some(mut w) = window(args(Some(file), Some(dir.path().join("sref.rctidx")))) else {
        return;
    };
    w.settle();
    let path = dir.path().join("cells.jsonl");
    fs::write(
        &path,
        "{\"rule\":\"r\",\"cell\":\"CELL\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]]}\n\
         {\"rule\":\"r\",\"cell\":\"NOWHERE\",\"piece\":[[[0,0],[10,0],[10,10],[0,10]]]}\n",
    )
    .unwrap();
    w.app_mut().open_findings(&path);
    w.h.step();
    w.app_mut().choose_finding(0);
    w.until("the cell's placement", |h| !h.state().finding_placing());
    let notice = w.app().finding_notice().expect("a notice").to_string();
    assert!(
        notice.contains("CELL is placed 8 times") && notice.contains("first placement"),
        "{notice}"
    );
    w.h.step();
    w.h.step();
    w.h.get_by_label_contains("first placement found");

    w.app_mut().choose_finding(1);
    w.until("the cell's placement", |h| !h.state().finding_placing());
    let notice = w.app().finding_notice().expect("a notice").to_string();
    assert!(notice.contains("NOWHERE is not placed"), "{notice}");
}

/// A hundred thousand findings: only the rows in sight are laid out, so the list costs a frame
/// what a short one does, and the last of them is reached in one step from the first.
#[test]
fn a_hundred_thousand_findings_lay_out_only_the_rows_in_sight() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let many: Vec<(&str, i64, i64, i64, i64)> =
        (0..100_000).map(|i| ("M1.S", i, 0, i + 1, 1)).collect();
    let file = findings_file(dir.path(), "many.jsonl", &many);
    let started = Instant::now();
    w.app_mut().open_findings(&file);
    let read = started.elapsed();
    let started = Instant::now();
    for _ in 0..3 {
        w.h.step();
    }
    let frames = started.elapsed() / 3;
    eprintln!("read in {read:?}, a frame in {frames:?}");
    assert_eq!(w.app().findings().unwrap().all().len(), 100_000);
    let rows = w.h.query_all_by_label_contains("M1.S   ").count();
    assert!((1..200).contains(&rows), "{rows} rows laid out");

    w.h.key_press(egui::Key::P);
    w.h.step();
    w.h.step();
    assert_eq!(w.app().findings().unwrap().chosen(), Some(99_999));
    // The list scrolled to it.
    w.h.get_by_label_contains("(99999, 0) to (100000, 1)");
}

/// A check to run by hand on a real layout and what `rectilis check --findings` found in it: the
/// window opens RECTILIS_FINDINGS_LAYOUT with RECTILIS_FINDINGS_FILE listed, walks to the first
/// finding with `N`, and must frame it with what is round it in sight and outline it. With RECTILIS_FINDINGS_PNG set, the
/// window is written there as a picture, panel and all, for a reader to look at.
#[test]
#[ignore = "needs RECTILIS_FINDINGS_LAYOUT and RECTILIS_FINDINGS_FILE"]
fn a_finding_is_framed_on_a_real_layout() {
    let layout = PathBuf::from(std::env::var("RECTILIS_FINDINGS_LAYOUT").unwrap());
    let findings = PathBuf::from(std::env::var("RECTILIS_FINDINGS_FILE").unwrap());
    let dir = scratch();
    let mut a = args(Some(layout), Some(dir.path().join("real.rctidx")));
    a.findings = Some(findings);
    let Some(mut w) = window_at(a, egui::vec2(1280.0, 800.0), 1.0) else {
        return;
    };
    w.settle();
    w.h.key_press(egui::Key::N);
    w.h.step();
    // The view moves on the frame after the key, and its tiles are asked for on the one after.
    w.h.step();
    w.settle();
    let list = w.app().findings().expect("the findings are read");
    let first = &list.all()[0];
    eprintln!("{} findings; the first is {first:?}", list.all().len());
    let bbox = first.bbox().unwrap();
    assert_eq!(*w.app().camera(), framed_at(&w, bbox));
    let edges: usize = first.piece.iter().map(|r| r.points.len()).sum();
    let red = difference_lines(&w, RED).len();
    assert_eq!(red, edges);
    if let Ok(png) = std::env::var("RECTILIS_FINDINGS_PNG") {
        w.h.render().expect("a picture").save(png).unwrap();
    }
}

/// A click on a row in sight chooses it and leaves the list where it is, so the row stays under
/// the pointer; only `N` and `P` scroll the list to the row they reach.
#[test]
fn a_click_on_a_row_in_sight_does_not_scroll_the_list() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let rows: Vec<(&str, i64, i64, i64, i64)> = (0..100)
        .map(|i| ("M1.S", i * 10, 0, i * 10 + 5, 5))
        .collect();
    let file = findings_file(dir.path(), "rows.jsonl", &rows);
    w.app_mut().open_findings(&file);
    w.h.step();
    w.h.step();
    let first = "(0, 0) to (5, 5)";
    w.h.get_by_label_contains(first);
    w.h.get_by_label_contains("(50, 0) to (55, 5)").click();
    w.h.step();
    w.h.step();
    assert_eq!(w.app().findings().unwrap().chosen(), Some(5));
    assert!(
        w.h.query_by_label_contains(first).is_some(),
        "the first row is still in sight"
    );
}

/// Every button of the findings bar is in the window at 640 points wide, where the bar used to
/// run past the right edge with Next and Close in it; Close then closes the panel.
#[test]
fn the_findings_bar_fits_a_narrow_window() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let findings = findings_file(dir.path(), "drc.jsonl", &GAPS);
    w.app_mut().open_findings(&findings);
    w.h.step();
    w.h.step();
    let screen = w.h.ctx.content_rect();
    for label in ["Previous", "Next", "Close"] {
        let at = w.h.get_by_label(label).rect();
        assert!(
            screen.contains_rect(at),
            "{label} at {at:?}, the window {screen:?}"
        );
    }
    w.h.get_by_label("Close").click();
    w.h.step();
    assert!(!w.app().findings_shown());
}

/// Closing the panel puts the findings away: the chosen one is no longer outlined, and `N` no
/// longer moves the view to a finding that is not shown. Opening the panel again brings both back.
#[test]
fn closing_the_findings_panel_puts_the_findings_away() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let findings = findings_file(dir.path(), "drc.jsonl", &GAPS);
    w.app_mut().open_findings(&findings);
    w.h.step();
    w.app_mut().choose_finding(0);
    w.h.step();
    w.h.step();
    let red = |w: &Window| difference_lines(w, RED).len();
    assert_eq!(red(&w), 4);

    w.h.get_by_label("Close").click();
    w.h.step();
    w.h.step();
    assert!(!w.app().findings_shown());
    assert_eq!(red(&w), 0, "no outline once the panel is closed");
    let before = *w.app().camera();
    w.h.key_press(egui::Key::N);
    w.h.step();
    w.h.step();
    assert_eq!(
        *w.app().camera(),
        before,
        "N does nothing while the panel is closed"
    );
    assert_eq!(w.app().findings().unwrap().chosen(), Some(0));

    w.app_mut().run(Command::OpenFindings);
    w.h.step();
    w.h.step();
    assert_eq!(red(&w), 4);
}

// ---------------------------------------------------------------------------------------
// Go to.
// ---------------------------------------------------------------------------------------

/// The camera that shows `place` in this window as it is now: its window by the engine's rule,
/// fitted with the margin every fit leaves.
fn gone_to(w: &Window, place: &Found) -> Camera {
    let mut cam = *w.app().camera();
    let span = point_span(w.app().source().expect("a source").meters_per_dbu());
    cam.fit(
        place.window(w.app().top_bbox(), span),
        FIT_MARGIN * f64::from(w.h.ctx.pixels_per_point()),
    );
    cam
}

/// The boxes outlined in the colour of a placement picked, which marks the place gone to.
fn outlined(w: &Window) -> Vec<Rect> {
    w.app()
        .overlay()
        .boxes
        .iter()
        .filter(|b| b.colour == OUTLINE)
        .map(|b| b.rect)
        .collect()
}

/// Types `typed` in the Go to field and presses Enter, then waits for the answer.
fn type_go_to(w: &mut Window, typed: &str) {
    w.app_mut().run(Command::GoTo);
    w.h.step();
    w.h.step();
    let field = w.h.get_by_label("Go to");
    field.focus();
    field.type_text(typed);
    w.h.step();
    w.h.key_press(egui::Key::Enter);
    w.h.step();
    w.until("the go-to to answer", |h| !h.state().goto().going());
}

#[test]
fn go_to_frames_a_point_a_label_and_lists_a_cell_placed_twice() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    let fitted = *w.app().camera();

    // A point, typed in the field: framed at once in a square ten micrometres across, which the
    // layout bounds.
    type_go_to(&mut w, "100,50");
    let point = Found::Point(Point::new(100, 50));
    assert_eq!(*w.app().camera(), gone_to(&w, &point));
    assert_ne!(*w.app().camera(), fitted, "the view moved");

    // A text label, found by the search and framed as a point is.
    w.app_mut().go_to("label");
    w.until("the label", |h| !h.state().goto().going());
    w.h.step();
    let label = Found::Text {
        key: LayerKey {
            layer: 1,
            datatype: 0,
        },
        string: "label".into(),
        at: Point::new(0, 0),
    };
    assert!(w.app().goto().listed().is_none(), "one place is gone to");
    assert_eq!(*w.app().camera(), gone_to(&w, &label));
    // Marked by a small square round it.
    let marks = outlined(&w);
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(marks[0].centre(), Point::new(0, 0));
    assert!(marks[0].width() > 0);

    // A cell placed twice is listed, not guessed; a click on a row frames that placement among
    // its neighbours.
    w.app_mut().go_to("MID");
    w.until("the placements of MID", |h| !h.state().goto().going());
    w.h.step();
    w.h.step();
    let listed = w.app().goto().listed().expect("several places").clone();
    assert_eq!(listed.found.len(), 2);
    assert!(!listed.truncated);
    w.h.get_by_label_contains("cell MID at (1000, 0)").click();
    w.h.step();
    w.h.step();
    let second = listed
        .found
        .iter()
        .find(|f| f.bbox().min.x == 1000)
        .expect("the MID at (1000, 0)");
    assert_eq!(*w.app().camera(), gone_to(&w, second));
    // The placement gone to is outlined, so it can be told from its neighbours; Esc lets it go.
    assert_eq!(outlined(&w), vec![second.bbox()]);
    w.h.key_press(egui::Key::Escape);
    w.h.step();
    assert!(outlined(&w).is_empty());

    // A name nothing has says so where it was typed.
    w.app_mut().go_to("NOPE");
    w.until("the answer", |h| !h.state().goto().going());
    w.h.step();
    assert!(w.app().goto().notice().is_some());
    w.h.get_by_label_contains("Nothing is called \"NOPE\"");
}

#[test]
fn the_go_to_key_puts_the_keyboard_in_the_field() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    w.h.key_press(egui::Key::G);
    w.h.step();
    w.h.step();
    assert!(w.h.get_by_label("Go to").is_focused());
}

/// At depth 0 the two MIDs are depth-cut boxes: big enough on screen, each shows its name in the
/// depth cut's colour; zoomed out until the boxes are a few pixels, neither does.
#[test]
fn a_depth_cut_box_shows_its_cells_name_where_the_zoom_allows() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    let names = |w: &Window| {
        w.app()
            .labels()
            .iter()
            .filter(|l| l.text == "MID")
            .map(|l| l.colour)
            .collect::<Vec<_>>()
    };
    assert!(names(&w).is_empty(), "every level is open: no depth cut");
    w.app_mut().set_depth(0);
    w.settle();
    // TOP's text `label` on 1/0 is at the first MID's corner, where its name is: the label is
    // drawn and the name is not, until 1/0 is hidden.
    assert_eq!(names(&w), vec![DEPTH_CUT]);
    assert!(w.app().labels().iter().any(|l| l.text == "label"));
    assert_eq!(w.app().frame_summary().labels_hidden, 1);
    w.app_mut().set_layer_visible(
        LayerKey {
            layer: 1,
            datatype: 0,
        },
        false,
    );
    w.h.step();
    w.settle();
    assert_eq!(names(&w), vec![DEPTH_CUT, DEPTH_CUT]);
    assert_eq!(w.app().frame_summary().labels_hidden, 0);
    for _ in 0..5 {
        w.app_mut().run(Command::ZoomOut);
    }
    w.settle();
    assert!(names(&w).is_empty(), "{:?}", w.app().labels());
    drop(w);

    // A MID 34 physical pixels high holds its name at one pixel to the point and not at two,
    // where the name is twice the size: what decides is the box on this screen (1/0 hidden, as
    // above).
    for (ppp, shown) in [(1.0, 2), (2.0, 0)] {
        let file = dir.path().join("named.oas");
        let Some(mut w) = window_at(
            args(Some(file), Some(dir.path().join("named.rctidx"))),
            egui::vec2(640.0, 480.0),
            ppp,
        ) else {
            return;
        };
        w.settle();
        w.app_mut().set_depth(0);
        w.app_mut().set_layer_visible(
            LayerKey {
                layer: 1,
                datatype: 0,
            },
            false,
        );
        w.app_mut().look_at(Point::new(645, 85), 5.0);
        w.settle();
        assert_eq!(names(&w).len(), shown, "at {ppp} pixels to the point");
    }
}

/// A name is drawn only where its box holds it as the font lays it out. `WWWW` is 45 points wide
/// in the labels' font and 28 at the seven points a character was once given: in a box 40 pixels
/// wide it is not drawn, and in one 80 wide it is.
#[test]
fn a_wide_name_is_drawn_only_where_its_box_holds_it() {
    let dir = scratch();
    let case = cases()
        .into_iter()
        .find(|c| c.name == "properties")
        .expect("a fixture case");
    // `CELL`, the 40 x 30 cell `TOP` places at (0, 300), renamed in the stream: a name of the
    // same length keeps every record's length.
    let bytes = library_bytes(&case.library).unwrap();
    let at: Vec<usize> = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"CELL")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at.len(), 2, "the structure and its placement");
    let mut bytes = bytes;
    for i in at {
        bytes[i..i + 4].copy_from_slice(b"WWWW");
    }
    let file = dir.path().join("wide.gds");
    fs::write(&file, bytes).unwrap();
    let Some(mut w) = window(args(Some(file), Some(dir.path().join("wide.rctidx")))) else {
        return;
    };
    w.settle();
    w.app_mut().set_depth(0);
    let named = |w: &mut Window, dbu_per_px: f64| {
        w.app_mut().look_at(Point::new(20, 315), dbu_per_px);
        w.settle();
        w.app().labels().iter().filter(|l| l.text == "WWWW").count()
    };
    assert_eq!(named(&mut w, 0.5), 1, "{:?}", w.app().labels());
    assert_eq!(named(&mut w, 1.0), 0, "{:?}", w.app().labels());
}

// ---------------------------------------------------------------------------------------
// A second layout: the difference drawn in place, either one shown.
// ---------------------------------------------------------------------------------------

/// The `boxes_layers` fixture as `boxes_layers.gds`, and a revision of it beside it as
/// `revision.gds` without its first square, layer 0/0 at (0, 0) to (100, 100).
fn two_revisions(dir: &Path) -> (PathBuf, PathBuf) {
    let first = gds_case(dir, "boxes_layers");
    let mut case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .expect("a fixture case");
    case.library.structures[0].elements.remove(0);
    let second = dir.join("revision.gds");
    fs::write(&second, library_bytes(&case.library).unwrap()).unwrap();
    (first, second)
}

/// Where the revision differs from the first.
const REMOVED: Rect = Rect {
    min: Point { x: 0, y: 0 },
    max: Point { x: 100, y: 100 },
};

fn difference_done(h: &mut Harness<'static, ViewerApp>) -> bool {
    h.state().settled()
        && !h.state().difference().comparing()
        && matches!(h.state().difference().state(), DifferenceState::Done(_))
}

/// The edges of the overlay's outlines in `colour`: the findings' red, or a side's colour.
fn difference_lines(w: &Window, [r, g, b]: [u8; 3]) -> Vec<(Point, Point)> {
    w.app()
        .overlay()
        .outlines
        .iter()
        .filter(|o| o.colour == [r, g, b, 255])
        .flat_map(|o| &o.piece)
        .flat_map(|ring| {
            let pts = &ring.points;
            (0..pts.len()).map(move |i| (pts[i], pts[(i + 1) % pts.len()]))
        })
        .collect()
}

fn inside(p: Point, r: Rect) -> bool {
    p.x >= r.min.x && p.x <= r.max.x && p.y >= r.min.y && p.y <= r.max.y
}

/// `--against` shown one at a time (`D` from both at once) outlines the difference of the window
/// over the place that changed and nowhere else, and `B` shows either layout at the same place.
#[test]
fn a_second_layout_shown_one_at_a_time_outlines_the_difference_and_b_shows_either() {
    let dir = scratch();
    let (first, second) = two_revisions(dir.path());
    let mut a = args(Some(first.clone()), Some(dir.path().join("boxes.rctidx")));
    a.against = Some(second.clone());
    let Some(mut w) = window(a) else { return };
    w.settle();
    assert_eq!(w.app().showing(), Show::Both);
    w.h.key_press(egui::Key::D);
    w.h.step();
    assert_eq!(w.app().showing(), Show::One);
    w.until("the difference of the window", difference_done);
    let DifferenceState::Done(done) = w.app().difference().state().clone() else {
        unreachable!()
    };
    assert_eq!(done.pieces.len(), 1, "{:?}", done.pieces);
    assert_eq!(done.pieces[0].finding.bbox(), Some(REMOVED));
    assert_eq!(done.pieces[0].side, Which::First);
    assert!(w.app().overlay().fills.is_empty(), "nothing is filled");
    let lines = difference_lines(&w, RED);
    assert!(!lines.is_empty(), "the difference is outlined");
    for (from, to) in &lines {
        assert!(
            inside(*from, REMOVED) && inside(*to, REMOVED),
            "a line from {from:?} to {to:?} is outside the change"
        );
    }
    let notice = w.app().difference_notice().expect("a notice");
    assert!(notice.contains("1 pieces differ"), "{notice}");

    let camera = *w.app().camera();
    let centre = w.pos_of(Point::new(50, 50));
    let far = w.pos_of(Point::new(650, 350));
    let pixel = |w: &mut Window, at: egui::Pos2| {
        let (rgb, [width, _]) = canvas_rgb(w);
        let [x, y] = w.px(at).map(|v| v as usize);
        let i = (y * width as usize + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    };
    let (first_centre, first_far) = (pixel(&mut w, centre), pixel(&mut w, far));

    w.h.key_press(egui::Key::B);
    w.h.step();
    assert!(w.app().showing_second());
    assert_eq!(w.app().path(), Some(second.as_path()));
    w.settle();
    w.until("the difference again", difference_done);
    assert_eq!(
        *w.app().camera(),
        camera,
        "the other layout is shown at the same place"
    );
    assert_eq!(
        pixel(&mut w, centre),
        BACKGROUND,
        "the square is gone from the second"
    );
    assert_ne!(first_centre, BACKGROUND, "the square is drawn in the first");
    assert_eq!(
        pixel(&mut w, far),
        first_far,
        "far from the change, nothing moved"
    );
    assert!(!difference_lines(&w, RED).is_empty(), "the outline stays");

    w.app_mut().run(Command::OtherLayout);
    w.h.step();
    assert!(!w.app().showing_second());
    assert_eq!(w.app().path(), Some(first.as_path()));
}

#[test]
fn a_layout_against_itself_draws_no_difference() {
    let dir = scratch();
    let first = gds_case(dir.path(), "boxes_layers");
    let copy = dir.path().join("copy.gds");
    fs::copy(&first, &copy).unwrap();
    let mut a = args(Some(first), Some(dir.path().join("boxes.rctidx")));
    a.against = Some(copy);
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.until("the difference of the window", difference_done);
    let DifferenceState::Done(done) = w.app().difference().state().clone() else {
        unreachable!()
    };
    assert!(done.pieces.is_empty() && done.complete, "{done:?}");
    assert!(w.app().overlay().outlines.is_empty());
    assert_eq!(
        w.app().overlay().fills.len(),
        1,
        "the layout is dimmed, as render dims it, and nothing is coloured"
    );
}

/// Save view writes the second layout beside the first, and the view reopens both with the
/// difference drawn.
#[test]
fn a_saved_view_reopens_the_second_layout() {
    let dir = scratch();
    let (first, second) = two_revisions(dir.path());
    {
        let mut a = args(Some(first.clone()), Some(dir.path().join("boxes.rctidx")));
        a.against = Some(second.clone());
        let Some(mut w) = window(a) else { return };
        w.settle();
        w.until("the second index", |h| {
            h.state().current_view().is_ok_and(|v| v.against.is_some())
        });
        w.app_mut().save_view();
    }
    let doc = dir.path().join("boxes_layers.gds.view.json");
    let view = View::from_json(&fs::read_to_string(&doc).unwrap()).unwrap();
    let against = view.against.expect("the second layout is in the view");
    assert_eq!(against.path, "revision.gds");
    let mut a = args(None, Some(dir.path().join("boxes.rctidx")));
    a.view = Some(doc);
    let Some(mut w) = window(a) else { return };
    w.settle();
    assert_eq!(w.app().against_path(), Some(second.as_path()));
    w.until("the difference of the window", difference_done);
    assert!(!difference_lines(&w, FIRST_ONLY).is_empty());
}

/// As `two_revisions`, with the first lacking the square on layer 0/1 at (0, 150) to (100, 250)
/// that the revision keeps: a piece only the first covers and one only the second covers.
fn sided_revisions(dir: &Path) -> (PathBuf, PathBuf) {
    let (first, second) = two_revisions(dir);
    let mut case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .expect("a fixture case");
    case.library.structures[0].elements.remove(1);
    fs::write(&first, library_bytes(&case.library).unwrap()).unwrap();
    (first, second)
}

/// Where the revision holds what the first does not.
const ADDED: Rect = Rect {
    min: Point { x: 0, y: 150 },
    max: Point { x: 100, y: 250 },
};

/// Both layouts at once, as a second layout opens: the layout dimmed, what only the first covers
/// filled and outlined in orange, what only the second covers in blue, nothing of either on what
/// the two share, and the status bar and the legend naming each colour's file. `D` and its menu
/// item go to one at a time and back, and a saved view keeps which, read back when it is opened.
#[test]
fn both_layouts_at_once_colour_each_side_and_d_shows_one_at_a_time() {
    let dir = scratch();
    let (first, second) = sided_revisions(dir.path());
    let mut a = args(Some(first.clone()), Some(dir.path().join("boxes.rctidx")));
    a.against = Some(second.clone());
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.until("the difference of the window", difference_done);
    assert_eq!(w.app().showing(), Show::Both);

    let colour = |[r, g, b]: [u8; 3], alpha: f32| [r, g, b, (alpha * 255.0).round() as u8];
    let fills = w.app().overlay().fills.clone();
    assert_eq!(
        fills[0].colour,
        colour(BACKGROUND, SHARED_DIM),
        "dimmed first"
    );
    let side = |c: [u8; 3]| -> Vec<Rect> {
        fills
            .iter()
            .filter(|f| f.colour == colour(c, SIDE_FILL_ALPHA))
            .map(|f| f.rect)
            .collect()
    };
    let (removed, added) = (side(FIRST_ONLY), side(SECOND_ONLY));
    assert_eq!(removed, vec![REMOVED]);
    assert_eq!(added, vec![ADDED]);
    let last_first = fills.iter().rposition(|f| f.rect == REMOVED).unwrap();
    let first_second = fills.iter().position(|f| f.rect == ADDED).unwrap();
    assert!(
        last_first < first_second,
        "the first side is filled before the second"
    );
    for (c, place) in [(FIRST_ONLY, REMOVED), (SECOND_ONLY, ADDED)] {
        let lines = difference_lines(&w, c);
        assert!(!lines.is_empty());
        assert!(
            lines
                .iter()
                .all(|(a, b)| inside(*a, place) && inside(*b, place))
        );
    }
    assert!(difference_lines(&w, RED).is_empty());

    let pixel = |w: &mut Window, at: Point| {
        let at = w.pos_of(at);
        let (rgb, [width, _]) = canvas_rgb(w);
        let [x, y] = w.px(at).map(|v| v as usize);
        let i = (y * width as usize + x) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]].map(i32::from)
    };
    let [r, g, b] = pixel(&mut w, Point::new(50, 50));
    assert!(
        r - b > 100 && g > 60,
        "orange where the first alone has a square: {r} {g} {b}"
    );
    let [r, _, b] = pixel(&mut w, Point::new(50, 200));
    assert!(
        b - r > 80,
        "blue where the second alone has a square: {r} {b}"
    );
    let shared_dimmed = pixel(&mut w, Point::new(650, 350));

    let notice = w.app().difference_notice().expect("a notice");
    assert!(
        notice
            .contains("1 pieces only in boxes_layers.gds (orange), 1 only in revision.gds (blue)"),
        "{notice}"
    );
    let legend = w.app().difference_legend().expect("a legend");
    assert_eq!(
        legend[0],
        (FIRST_ONLY, "only in boxes_layers.gds".to_string())
    );
    assert_eq!(legend[1], (SECOND_ONLY, "only in revision.gds".to_string()));

    w.h.key_press(egui::Key::D);
    w.h.step();
    w.settle();
    assert_eq!(w.app().showing(), Show::One);
    assert!(w.app().overlay().fills.is_empty());
    assert!(!difference_lines(&w, RED).is_empty());
    assert!(w.app().difference_legend().is_none());
    let shared = pixel(&mut w, Point::new(650, 350));
    assert!(
        (0..3).all(|i| shared_dimmed[i] <= shared[i]) && shared_dimmed != shared,
        "what the two share is dimmed when both are shown: {shared_dimmed:?} {shared:?}"
    );

    w.app_mut().save_view();
    let doc = dir.path().join("boxes_layers.gds.view.json");
    let text = fs::read_to_string(&doc).unwrap();
    assert!(text.contains(r#""show": "one""#), "{text}");
    w.app_mut().run(Command::BothLayouts);
    assert_eq!(w.app().showing(), Show::Both);
    w.app_mut().open_view(&doc).unwrap();
    assert_eq!(w.app().showing(), Show::One, "read back from the view");
    w.app_mut().run(Command::BothLayouts);
    w.app_mut().save_view();
    let text = fs::read_to_string(&doc).unwrap();
    assert!(!text.contains("show"), "{text}");
}

/// A layer hidden hides its difference too: with 0/0 hidden, only the piece on 0/1 is filled and
/// outlined, and the status bar counts it alone.
#[test]
fn a_hidden_layer_hides_its_difference() {
    let dir = scratch();
    let (first, second) = sided_revisions(dir.path());
    let mut a = args(Some(first), Some(dir.path().join("boxes.rctidx")));
    a.against = Some(second);
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.until("the difference of the window", difference_done);
    let mut v = w.app().current_view().unwrap();
    v.layers = vec![LayerView {
        key: LayerKey {
            layer: 0,
            datatype: 0,
        },
        visible: Some(false),
        colour: None,
    }];
    w.app_mut().apply_view(&v);
    w.settle();
    w.until("the difference of the window", difference_done);
    let side = |c: [u8; 3]| {
        w.app()
            .overlay()
            .fills
            .iter()
            .filter(|f| f.colour[..3] == c)
            .map(|f| f.rect)
            .collect::<Vec<_>>()
    };
    assert_eq!(side(FIRST_ONLY), Vec::<Rect>::new());
    assert_eq!(side(SECOND_ONLY), vec![ADDED]);
    assert!(difference_lines(&w, FIRST_ONLY).is_empty());
    assert!(!difference_lines(&w, SECOND_ONLY).is_empty());
    let notice = w.app().difference_notice().expect("a notice");
    assert!(notice.contains("0 pieces only in"), "{notice}");
}

/// A window holding more geometry than the comparison may read is answered too large, and nothing
/// of it is drawn: not a difference of the part read so far.
#[test]
fn a_window_over_the_bound_is_said_to_be_too_large_and_draws_nothing() {
    use rectilis_index::build::IndexOptions;
    use rectilis_viewer::difference::{Difference, Layout};

    let dir = scratch();
    let (first, second) = two_revisions(dir.path());
    let layout = |path: &Path| {
        let (index, _) =
            rectilis_index::open_or_build(path, None, &IndexOptions::default(), &mut |_| {})
                .unwrap();
        let top = index.top_cells()[0];
        Layout {
            index: Arc::new(index),
            top,
            generation: 1,
        }
    };
    let (a, b) = (layout(&first), layout(&second));
    let window = Rect {
        min: Point::new(0, 0),
        max: Point::new(800, 400),
    };
    let wait = |d: &mut Difference| {
        let started = Instant::now();
        while !d.poll() {
            assert!(started.elapsed() < WAIT, "the comparison never answered");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let mut d = Difference::default();
    d.ask(&a, &b, window, 1 << 20, None);
    wait(&mut d);
    assert!(matches!(d.state(), DifferenceState::Done(c) if c.pieces.len() == 1));
    assert!(d.shown().is_some());

    let moved = Rect {
        max: Point::new(801, 400),
        ..window
    };
    d.ask(&a, &b, moved, 64, None);
    wait(&mut d);
    assert!(
        matches!(d.state(), DifferenceState::TooLarge { bound: 64, .. }),
        "{:?}",
        d.state()
    );
    assert!(
        d.shown().is_none(),
        "nothing is drawn for a window too large"
    );
}

/// A view document naming a second layout (`rectilis view --against`), given by
/// `RECTILIS_AGAINST_VIEW`, opened in the window with pictures of the first and the second layout
/// written to `RECTILIS_VIEW_OUT`: a check to run by hand on real revisions, not a gate.
#[test]
#[ignore = "needs RECTILIS_AGAINST_VIEW and RECTILIS_VIEW_OUT"]
fn a_second_layout_on_a_real_layout() {
    let doc = PathBuf::from(std::env::var("RECTILIS_AGAINST_VIEW").unwrap());
    let out = PathBuf::from(std::env::var("RECTILIS_VIEW_OUT").unwrap());
    let mut a = args(None, None);
    a.view = Some(doc);
    let Some(mut w) = window_at(a, egui::vec2(1280.0, 800.0), 1.0) else {
        return;
    };
    w.settle();
    w.until("the difference of the window", difference_done);
    eprintln!("{}", w.app().difference_notice().unwrap());
    w.h.render()
        .unwrap()
        .save(out.join("viewer-first.png"))
        .unwrap();
    w.app_mut().run(Command::OtherLayout);
    w.settle();
    w.until("the difference again", difference_done);
    eprintln!("{}", w.app().difference_notice().unwrap());
    eprintln!(
        "{} texts drawn, {} left out for room",
        w.app().labels().len(),
        w.app().frame_summary().labels_hidden
    );
    w.h.render()
        .unwrap()
        .save(out.join("viewer-second.png"))
        .unwrap();
    // Saved with the second on screen: written beside the first, naming it.
    w.app_mut().save_view();
    eprintln!("{}", w.app().view_notice().unwrap());
    // The whole die: more geometry than the comparison may read.
    w.app_mut().run(Command::Fit);
    w.settle();
    w.until("an answer for the whole die", |h| {
        !h.state().difference().comparing()
    });
    eprintln!("{}", w.app().difference_notice().unwrap());
    w.h.render()
        .unwrap()
        .save(out.join("viewer-die.png"))
        .unwrap();
}

/// Another cell over the same window is another comparison: the answer of the cell before is not
/// kept for it.
#[test]
fn another_cell_over_the_same_window_is_compared_again() {
    use rectilis_index::build::IndexOptions;
    use rectilis_viewer::difference::{Difference, Layout};

    let dir = scratch();
    let case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .expect("a fixture case");
    let mut empty = case.library.structures[0].clone();
    empty.name = "EMPTY".to_string();
    empty.elements.clear();
    let mut library = case.library;
    library.structures.push(empty);
    let first = dir.path().join("first.gds");
    fs::write(&first, library_bytes(&library).unwrap()).unwrap();
    library.structures[0].elements.remove(0);
    let second = dir.path().join("second.gds");
    fs::write(&second, library_bytes(&library).unwrap()).unwrap();
    let layout = |path: &Path, cell: &str| {
        let (index, _) =
            rectilis_index::open_or_build(path, None, &IndexOptions::default(), &mut |_| {})
                .unwrap();
        let top = index.cell_by_name(cell).unwrap();
        Layout {
            index: Arc::new(index),
            top,
            generation: 1,
        }
    };
    let window = Rect {
        min: Point::new(0, 0),
        max: Point::new(800, 400),
    };
    let wait = |d: &mut Difference| {
        let started = Instant::now();
        while !d.poll() {
            assert!(started.elapsed() < WAIT, "the comparison never answered");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let mut d = Difference::default();
    d.ask(
        &layout(&first, "TOP"),
        &layout(&second, "TOP"),
        window,
        1 << 20,
        None,
    );
    wait(&mut d);
    assert!(matches!(d.state(), DifferenceState::Done(c) if c.pieces.len() == 1));
    d.ask(
        &layout(&first, "EMPTY"),
        &layout(&second, "EMPTY"),
        window,
        1 << 20,
        None,
    );
    wait(&mut d);
    assert!(
        matches!(d.state(), DifferenceState::Done(c) if c.pieces.is_empty()),
        "{:?}",
        d.state()
    );
}

/// With the second layout on screen, Save view still writes beside the first, so the file the
/// document names by its file name is the first and not the second.
#[test]
fn a_view_saved_with_the_second_layout_shown_names_the_first() {
    let dir = scratch();
    let first = gds_case(dir.path(), "boxes_layers");
    let mut case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .expect("a fixture case");
    case.library.structures[0].elements.remove(0);
    fs::create_dir(dir.path().join("rev")).unwrap();
    let second = dir.path().join("rev").join("boxes_layers.gds");
    fs::write(&second, library_bytes(&case.library).unwrap()).unwrap();
    {
        let mut a = args(Some(first.clone()), Some(dir.path().join("boxes.rctidx")));
        a.against = Some(second.clone());
        let Some(mut w) = window(a) else { return };
        w.settle();
        w.app_mut().run(Command::OtherLayout);
        w.settle();
        assert!(w.app().showing_second());
        w.until("the second index", |h| {
            h.state().current_view().is_ok_and(|v| v.against.is_some())
        });
        w.app_mut().save_view();
    }
    let doc = dir.path().join("boxes_layers.gds.view.json");
    assert!(
        !dir.path()
            .join("rev")
            .join("boxes_layers.gds.view.json")
            .exists(),
        "the view is not written beside the second"
    );
    let view = View::from_json(&fs::read_to_string(&doc).unwrap()).unwrap();
    assert_eq!(view.path, "boxes_layers.gds");
    assert_eq!(
        view.against.expect("the second layout").path,
        "rev/boxes_layers.gds"
    );
    let mut a = args(None, Some(dir.path().join("boxes.rctidx")));
    a.view = Some(doc);
    let Some(mut w) = window(a) else { return };
    w.settle();
    assert_eq!(w.app().path(), Some(first.as_path()));
    assert_eq!(w.app().against_path(), Some(second.as_path()));
}

/// A second layout without the cell on screen is not compared through its own top: the
/// difference of two other cells would be drawn as the difference of this one.
#[test]
fn a_second_layout_without_the_cell_on_screen_is_not_compared() {
    let dir = scratch();
    let first = gds_case(dir.path(), "boxes_layers");
    let mut case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .expect("a fixture case");
    case.library.structures[0].name = "RENAMED".to_string();
    let second = dir.path().join("renamed.gds");
    fs::write(&second, library_bytes(&case.library).unwrap()).unwrap();
    let mut a = args(Some(first), Some(dir.path().join("boxes.rctidx")));
    a.against = Some(second);
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.until("an answer", |h| {
        h.state().settled()
            && !h.state().difference().comparing()
            && !matches!(
                h.state().difference().state(),
                DifferenceState::Idle | DifferenceState::Comparing(_)
            )
    });
    assert!(
        matches!(w.app().difference().state(), DifferenceState::Failed(why) if why.contains("has no cell TOP")),
        "{:?}",
        w.app().difference().state()
    );
    assert!(w.app().difference().shown().is_none());
    assert!(w.app().overlay().outlines.is_empty());
    let notice = w.app().difference_notice().expect("a notice");
    assert!(notice.contains("has no cell TOP"), "{notice}");
}

/// A second layout holding other bytes than the view names is said in a banner as the first's
/// is, with what each holds, and stays said while the first is on screen.
#[test]
fn a_second_layout_of_other_bytes_is_warned_of_as_the_first_is() {
    let dir = scratch();
    let (first, second) = two_revisions(dir.path());
    {
        let mut a = args(Some(first.clone()), Some(dir.path().join("boxes.rctidx")));
        a.against = Some(second.clone());
        let Some(mut w) = window(a) else { return };
        w.settle();
        w.until("the second index", |h| {
            h.state().current_view().is_ok_and(|v| v.against.is_some())
        });
        w.app_mut().save_view();
    }
    let doc = dir.path().join("boxes_layers.gds.view.json");
    let mut view = View::from_json(&fs::read_to_string(&doc).unwrap()).unwrap();
    view.against.as_mut().unwrap().source.hash[0] ^= 1;
    fs::write(&doc, view.to_json()).unwrap();
    let mut a = args(None, Some(dir.path().join("boxes.rctidx")));
    a.view = Some(doc);
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.until("the warning", |h| !h.state().view_warnings().is_empty());
    let warnings = w.app().view_warnings();
    assert!(!w.app().showing_second());
    assert!(
        warnings.len() == 1
            && warnings[0].contains("other bytes")
            && warnings[0].contains(&portable_path(&second)),
        "{warnings:?}"
    );
}

/// A second layout whose index cannot be built says so, not that the difference waits for it.
#[test]
fn a_second_layout_that_cannot_be_indexed_says_so() {
    let dir = scratch();
    let first = gds_case(dir.path(), "boxes_layers");
    let second = dir.path().join("broken.gds");
    fs::write(&second, b"not a layout").unwrap();
    let mut a = args(Some(first), Some(dir.path().join("boxes.rctidx")));
    a.against = Some(second);
    let Some(mut w) = window(a) else { return };
    w.settle();
    w.until("the failure", |h| {
        h.state()
            .difference_notice()
            .is_some_and(|n| n.contains("could not be indexed"))
    });
}

// ---------------------------------------------------------------------------------------
// Bookmarks: a list of views, added to, named, walked and saved.
// ---------------------------------------------------------------------------------------

/// The window of the view on screen, as a view document would record it.
fn window_now(w: &Window) -> Rect {
    w.app().current_view().expect("a view").window
}

/// `M` adds the view on screen, a bookmark is named and given a note, `[` and `]` walk the list
/// and frame each as a view document opened is, and an entry moved or deleted takes the current
/// one with it. Saved and opened again with `--views`, the list goes to its first view.
#[test]
fn bookmarks_are_added_named_walked_and_deleted() {
    let dir = scratch();
    let list = dir.path().join("review.views.json");
    let (second, third) = {
        let Some(mut w) = boxes_window(dir.path()) else {
            return;
        };
        w.settle();
        w.app_mut().look_at(Point::new(50, 50), 0.5);
        w.h.step();
        w.h.key_press(egui::Key::M);
        w.h.step();
        w.app_mut().look_at(Point::new(300, 200), 2.0);
        w.h.step();
        w.app_mut().add_bookmark();
        w.app_mut().look_at(Point::new(700, 300), 1.0);
        w.h.step();
        w.app_mut().add_bookmark();
        // What each recorded is the window on screen when it was added.
        assert_eq!(window_now(&w), w.app().bookmarks().entries[2].view.window);
        let [first, second, third] = [0, 1, 2].map(|i| w.app().bookmarks().entries[i].view.window);
        assert!(first != second && second != third);
        let b = w.app().bookmarks();
        let names: Vec<&str> = b.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Bookmark 1", "Bookmark 2", "Bookmark 3"]);
        assert_eq!(b.current, Some(2));
        assert!(b.shown, "adding shows the panel");

        w.app_mut().rename_bookmark(0, "lower left");
        w.app_mut().rename_bookmark(0, "  ");
        w.app_mut().set_bookmark_note(0, Some("the first box"));
        assert_eq!(w.app().bookmarks().entries[0].name, "lower left");
        assert_eq!(
            w.app().bookmarks().entries[0].note.as_deref(),
            Some("the first box")
        );

        for (key, current, window) in [
            (egui::Key::OpenBracket, 1, second),
            (egui::Key::OpenBracket, 0, first),
            (egui::Key::OpenBracket, 0, first),
            (egui::Key::CloseBracket, 1, second),
        ] {
            w.h.key_press(key);
            // The key, then the fit the canvas makes of the bookmark's box.
            w.h.step();
            w.h.step();
            assert_eq!(w.app().bookmarks().current, Some(current));
            assert_eq!(window_now(&w), window, "bookmark {current}");
        }
        w.app_mut().go_to_bookmark(2);
        w.h.step();
        assert_eq!(window_now(&w), third);

        w.app_mut().move_bookmark(2, true);
        assert_eq!(w.app().bookmarks().current, Some(1));
        assert_eq!(w.app().bookmarks().entries[1].view.window, third);
        w.app_mut().delete_bookmark(0);
        let b = w.app().bookmarks();
        assert_eq!(b.current, Some(0));
        let windows: Vec<Rect> = b.entries.iter().map(|e| e.view.window).collect();
        assert_eq!(windows, [third, second]);
        // The first cannot go further up.
        w.app_mut().move_bookmark(0, true);
        assert_eq!(w.app().bookmarks().entries[0].view.window, third);
        w.app_mut().save_bookmarks(&list);
        assert!(
            w.app()
                .bookmarks()
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("saved")),
            "{:?}",
            w.app().bookmarks().notice
        );
        (second, third)
    };
    let read = ViewList::read(&list).unwrap();
    let windows: Vec<Rect> = read.entries.iter().map(|e| e.view.window).collect();
    assert_eq!(windows, [third, second]);
    let written: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(
        written["views"][0]["view"]["file"]["path"],
        "boxes_layers.gds"
    );

    let mut a = args(None, None);
    a.views = Some(list);
    let Some(mut w) = window(a) else { return };
    w.settle();
    let opened = full_path(&dir.path().join("boxes_layers.gds"));
    assert_eq!(w.app().path(), Some(Path::new(&opened)));
    assert_eq!(w.app().bookmarks().current, Some(0));
    assert_eq!(window_now(&w), third);
    assert!(w.app().view_warnings().is_empty());
}

/// A bookmark of other bytes than the file open says so in a banner, as a view document opened
/// does, and one of another file opens that file; a single view document given as a list is
/// refused as one.
#[test]
fn a_bookmark_of_other_bytes_or_another_file_says_so() {
    let dir = scratch();
    let (first, second) = two_revisions(dir.path());
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let here = w.app().current_view().unwrap();
    let mut other_bytes = here.clone();
    other_bytes.source.hash[0] ^= 1;
    let mut elsewhere = here.clone();
    elsewhere.path = second.display().to_string();
    elsewhere.source = rectilis_index::open_or_build(
        &second,
        None,
        &rectilis_index::build::IndexOptions::default(),
        &mut |_| {},
    )
    .unwrap()
    .0
    .source_fingerprint();
    let entry = |name: &str, view: View| ViewEntry::checked(name.into(), None, view).unwrap();
    let list = dir.path().join("l.views.json");
    ViewList {
        entries: vec![
            entry("other bytes", other_bytes),
            entry("revision", elsewhere),
            entry("as it is", here),
        ],
    }
    .write(&list)
    .unwrap();

    w.app_mut().open_bookmarks(&list);
    w.h.step();
    assert_eq!(
        w.app().path(),
        Some(first.as_path()),
        "the file open is kept"
    );
    let warnings = w.app().view_warnings();
    assert!(
        warnings.len() == 1 && warnings[0].contains("other bytes"),
        "{warnings:?}"
    );

    w.app_mut().step_bookmark(true);
    w.settle();
    // Read from a list, a path is the list's folder in full, links followed, in the form a view
    // document writes.
    let second = full_path(&second);
    assert_eq!(w.app().path(), Some(Path::new(&second)));
    assert!(w.app().view_warnings().is_empty());

    w.app_mut().step_bookmark(true);
    w.settle();
    assert_eq!(w.app().path(), Some(Path::new(&full_path(&first))));
    assert!(w.app().view_warnings().is_empty());

    let doc = dir.path().join("one.view.json");
    fs::write(&doc, w.app().current_view().unwrap().to_json()).unwrap();
    w.app_mut().open_bookmarks(&doc);
    let notice = w.app().bookmarks().notice.clone().unwrap_or_default();
    assert!(notice.contains("is a view document"), "{notice}");
    assert_eq!(w.app().bookmarks().entries.len(), 3, "the list held stays");
}

/// Bookmarks not saved are not dropped without a word: opening another list, or closing the
/// window, is refused once with the panel saying so, and done when asked again; once saved, either
/// is done at once.
#[test]
fn bookmarks_not_saved_are_kept_until_asked_again() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let other = dir.path().join("other.views.json");
    ViewList {
        entries: vec![
            ViewEntry::checked("theirs".into(), None, w.app().current_view().unwrap()).unwrap(),
        ],
    }
    .write(&other)
    .unwrap();
    w.app_mut().add_bookmark();
    let close = |w: &mut Window| {
        w.h.input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        w.h.step();
        w.h.output().viewport_output[&egui::ViewportId::ROOT]
            .commands
            .contains(&egui::ViewportCommand::CancelClose)
    };
    let not_saved = |w: &Window| {
        w.app()
            .bookmarks()
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("not saved"))
    };

    assert!(close(&mut w), "the first close is cancelled");
    assert!(not_saved(&w), "{:?}", w.app().bookmarks().notice);
    assert!(!close(&mut w), "the second close is not");

    w.app_mut().rename_bookmark(0, "mine");
    w.app_mut().open_bookmarks(&other);
    assert!(not_saved(&w), "{:?}", w.app().bookmarks().notice);
    assert_eq!(w.app().bookmarks().entries[0].name, "mine");
    w.app_mut().open_bookmarks(&other);
    assert_eq!(w.app().bookmarks().entries[0].name, "theirs");

    w.app_mut().add_bookmark();
    w.app_mut()
        .save_bookmarks(&dir.path().join("mine.views.json"));
    assert!(!close(&mut w), "a saved list is closed at once");
    w.app_mut().open_bookmarks(&other);
    assert_eq!(w.app().bookmarks().entries.len(), 1);
}

/// Save bookmarks keeps what `rectilis view --add` added to the file after the window read it,
/// and does not write over a list changed in any other way until it is asked twice.
#[test]
fn saving_bookmarks_keeps_what_was_added_to_the_file_since() {
    let dir = scratch();
    let list = dir.path().join("review.views.json");
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let notice = |w: &Window| w.app().bookmarks().notice.clone().unwrap_or_default();
    let names = |l: &ViewList| l.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    w.app_mut().add_bookmark();
    w.app_mut().save_bookmarks(&list);
    assert!(notice(&w).contains("saved to"), "{}", notice(&w));

    let view = w.app().current_view().expect("a view");
    ViewList::add(
        &list,
        view.clone(),
        Some("from the command line".into()),
        None,
    )
    .unwrap();
    w.app_mut().add_bookmark();
    w.app_mut().save_bookmarks(&list);
    assert!(notice(&w).contains("1 view added"), "{}", notice(&w));
    let saved = ViewList::read(&list).unwrap();
    assert_eq!(
        names(&saved),
        ["Bookmark 1", "Bookmark 2", "from the command line"]
    );
    assert_eq!(w.app().bookmarks().entries, saved.entries);

    let theirs = ViewList {
        entries: vec![ViewEntry::checked("theirs".into(), None, view).unwrap()],
    };
    theirs.write(&list).unwrap();
    w.app_mut().rename_bookmark(0, "mine");
    w.app_mut().save_bookmarks(&list);
    assert!(notice(&w).contains("not saved"), "{}", notice(&w));
    assert_eq!(names(&ViewList::read(&list).unwrap()), ["theirs"]);
    w.app_mut().save_bookmarks(&list);
    assert!(notice(&w).contains("saved to"), "{}", notice(&w));
    assert_eq!(
        names(&ViewList::read(&list).unwrap()),
        ["mine", "Bookmark 2", "from the command line"]
    );
}

/// A list of views, given by `RECTILIS_VIEWS_LIST`, opened in the window with the Bookmarks panel
/// shown and a picture of each entry written to `RECTILIS_VIEW_OUT`: a check to run by hand on a
/// real layout, not a gate.
#[test]
#[ignore = "needs RECTILIS_VIEWS_LIST and RECTILIS_VIEW_OUT"]
fn bookmarks_on_a_real_layout() {
    let list = PathBuf::from(std::env::var("RECTILIS_VIEWS_LIST").unwrap());
    let out = PathBuf::from(std::env::var("RECTILIS_VIEW_OUT").unwrap());
    let mut a = args(None, None);
    a.views = Some(list);
    let Some(mut w) = window_at(a, egui::vec2(1280.0, 800.0), 1.0) else {
        return;
    };
    let n = w.app().bookmarks().entries.len();
    for i in 0..n {
        if i > 0 {
            w.h.key_press(egui::Key::CloseBracket);
        }
        w.settle();
        eprintln!(
            "{}: {:?} {:?}",
            i + 1,
            w.app().bookmarks().entries[i].name,
            w.app().view_warnings()
        );
        w.h.render()
            .unwrap()
            .save(out.join(format!("viewer-bookmark-{}.png", i + 1)))
            .unwrap();
    }
}

// ---------------------------------------------------------------------------------------
// Moving about a hierarchy: hiding a cell, the grid, back and forward, looking out.
// ---------------------------------------------------------------------------------------

/// Hiding a cell shrinks the top's extent to what is left of it, so Fit frames what is drawn: in
/// `texts` the top's own rectangle and two labels span (0, 0) to (500, 500), and MID, placed at
/// x = 1,000, is the rest of its stored box.
#[test]
fn fitting_a_view_with_a_hidden_cell_fits_what_is_left() {
    let dir = scratch();
    let file = gds_case(dir.path(), "texts");
    let Some(mut w) = window(args(Some(file), Some(dir.path().join("texts.rctidx")))) else {
        return;
    };
    w.settle();
    let whole = w.app().top_bbox().expect("the top's box");
    assert!(whole.max.x > 500, "{whole:?}");
    w.app_mut().hide_cell("MID".into());
    w.h.step();
    let left = Rect {
        min: Point::new(0, 0),
        max: Point::new(500, 500),
    };
    assert_eq!(w.app().top_bbox(), Some(left));
    w.app_mut().run(Command::Fit);
    w.h.step();
    let seen = w.app().camera().visible();
    assert!(
        seen.contains(left.min) && seen.contains(left.max),
        "{seen:?}"
    );
    assert!(seen.max.x < whole.max.x, "{seen:?} against {whole:?}");
}

/// The fit a new top is given is of what the hidden cells leave of it too, not its stored box:
/// with MID hidden in `texts`, showing TOP as the top frames (0, 0) to (500, 500) without Fit.
#[test]
fn a_new_top_with_a_hidden_cell_is_fitted_to_what_is_left() {
    let dir = scratch();
    let file = gds_case(dir.path(), "texts");
    let Some(mut w) = window(args(Some(file), Some(dir.path().join("texts.rctidx")))) else {
        return;
    };
    w.settle();
    let whole = w.app().top_bbox().expect("the top's box");
    let top = w.app().shape().expect("a top").top;
    w.app_mut().hide_cell("MID".into());
    w.h.step();
    w.app_mut().show_as_top(top);
    w.h.step();
    w.h.step();
    let left = Rect {
        min: Point::new(0, 0),
        max: Point::new(500, 500),
    };
    let seen = w.app().camera().visible();
    assert!(
        seen.contains(left.min) && seen.contains(left.max),
        "{seen:?}"
    );
    assert!(seen.max.x < whole.max.x, "{seen:?} against {whole:?}");
}

/// `#` shows the grid and the view keeps it; hiding a cell is in the view; Back returns the view
/// before each change and Forward the one after, byte for byte; a view looking into a placement
/// is let go of one level at a time by `U`.
#[test]
fn hiding_the_grid_and_the_history_are_in_the_view() {
    let dir = scratch();
    let file = gds_case(dir.path(), "aref_grid");
    let Some(mut w) = window(args(Some(file), Some(dir.path().join("grid.rctidx")))) else {
        return;
    };
    w.settle();
    let first = w.app().current_view().unwrap().to_json();
    w.h.event(egui::Event::Text("#".into()));
    w.h.step();
    let gridded = w.app().current_view().unwrap();
    assert!(gridded.grid.is_some(), "{}", gridded.to_json());
    w.app_mut().hide_cell("UNIT".into());
    w.h.step();
    let hidden = w.app().current_view().unwrap();
    assert_eq!(hidden.hidden_cells, ["UNIT"]);
    assert_eq!(w.app().history_steps(), (2, 0));

    w.app_mut().run(Command::Back);
    w.h.step();
    assert_eq!(w.app().current_view().unwrap().to_json(), gridded.to_json());
    w.app_mut().run(Command::Back);
    w.h.step();
    assert_eq!(w.app().current_view().unwrap().to_json(), first);
    w.app_mut().run(Command::Forward);
    w.h.step();
    assert_eq!(w.app().current_view().unwrap().to_json(), gridded.to_json());
    w.h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::CloseBracket);
    w.h.step();
    assert_eq!(w.app().current_view().unwrap().to_json(), hidden.to_json());

    // A view looking into the first copy of the grid: `U` lets the step go.
    let mut deep = hidden.clone();
    deep.context = vec![rectilis_index::view::ContextStep {
        cell: "UNIT".into(),
        placement: rectilis_index::model::Placement {
            at: Point::new(0, 0),
            mirror_x: false,
            angle_deg: 0.0,
            magnification: 1.0,
        },
        copy: rectilis_index::pick::RepCopy::Grid { col: 0, row: 0 },
    }];
    w.app_mut().apply_view(&deep);
    w.settle();
    assert_eq!(w.app().current_view().unwrap().context, deep.context);
    w.h.key_press(egui::Key::U);
    w.h.step();
    assert!(w.app().current_view().unwrap().context.is_empty());
}

/// A hidden cell is not drawn, so a click where it would be picks nothing of it, and there is
/// nothing to look into: hiding LEAF leaves MID nothing to draw either.
#[test]
fn a_click_on_a_hidden_cell_picks_nothing_of_it() {
    let dir = scratch();
    let Some(mut w) = named_window(dir.path()) else {
        return;
    };
    w.settle();
    // Copy (1, 1) of LEAF in the MID at (1000, 0), as `a_click_in_a_placed_cell_...` picks it.
    w.click_at(Point::new(1120, 115));
    assert!(w.app().selection().is_some());
    w.h.key_press(egui::Key::Escape);
    w.h.step();
    w.app_mut().hide_cell("LEAF".into());
    w.settle();
    w.click_at(Point::new(1120, 115));
    assert!(
        w.app().selection().is_none(),
        "{:?}",
        w.app().selection().map(|s| s.hit().clone())
    );
    w.app_mut().run(Command::LookInto);
    w.h.step();
    assert!(w.app().current_view().unwrap().context.is_empty());
}
