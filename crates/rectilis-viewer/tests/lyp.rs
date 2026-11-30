// SPDX-License-Identifier: MIT OR Apache-2.0
//! `.lyp` layer properties: how a file's table reaches the layer panel and the canvas. The
//! reader and the writer are the core's, and their tests are `rectilis-index`'s `layer_file`.
//!
//! The window tests use the harness of `tests/layers.rs`: one device for the binary, taken in
//! turns, waits until-style with a ceiling.
use std::fs;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui_wgpu::{self, RenderState};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use egui_kittest::wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup};
use rectilis_fixtures::{cases, layers_oasis, library_bytes};
use rectilis_index::model::LayerKey;
use rectilis_index::qcache::QueryCache;
use rectilis_index::style::{LayerLook, LayerTable, Node, Tab};
use rectilis_index::view::{LayerFile, ViewList};
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::app::{BACKGROUND, ViewerApp, ViewerArgs};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::document::DocState;
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::render_still_with;
use rectilis_viewer::style::default_colour;
use rectilis_viewer::ui::layers::{LayerCount, LayerPanel};

const WAIT: Duration = Duration::from_secs(120);

fn key(layer: u64, datatype: u64) -> LayerKey {
    LayerKey { layer, datatype }
}

fn sample_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rectilis-index/tests/data/sample.lyp")
}

fn entry(
    key: Option<LayerKey>,
    name: Option<&str>,
    fill: Option<[u8; 3]>,
    visible: Option<bool>,
) -> Node {
    Node {
        look: LayerLook {
            key,
            name: name.map(str::to_string),
            fill,
            visible,
            ..LayerLook::default()
        },
        members: Vec::new(),
    }
}

/// A table of one tab holding `nodes`.
fn table(nodes: Vec<Node>) -> LayerTable {
    LayerTable {
        tabs: vec![Tab { name: None, nodes }],
        ..LayerTable::default()
    }
}

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

// ---------------------------------------------------------------------------------------
// Applying, without a window.
// ---------------------------------------------------------------------------------------

/// An indexed source of a file whose one cell has a rectangle on each of `layers` (datatype 0).
fn indexed(dir: &Path, name: &str, layers: &[u64], generation: u64) -> DataSource {
    let file = dir.join(format!("{name}.oas"));
    fs::write(&file, layers_oasis(layers).unwrap()).unwrap();
    let idx = dir.join(format!("{name}.rctidx"));
    let (index, _) =
        open_or_build(&file, Some(&idx), &IndexOptions::default(), &mut |_| {}).unwrap();
    DataSource::Indexed {
        index: Arc::new(index),
        cache: Arc::new(QueryCache::new(1 << 20)),
        generation,
    }
}

/// A layer the file names that the source does not have yet is kept, and applies when a source
/// lists it. Later edits in the panel win over the file; loading the file again wins over them.
#[test]
fn lyp_waits_for_layers_and_edits_win() {
    let dir = scratch();
    let first = indexed(dir.path(), "first", &[2, 5], 1);
    let second = indexed(dir.path(), "second", &[1, 2, 5, 7], 2);
    let lyp = table(vec![
        entry(Some(key(7, 0)), Some("LATE"), Some([7, 7, 7]), Some(false)),
        entry(Some(key(5, 0)), Some("FIVE"), Some([5, 5, 5]), None),
        entry(None, Some("no layer"), Some([1, 1, 1]), Some(false)),
    ]);
    let mut panel = LayerPanel::new();
    panel.set_source(&first, &first.layers(), Some(first.top_cells()[0]));
    panel.apply_table(&lyp);
    let s = panel.styles();
    assert_eq!(s.colour(0), default_colour(0), "2/0 is not in the file");
    assert!(s.visible(0));
    assert_eq!(s.colour(1), [5, 5, 5]);
    assert_eq!(s.get(1).unwrap().name.as_deref(), Some("FIVE"));
    assert!(s.visible(1), "the file leaves 5/0's visibility alone");
    assert_eq!(panel.rows()[1].name.as_deref(), Some("FIVE"));
    // The panel's filter finds the file's name.
    panel.set_filter("five");
    assert_eq!(panel.shown().len(), 1);
    panel.set_filter("");
    // 7/0 is kept for later.
    assert_eq!(panel.user_styles().get(key(7, 0)).colour, Some([7, 7, 7]));

    panel.set_source(&second, &second.layers(), Some(second.top_cells()[0]));
    let s = panel.styles();
    assert_eq!(
        s.colour(3),
        [7, 7, 7],
        "7/0 takes the file's colour when it appears"
    );
    assert!(!s.visible(3));
    assert_eq!(s.get(3).unwrap().name.as_deref(), Some("LATE"));
    assert_eq!(s.colour(2), [5, 5, 5], "5/0 keeps it in its new slot");
    assert_eq!(s.colour(0), default_colour(0));

    // An edit after the file wins.
    panel.set_colour(key(5, 0), [9, 9, 9]);
    panel.set_visible(key(7, 0), true);
    assert_eq!(panel.styles().colour(2), [9, 9, 9]);
    assert!(panel.styles().visible(3));
    // Loading the file again sets what it names, and leaves what it does not.
    panel.set_visible(key(5, 0), false);
    panel.apply_table(&lyp);
    assert_eq!(panel.styles().colour(2), [5, 5, 5]);
    assert!(
        !panel.styles().visible(2),
        "the file does not set 5/0's visibility"
    );
    assert!(!panel.styles().visible(3));
    assert!(panel.release(Duration::from_secs(10)));
    drop((first, second));
}

// ---------------------------------------------------------------------------------------
// The window.
// ---------------------------------------------------------------------------------------

static TURN: Mutex<()> = Mutex::new(());
static BASE: OnceLock<Option<RenderState>> = OnceLock::new();

fn make_state() -> Option<RenderState> {
    catch_unwind(|| {
        create_render_state(
            default_wgpu_setup(),
            egui_wgpu::RendererOptions::PREDICTABLE,
        )
    })
    .ok()
}

fn shared_state() -> Option<(RenderState, MutexGuard<'static, ()>)> {
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let base = BASE.get_or_init(make_state);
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

fn window(file: PathBuf, index: PathBuf, lyp: Option<PathBuf>) -> Option<Window> {
    let (rs, turn) = shared_state()?;
    let args = ViewerArgs {
        file: Some(file),
        index: Some(index),
        budget: ViewerBudget::split(1 << 30).expect("the minimum budget"),
        threads: 2,
        lyp,
        view: None,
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
    Some(Window { h, rs, _turn: turn })
}

impl Window {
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

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.h.step();
        }
    }

    fn canvas(&mut self) -> Vec<u8> {
        let [left, top, width, height] = self.app().canvas_pixels().expect("a canvas");
        let image = self.h.render().expect("a picture");
        let mut out = Vec::new();
        for y in top..top + height {
            for x in left..left + width {
                out.extend_from_slice(&image.get_pixel(x, y).0[..3]);
            }
        }
        out
    }

    fn still(&self) -> Vec<u8> {
        let app = self.app();
        let still = render_still_with(
            &self.rs.device,
            &self.rs.queue,
            app.error_sink(),
            app.source().unwrap(),
            &app.shape().unwrap(),
            app.camera(),
            app.styles(),
            BACKGROUND,
        )
        .expect("a still");
        still.chunks(4).flat_map(|p| p[..3].to_vec()).collect()
    }

    fn slot(&self, k: LayerKey) -> usize {
        let panel = self.app().layer_panel().expect("a panel");
        panel
            .rows()
            .iter()
            .position(|r| r.key == k)
            .expect("the layer is listed")
    }

    fn requested(&self) -> u64 {
        self.app().scheduler_stats().requested
    }

    /// Types `path` into the layer properties field and presses its Load button.
    fn load_lyp(&mut self, path: &Path) {
        let field = self.h.get_by_label("Layer properties");
        field.focus();
        self.h
            .key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        self.h.key_press(egui::Key::Backspace);
        let field = self.h.get_by_label("Layer properties");
        field.type_text(&path.display().to_string());
        self.frames(1);
        self.h.get_by_label("Load").click();
        self.frames(3);
    }
}

fn boxes_gds(dir: &Path) -> PathBuf {
    let path = dir.join("boxes.gds");
    let case = cases()
        .into_iter()
        .find(|c| c.name == "boxes_layers")
        .expect("a fixture case");
    fs::write(&path, library_bytes(&case.library).unwrap()).unwrap();
    path
}

#[test]
fn lyp_applies_to_layers() {
    let dir = scratch();
    let file = boxes_gds(dir.path());
    let Some(mut w) = window(file, dir.path().join("boxes.rctidx"), Some(sample_path())) else {
        return;
    };
    w.settle();
    assert_eq!(w.app().lyp_error(), None);
    let styles = w.app().styles().clone();
    let rows = w.app().layer_panel().unwrap().rows().to_vec();
    assert_eq!(rows.len(), 15);
    for (slot, r) in rows.iter().enumerate() {
        let s = styles.get(slot).unwrap();
        let (name, colour, visible) = match (r.key.layer, r.key.datatype) {
            (1, 0) => (Some("DIFF"), [0xff, 0x80, 0], true),
            (255, 1) => (Some("POLY"), [0x33, 0x66, 0xcc], false),
            (32768, 0) => (Some("NWELL"), [0, 0xff, 0], true),
            (32768, 255) => (Some("PWELL"), [0, 0, 0xff], false),
            // A bad colour in the file: the default stays, the name is taken.
            (65535, 1) => (Some("METAL9"), default_colour(slot), true),
            _ => (None, default_colour(slot), true),
        };
        assert_eq!(s.name.as_deref(), name, "{}", r.label);
        assert_eq!(r.name.as_deref(), name, "{}", r.label);
        assert_eq!(s.colour, colour, "{}", r.label);
        assert_eq!(s.visible, visible, "{}", r.label);
    }
    // The layer the file names that this layout lacks is kept.
    let kept = w.app().layer_panel().unwrap().user_styles().get(key(63, 0));
    assert_eq!(kept.colour, Some([0xc0; 3]));
    assert!(
        w.h.query_by_label("DIFF").is_some(),
        "the name is on screen"
    );
    let canvas = w.canvas();
    assert_eq!(canvas, w.still(), "the canvas draws the file's styles");

    // Loading another file through the field: drawn at once, no new scene.
    let requested = w.requested();
    let other = dir.path().join("other.lyp");
    fs::write(
        &other,
        "<layer-properties><properties><fill-color>#ffffff</fill-color>\
         <source>0/0</source></properties></layer-properties>",
    )
    .unwrap();
    w.load_lyp(&other);
    assert_eq!(w.app().lyp_error(), None);
    let zero = w.slot(key(0, 0));
    assert_eq!(w.app().styles().colour(zero), [255, 255, 255]);
    // The second file takes the first one's place: what only the first set goes, so what is on
    // screen is what a view naming the second draws.
    let one = w.slot(key(1, 0));
    assert_eq!(w.app().styles().colour(one), default_colour(one));
    assert_eq!(w.app().styles().get(one).unwrap().name, None);
    // The first file's outline goes with it, so the tiles are built again, once; reloading the
    // second file below changes no outline and asks for no new scene.
    w.settle();
    assert!(
        w.requested() > requested,
        "the tiles are built without the outline"
    );
    let after = w.canvas();
    assert_ne!(after, canvas);
    assert_eq!(after, w.still());
    let requested = w.requested();

    // A panel edit after the file wins; loading the file again wins over the edit.
    w.h.state_mut().set_layer_colour(key(0, 0), [1, 2, 3]);
    w.frames(2);
    assert_eq!(w.app().styles().colour(zero), [1, 2, 3]);
    w.load_lyp(&other);
    assert_eq!(w.app().styles().colour(zero), [255, 255, 255]);

    // A file that cannot be read: said so, nothing changes.
    let before = w.app().styles().clone();
    w.load_lyp(&dir.path().join("missing.lyp"));
    assert!(w.app().lyp_error().is_some());
    assert_eq!(*w.app().styles(), before);
    assert_eq!(w.requested(), requested);
}

/// A view saved after one layer file and then another reproduces what is on screen: the second
/// file's looks, and the panel edits made since, and nothing only the first file gave.
#[test]
fn a_view_saved_after_two_layer_files_draws_what_is_on_screen() {
    let dir = scratch();
    let file = boxes_gds(dir.path());
    let Some(mut w) = window(file, dir.path().join("boxes.rctidx"), Some(sample_path())) else {
        return;
    };
    w.settle();
    let other = dir.path().join("other.lyp");
    fs::write(
        &other,
        "<layer-properties><properties><fill-color>#ffffff</fill-color>\
         <frame-color>#00ff00</frame-color><dither-pattern>I3</dither-pattern>\
         <source>0/0</source></properties></layer-properties>",
    )
    .unwrap();
    w.load_lyp(&other);
    assert_eq!(w.app().lyp_error(), None);
    w.h.state_mut().set_layer_colour(key(2, 0), [1, 2, 3]);
    w.frames(2);
    let shown = w.app().styles().clone();
    let doc = dir.path().join("saved.view.json");
    w.app().current_view().unwrap().write(&doc).unwrap();
    // Something else on screen, then the view again.
    w.load_lyp(&sample_path());
    w.h.state_mut().set_layer_colour(key(2, 0), [9, 9, 9]);
    assert_ne!(*w.app().styles(), shown);
    w.h.state_mut().open_view(&doc).unwrap();
    w.frames(2);
    assert_eq!(
        *w.app().styles(),
        shown,
        "the view draws what was on screen"
    );
}

/// A view that names no layer file leaves the file loaded in place, the view's own layer changes
/// over it: a file the reader loaded is the reader's choice, and `rectilis render --view --lyp`
/// draws the same picture. A view saved then names the file still loaded.
#[test]
fn a_view_without_a_layer_file_keeps_the_one_loaded() {
    let dir = scratch();
    let file = boxes_gds(dir.path());
    let Some(mut w) = window(file, dir.path().join("boxes.rctidx"), Some(sample_path())) else {
        return;
    };
    w.settle();
    let loaded = w.app().styles().clone();
    let mut view = w.app().current_view().unwrap();
    let named = view.layer_file.clone().expect("the loaded file is named");
    view.layer_file = None;
    view.layers.clear();
    let doc = dir.path().join("plain.view.json");
    view.write(&doc).unwrap();
    // A change of the panel's, which the view does not hold, goes; the file's looks stay.
    w.h.state_mut().set_layer_colour(key(2, 0), [9, 9, 9]);
    w.h.state_mut().open_view(&doc).unwrap();
    w.frames(2);
    assert_eq!(*w.app().styles(), loaded, "the loaded file's looks");
    assert_eq!(w.app().current_view().unwrap().layer_file, Some(named));
}

/// `--lyp` given with `--views` wins over the layer file a bookmark's view names, as it wins with
/// `--view`: the window draws the file asked for by name, and a view saved names it.
#[test]
fn lyp_wins_over_the_layer_file_of_a_bookmark() {
    let dir = scratch();
    let file = boxes_gds(dir.path());
    let index = dir.path().join("boxes.rctidx");
    let other = dir.path().join("other.lyp");
    fs::write(
        &other,
        "<layer-properties><properties><fill-color>#ffffff</fill-color>\
         <source>1/0</source></properties></layer-properties>",
    )
    .unwrap();
    // The view a bookmark holds, naming the other file.
    let doc = {
        let Some(mut w) = window(file.clone(), index.clone(), Some(other.clone())) else {
            return;
        };
        w.settle();
        let view = w.app().current_view().unwrap();
        assert!(view.layer_file.is_some());
        let list = dir.path().join("marks.views.json");
        ViewList::add(&list, view, Some("first".into()), None).unwrap();
        list
    };
    let (rs, turn) = shared_state().expect("the device the first window had");
    let args = ViewerArgs {
        file: None,
        index: Some(index),
        budget: ViewerBudget::split(1 << 30).expect("the minimum budget"),
        threads: 2,
        lyp: Some(sample_path()),
        view: None,
        views: Some(doc),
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
    assert_eq!(w.app().lyp_error(), None);
    let sample = LayerFile::of(sample_path().to_str().unwrap()).unwrap();
    let saved = w.app().current_view().unwrap().layer_file.unwrap();
    assert_eq!(saved.source, sample.source, "the --lyp file is drawn");
}

/// A `--lyp` that cannot be read opens the layout anyway and says why.
#[test]
fn bad_lyp_argument_is_reported() {
    let dir = scratch();
    let file = boxes_gds(dir.path());
    let bad = dir.path().join("bad.lyp");
    fs::write(&bad, "<layer-properties>").unwrap();
    let Some(mut w) = window(file, dir.path().join("boxes.rctidx"), Some(bad)) else {
        return;
    };
    w.settle();
    let err = w.app().lyp_error().expect("an error").to_string();
    assert!(err.contains("bad.lyp"), "{err}");
    let styles = w.app().styles();
    for slot in 0..styles.len() {
        assert_eq!(styles.colour(slot), default_colour(slot));
        assert!(styles.visible(slot));
    }
}

/// The layer properties bar reads like the File bar: the path, then the button that acts on it,
/// with the button inside the panel. Enter and the button both ask for the path.
#[test]
fn lyp_bar_puts_load_after_the_path() {
    let asked = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let seen = asked.clone();
    let mut field = String::from("kit.lyp");
    let mut h = Harness::builder()
        .with_size(egui::vec2(300.0, 120.0))
        .build_ui(move |ui| {
            if let Some(p) = LayerPanel::lyp_bar(ui, &mut field, None) {
                seen.lock().unwrap().push(p);
            }
        });
    h.run();
    let edit = h.get_by_label("Layer properties").rect();
    let load = h.get_by_label("Load").rect();
    assert!(
        load.min.x >= edit.max.x,
        "Load {load:?} is not after the field {edit:?}"
    );
    assert!(load.max.x <= 300.0, "Load {load:?} runs past the panel");
    assert!(edit.width() > 100.0, "the field is squeezed to {edit:?}");
    h.get_by_label("Load").click();
    h.run();
    assert_eq!(*asked.lock().unwrap(), [PathBuf::from("kit.lyp")]);
}
