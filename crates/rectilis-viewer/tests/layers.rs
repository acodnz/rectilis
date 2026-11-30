// SPDX-License-Identifier: MIT OR Apache-2.0
//! The layer panel under `egui_kittest`: visibility, colours, names, counts, the filter and the
//! panel-wide buttons, and styles kept across the preview-to-index swap.
//!
//! The harness is the one `tests/app.rs` uses (Task 0's route 1): kittest needs a whole
//! `RenderState`, which `tests/common::gpu()` does not make, so this binary keeps its own, one
//! device for all its tests, taken in turns. Waits are until-style with a ceiling.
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
use rectilis_fixtures::{
    LargeMode, LargeOptions, cases, generate_large, layers_oasis, library_bytes, named_layers_oasis,
};
use rectilis_index::model::LayerKey;
use rectilis_index::qcache::QueryCache;
use rectilis_index::store::IndexLock;
use rectilis_index::totals::expanded_totals;
use rectilis_index::{IndexOptions, open_or_build};
use rectilis_viewer::app::{BACKGROUND, ViewerApp, ViewerArgs};
use rectilis_viewer::budget::ViewerBudget;
use rectilis_viewer::document::DocState;
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::render_still_with;
use rectilis_viewer::style::default_colour;
use rectilis_viewer::ui::layers::{LayerCount, LayerPanel};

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

fn window(file: PathBuf, index: PathBuf) -> Option<Window> {
    let (rs, turn) = shared_state()?;
    let args = ViewerArgs {
        file: Some(file),
        index: Some(index),
        budget: ViewerBudget::split(1 << 30).expect("the minimum budget"),
        threads: 2,
        lyp: None,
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

    /// Until the index is in use, every visible tile is drawn exactly and the counts are in.
    fn settle(&mut self) {
        self.until("a settled view", |h| {
            let app = h.state();
            matches!(app.document_state(), Some(DocState::Ready))
                && app.settled()
                && app.layer_panel().is_some_and(|p| {
                    p.rows()
                        .iter()
                        .all(|r| matches!(r.count, LayerCount::Known(_)))
                })
        });
    }

    /// Steps a few frames, so a change made in the panel reaches the canvas.
    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.h.step();
        }
    }

    /// The canvas's RGB bytes.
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

    /// The still of the window's camera, source and styles: what the canvas must show.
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

    fn requested(&self) -> u64 {
        self.app().scheduler_stats().requested
    }

    fn generation(&self) -> u64 {
        self.app().source().unwrap().generation()
    }

    /// The labels of the rows the panel shows, in order.
    fn shown(&self) -> Vec<String> {
        let panel = self.app().layer_panel().expect("a panel");
        panel.shown().into_iter().map(|r| r.label.clone()).collect()
    }

    /// The slot of `key` in the current layer list.
    fn slot(&self, key: LayerKey) -> usize {
        let panel = self.app().layer_panel().expect("a panel");
        panel
            .rows()
            .iter()
            .position(|r| r.key == key)
            .expect("the layer is listed")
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
    let case = cases()
        .into_iter()
        .find(|c| c.name == name)
        .expect("a fixture case");
    fs::write(&path, library_bytes(&case.library).unwrap()).unwrap();
    path
}

fn boxes_window(dir: &Path) -> Option<Window> {
    window(gds_case(dir, "boxes_layers"), dir.join("boxes.rctidx"))
}

fn key(layer: u64, datatype: u64) -> LayerKey {
    LayerKey { layer, datatype }
}

/// The fixture with names and a hierarchy (see [`named_layers_oasis`]).
fn named_oasis(dir: &Path) -> PathBuf {
    let path = dir.join("named.oas");
    fs::write(&path, named_layers_oasis().unwrap()).unwrap();
    path
}

/// An indexed source of a file whose one cell has a rectangle on each of `layers` (datatype 0),
/// at `generation`.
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

/// Polls the panel until its count is in, or fails after [`WAIT`].
fn counted(panel: &mut LayerPanel) {
    let started = Instant::now();
    while panel.poll() {
        assert!(started.elapsed() < WAIT, "gave up waiting for the counts");
        std::thread::sleep(Duration::from_millis(2));
    }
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

// ---------------------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------------------

#[test]
fn toggling_layer_hides_it() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let before = w.canvas();
    let requested = w.requested();
    let generation = w.generation();
    let slot = w.slot(key(1, 0));
    assert!(w.app().styles().visible(slot));

    // The row's checkbox is labelled with the layer.
    w.h.get_by_label("1/0").click();
    w.frames(3);
    assert!(!w.app().styles().visible(slot), "the layer is hidden");
    let after = w.canvas();
    assert_ne!(after, before, "the hidden layer is gone from the canvas");
    assert_eq!(
        after,
        w.still(),
        "the canvas is the still with the layer hidden"
    );
    // A toggle is applied when the tiles are drawn: no query, no new scene, same source.
    assert_eq!(w.requested(), requested, "no new scene is asked for");
    assert_eq!(w.generation(), generation);
    assert!(w.app().settled());

    // And back.
    w.h.get_by_label("1/0").click();
    w.frames(3);
    assert!(w.app().styles().visible(slot));
    assert_eq!(w.canvas(), before);
    assert_eq!(w.requested(), requested);
}

#[test]
fn colour_change_applies() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let before = w.canvas();
    let requested = w.requested();
    let slot = w.slot(key(255, 1));
    let white = [255, 255, 255];
    assert_ne!(w.app().styles().colour(slot), white);

    w.h.state_mut().set_layer_colour(key(255, 1), white);
    w.frames(3);
    assert_eq!(w.app().styles().colour(slot), white);
    // Every other layer keeps its default.
    for s in (0..w.app().styles().len()).filter(|&s| s != slot) {
        assert_eq!(w.app().styles().colour(s), default_colour(s));
    }
    let after = w.canvas();
    assert_ne!(after, before, "the colour reaches the canvas");
    assert_eq!(
        after,
        w.still(),
        "the canvas is the still in the new colour"
    );
    assert_eq!(w.requested(), requested, "no new scene is asked for");
}

#[test]
fn names_and_counts_listed() {
    let dir = scratch();
    let file = named_oasis(dir.path());
    let Some(mut w) = window(file, dir.path().join("named.rctidx")) else {
        return;
    };
    w.settle();
    let app = w.app();
    let Some(DataSource::Indexed { index, .. }) = app.source() else {
        panic!("an indexed source");
    };
    let top = app.shape().unwrap().top;
    let totals = expanded_totals(index, &[top]).unwrap();
    let want = |k: LayerKey| totals[&top].get(&(k.layer, k.datatype, false)).copied();

    let panel = app.layer_panel().unwrap();
    let rows: Vec<_> = panel
        .rows()
        .iter()
        .map(|r| (r.label.clone(), r.name.clone(), r.count.clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("1/0".into(), Some("METAL1".into()), LayerCount::Known(25)),
            ("2/0".into(), Some("METAL2".into()), LayerCount::Known(12)),
            ("3/0".into(), None, LayerCount::Known(1)),
        ]
    );
    for r in panel.rows() {
        assert_eq!(
            r.count,
            LayerCount::Known(want(r.key).unwrap()),
            "{}",
            r.label
        );
    }
    // Names reach the styles too, in slot order.
    let names: Vec<_> = app.styles().iter().map(|s| s.name.clone()).collect();
    assert_eq!(
        names,
        vec![Some("METAL1".into()), Some("METAL2".into()), None]
    );
    // And the window lists them.
    for text in ["1/0", "METAL1", "2/0", "METAL2", "3/0", "25", "12"] {
        assert!(w.h.query_by_label(text).is_some(), "{text} is on screen");
    }
    assert_eq!(LayerCount::Known(1_234_567).text(), "1,234,567");
    assert_eq!(LayerCount::Waiting.text(), "…");
    assert_eq!(LayerCount::Preview.text(), "—");
}

/// The rule: the filter keeps the rows whose `layer/datatype` or name holds the text (case does
/// not matter), and "All", "None" and "Invert" change only the rows the panel shows. With an
/// empty filter that is every layer.
#[test]
fn filter_narrows_list() {
    let dir = scratch();
    let Some(mut w) = boxes_window(dir.path()) else {
        return;
    };
    w.settle();
    let all = w.shown();
    assert_eq!(all.len(), 15);
    let requested = w.requested();

    let field = w.h.get_by_label("Filter");
    field.focus();
    field.type_text("255");
    w.frames(2);
    let narrowed = w.shown();
    let want: Vec<String> = all.iter().filter(|l| l.contains("255")).cloned().collect();
    assert_eq!(narrowed, want);
    assert_eq!(narrowed.len(), 7, "{narrowed:?}");
    assert!(
        w.h.query_by_label("0/0").is_none(),
        "a filtered-out row is not drawn"
    );

    // "None" hides only the rows shown.
    w.h.get_by_label("None").click();
    w.frames(2);
    let rows = w.app().layer_panel().unwrap().rows().to_vec();
    let styles = w.app().styles().clone();
    for (slot, r) in rows.iter().enumerate() {
        assert_eq!(
            styles.visible(slot),
            !r.label.contains("255"),
            "{} after None",
            r.label
        );
    }
    // "Invert" flips only those again.
    w.h.get_by_label("Invert").click();
    w.frames(2);
    assert!((0..15).all(|s| w.app().styles().visible(s)));

    // With the filter cleared, the buttons act on every layer.
    let field = w.h.get_by_label("Filter");
    field.focus();
    w.h.key_press(egui::Key::Backspace);
    w.h.key_press(egui::Key::Backspace);
    w.h.key_press(egui::Key::Backspace);
    w.frames(2);
    assert_eq!(w.shown(), all);
    w.h.get_by_label("1/0").click();
    w.frames(2);
    w.h.get_by_label("Invert").click();
    w.frames(2);
    let one = w.slot(key(1, 0));
    for s in 0..15 {
        assert_eq!(
            w.app().styles().visible(s),
            s == one,
            "slot {s} after Invert"
        );
    }
    w.h.get_by_label("All").click();
    w.frames(2);
    assert!((0..15).all(|s| w.app().styles().visible(s)));
    // A name matches too, and case does not matter.
    let field = w.h.get_by_label("Filter");
    field.focus();
    field.type_text("NO SUCH LAYER");
    w.frames(2);
    assert!(w.shown().is_empty());
    assert_eq!(w.requested(), requested, "the panel asked for no scene");
}

#[test]
fn styles_survive_swap() {
    let dir = scratch();
    let file = strict_hierarchical(dir.path(), 1 << 20);
    let idx = dir.path().join("held.rctidx");
    // The build waits for the lock, so the preview stays until it is let go.
    let lock = IndexLock::acquire(&idx, || {}).unwrap();
    let Some(mut w) = window(file, idx) else {
        return;
    };
    w.until("a preview with layers", |h| {
        let app = h.state();
        matches!(app.source(), Some(DataSource::Preview { .. }))
            && app.layer_panel().is_some_and(|p| p.rows().len() >= 3)
    });
    let preview: Vec<LayerKey> = w
        .app()
        .layer_panel()
        .unwrap()
        .rows()
        .iter()
        .map(|r| r.key)
        .collect();
    // A preview's counts are not known.
    for r in w.app().layer_panel().unwrap().rows() {
        assert_eq!(r.count, LayerCount::Preview, "{}", r.label);
    }
    assert!(w.h.query_all_by_label("—").next().is_some());

    let (hidden, recoloured) = (preview[0], preview[2]);
    let colour = [12, 34, 56];
    w.h.state_mut().set_layer_visible(hidden, false);
    w.h.state_mut().set_layer_colour(recoloured, colour);
    w.frames(2);

    drop(lock);
    w.settle();
    let Some(DataSource::Indexed { index, .. }) = w.app().source() else {
        panic!("an indexed source");
    };
    let layers = index.layers().unwrap();
    let styles = w.app().styles().clone();
    assert_eq!(styles.len(), layers.len());
    for (slot, k) in layers.iter().enumerate() {
        let s = styles.get(slot).unwrap();
        if *k == hidden {
            assert!(!s.visible, "the hidden layer stays hidden");
            assert_eq!(s.colour, default_colour(slot));
        } else if *k == recoloured {
            assert!(s.visible);
            assert_eq!(s.colour, colour, "the chosen colour stays");
        } else {
            // Untouched layers take the render default of their slot in the index.
            assert!(s.visible);
            assert_eq!(s.colour, default_colour(slot), "{k:?}");
        }
    }
    // Counts arrive with the index.
    assert!(
        w.app()
            .layer_panel()
            .unwrap()
            .rows()
            .iter()
            .all(|r| matches!(r.count, LayerCount::Known(n) if n > 0))
    );
    assert_eq!(w.canvas(), w.still());
}

/// No window: the carry rule itself, across a layer list that gains a layer before the others
/// (as an index can list a layer a preview had not decoded yet), so every slot moves.
#[test]
fn styles_carry_by_key_when_the_list_moves() {
    let dir = scratch();
    let first = indexed(dir.path(), "first", &[2, 5], 1);
    let second = indexed(dir.path(), "second", &[1, 2, 5, 7], 2);
    let top = |s: &DataSource| s.top_cells()[0];
    let keys = |s: &DataSource| s.layers();

    let mut panel = LayerPanel::new();
    panel.set_source(&first, &keys(&first), Some(top(&first)));
    assert!(panel.rows().iter().all(|r| r.count == LayerCount::Waiting));
    counted(&mut panel);
    assert!(panel.rows().iter().all(|r| r.count == LayerCount::Known(1)));
    panel.set_visible(key(2, 0), false);
    panel.set_colour(key(5, 0), [9, 8, 7]);
    // The same source and top again (a repeated hand-over) keeps the counts and starts nothing.
    panel.set_source(&first, &keys(&first), Some(top(&first)));
    assert!(!panel.counting());
    assert!(panel.rows().iter().all(|r| r.count == LayerCount::Known(1)));

    panel.set_source(&second, &keys(&second), Some(top(&second)));
    let labels: Vec<_> = panel.rows().iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["1/0", "2/0", "5/0", "7/0"]);
    assert!(
        panel.rows().iter().all(|r| r.count == LayerCount::Waiting),
        "a new source is counted again"
    );
    let s = panel.styles();
    assert_eq!(s.colour(0), default_colour(0));
    assert!(s.visible(0));
    assert!(!s.visible(1), "2/0 stays hidden in its new slot");
    assert_eq!(s.colour(1), default_colour(1));
    assert_eq!(
        s.colour(2),
        [9, 8, 7],
        "5/0 keeps its colour in its new slot"
    );
    assert!(s.visible(2));
    assert_eq!(s.colour(3), default_colour(3));
    // A release stops the count and lets go of the index.
    assert!(panel.release(Duration::from_secs(10)));
    assert!(!panel.counting());
    drop(second);
    counted(&mut panel);
}

/// No GPU: an open colour picker belongs to its layer, not to the row's place in the list. A
/// list that gains a layer before it (the index after a preview) moves the row down; the open
/// popup must still be that layer's, and no other row's button may own it.
#[test]
fn colour_popup_stays_with_its_layer() {
    let dir = scratch();
    let first = indexed(dir.path(), "first", &[2, 5], 1);
    let second = indexed(dir.path(), "second", &[1, 2, 5, 7], 2);
    let mut panel = LayerPanel::new();
    panel.set_source(&first, &first.layers(), Some(first.top_cells()[0]));
    // egui's own picker has a copy button drawn with an emoji the bundled fonts lack; the window
    // draws a box for it, the harness would panic.
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .with_size(egui::vec2(300.0, 400.0))
        .build_ui_state(|ui, panel: &mut LayerPanel| panel.show(ui), panel);
    h.step();
    assert!(!egui::Popup::is_any_open(&h.ctx));
    h.get_by_label("Colour of 5/0").click();
    h.step();
    h.step();
    let popup = h.state().colour_popup_id(key(5, 0)).expect("5/0 is shown");
    assert!(
        egui::Popup::is_id_open(&h.ctx, popup),
        "5/0's picker opened"
    );

    h.state_mut()
        .set_source(&second, &second.layers(), Some(second.top_cells()[0]));
    h.step();
    h.step();
    assert_eq!(
        h.state().colour_popup_id(key(5, 0)),
        Some(popup),
        "5/0's picker keeps its id in its new row"
    );
    assert!(egui::Popup::is_id_open(&h.ctx, popup), "and stays open");
    for other in [key(1, 0), key(2, 0), key(7, 0)] {
        assert_ne!(h.state().colour_popup_id(other), Some(popup), "{other:?}");
    }
    drop(h);
    drop((first, second));
}

/// No GPU: a release (before a reload) forgets every count, not only those under way, so the old
/// file's numbers are not shown while the new one opens.
#[test]
fn release_forgets_the_counts() {
    let dir = scratch();
    let src = indexed(dir.path(), "one", &[2, 5], 1);
    let mut panel = LayerPanel::new();
    panel.set_source(&src, &src.layers(), Some(src.top_cells()[0]));
    counted(&mut panel);
    assert!(panel.rows().iter().all(|r| r.count == LayerCount::Known(1)));
    assert!(panel.release(Duration::from_secs(10)));
    assert!(panel.rows().iter().all(|r| r.count == LayerCount::Preview));
}

/// No GPU: the buttons record only what they change, and the styles are made again only when
/// something changed (the window clones them every frame, so they are shared, not copied).
#[test]
fn panel_changes_only_what_changes() {
    let dir = scratch();
    let src = indexed(dir.path(), "one", &[2, 5], 1);
    let mut panel = LayerPanel::new();
    panel.set_source(&src, &src.layers(), Some(src.top_cells()[0]));
    let mut h = Harness::builder()
        .with_size(egui::vec2(300.0, 400.0))
        .build_ui_state(|ui, panel: &mut LayerPanel| panel.show(ui), panel);
    h.step();
    let before = h.state().shared_styles();
    h.step();
    assert!(
        Arc::ptr_eq(&before, &h.state().shared_styles()),
        "a frame without a change keeps the styles"
    );
    h.get_by_label("All").click();
    h.step();
    assert!(
        h.state().user_styles().is_empty(),
        "All on layers that are all shown changes nothing"
    );
    h.get_by_label("2/0").click();
    h.step();
    assert!(!Arc::ptr_eq(&before, &h.state().shared_styles()));
    assert!(!h.state().styles().visible(0));
    // Invert records both rows; All then records only the one it shows again.
    h.get_by_label("Invert").click();
    h.step();
    assert!(h.state().styles().visible(0) && !h.state().styles().visible(1));
}
