// SPDX-License-Identifier: MIT OR Apache-2.0
//! The viewer window: an open bar, banners, the canvas and the status bar, over one
//! [`Document`] and one [`TileScheduler`].
//!
//! Each frame the window polls the document, hands every new source to the scheduler (and then
//! the view again, as a new source clears it), turns the scheduler's draw list into the frame's
//! tile draws and paints them with the canvas callback. Nothing in a frame waits for a query or
//! for the build: a repaint is asked for while tiles or the build are still moving, and the
//! callback uploads within its per-frame allowance.
//!
//! Over the tiles go the overlay (the outlined placement, the selection and the placements of its
//! cell, the finding chosen in the findings panel, the rulers and the snap mark, through the
//! renderer) and then the text labels and the rulers' lengths, through egui's painter (see
//! [`crate::ui::measure`]). The snap query and the pick of a click ([`crate::ui::inspect`]) run on
//! threads of their own; a frame only reads their answers.
//!
//! Closing or reloading a document lets go of everything that maps its index before the
//! document is told: the scheduler drops its scenes and source, the window drops its source, and
//! a reload waits (up to two seconds) for the last running query to let go of its own, as
//! Windows refuses to rename a new index over a file that is still mapped.
//!
//! A lost GPU makes the canvas a no-op ([`LayoutRenderer::prepare`] does nothing); the status
//! bar and the window title say `GPU lost; reopen the window`, the title because egui itself can
//! no longer draw on a lost device.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use eframe::egui::{self, KeyboardShortcut, Modifiers};
use eframe::egui_wgpu::{self, RenderState};
use rectilis_geom::{Point, Polygon, Rect, Transform};
use rectilis_index::QuerySizing;
use rectilis_index::diff::Which;
use rectilis_index::findings::{DifferencePiece, Flag};
use rectilis_index::locate::{Found, Located, point_span};
use rectilis_index::model::{CellId, LayerKey};
use rectilis_index::pick::{Pick, Target};
use rectilis_index::query::{HiddenCells, LayerFilter, view_passes};
use rectilis_index::style::{
    DEPTH_CUT, FINDING, FIRST_ONLY, GRID, GRID_ALPHA, SECOND_ONLY, SHARED_DIM, SIDE_FILL_ALPHA,
    alpha_byte, grid_lines,
};
use rectilis_index::units;

use crate::budget::ViewerBudget;
use crate::camera::{BoxZoom, Camera};
use crate::difference::{Compared, Difference, DifferenceState, Layout};
use crate::document::{CHECK_EVERY, DocEvent, DocState, Document, explain_error};
use crate::gpu::{
    DEVICE_LOST, ErrorSink, LayoutRenderer, Overlay, OverlayBox, OverlayFill, OverlayLine,
    OverlayOutline, TileDraw, tile_pixels,
};
use crate::scene::{BlockSlot, NAME_INSET_PX, TextKind, name_fits};
use crate::scheduler::{QueryShape, SchedStats, TileScheduler, ViewFilter};
use crate::source::DataSource;
use crate::style::{LayerStyles, UserStyles, default_colour};
use crate::ui::bookmarks::{Bookmarks, BookmarksAction};
use crate::ui::canvas::{CanvasCallback, CanvasReport, CanvasResources, canvas_pixels, tile_draws};
use crate::ui::cells::{
    CellAction, CellsPanel, DepthStep, MAX_LEVELS, MIN_CANVAS, PANEL_WIDTH, levels_text, step_depth,
};
use crate::ui::commands::{Command, GESTURES, Menu};
use crate::ui::findings::{Findings, FindingsAction, FindingsPanel, framing};
use crate::ui::goto::{GoTo, GoToAction};
use crate::ui::inspect::{InspectAction, Inspector, PICK_PX, Selection};
use crate::ui::layers::LayerPanel;
use crate::ui::measure::{
    LABEL_FONT_PT, Label, LabelRef, MAX_LABELS, Measure, MeasureAnswer, MeasureRequest, Measurer,
    Placed, RULER_COLOUR, Ruler, SNAP_COLOUR, SNAP_PX, SnapKind, SnapRequest, SnapStats, Snapped,
    Snapper, answer_segments, answer_text, nearest_dbu, pick_labels, place_labels, text_px,
};
use crate::ui::search::{SearchPanel, find_limits};
use crate::ui::status::{
    StatusLine, budget_notice, document_text, gpu_share_wanted, never_fits_notice, pointer_text,
    scale_text, tile_failure_text, window_notice,
};
use rectilis_index::outputs::same_file;
use rectilis_index::style::{LayerTable, layer_file};
use rectilis_index::view::{
    Against, ContextStep, Depth, Grid, LayerFile, LayerView, Saved, Show, SourceFingerprint, View,
    ViewEntry, ViewHistory, ViewList, portable_path, view_styles,
};

/// What the canvas is cleared to: the core's default, which `rectilis render` uses too.
pub use rectilis_index::style::BACKGROUND;

/// The clear space, in points, a fit leaves on each side of the top cell.
pub const FIT_MARGIN: f64 = 12.0;

/// A zoom box under this many points both ways is a click and does nothing.
pub const ZOOM_BOX_MIN: f32 = 8.0;

/// The colour of the outline of a placement picked from the placement search.
pub const OUTLINE: [u8; 4] = [255, 255, 0, 255];

/// The colour of the outline of what a click selected.
pub const SELECTED: [u8; 4] = [255, 255, 255, 255];

/// The colour of the boxes of the other placements of the selected cell.
pub const PLACEMENTS: [u8; 4] = [255, 0, 255, 255];

/// A selected polygon with more edges than this is outlined by its box.
pub const OUTLINE_EDGES: usize = 4_096;

/// The edges of the difference outlined in a frame; the pieces past them are drawn as their boxes.
/// The same number of rectangles is filled when both layouts are shown at once; the pieces past
/// them are outlined only.
pub const DIFFERENCE_EDGES: usize = 65_536;

/// The sample count of egui's own pass. `main` opens the window without multisampling; only the
/// layout's own target is multisampled.
pub const EGUI_SAMPLES: u32 = 1;

/// How long a reload waits for the last query to let go of the old source. The wait is best
/// effort: queries are cancellable and let go within milliseconds, and the new build renames its
/// index only at the end of a whole build, seconds later.
///
/// The window can stop answering for at most these bounds, all on the UI thread and reached only
/// when work that cannot be cancelled is running: a close takes up to the document's
/// `CLOSE_DEADLINE` (1.5 s); a reload up to this wait three times (the layer counts, the cell
/// and placement searches, then the queries) plus that deadline (about 3 s); leaving the
/// viewer up to the close plus the scheduler's own wait for its workers when it is dropped (2 s),
/// about 3.5 s.
const QUIET_WITHIN: Duration = Duration::from_millis(500);

/// A frame is asked for this often while tiles are on their way.
const TILE_POLL: Duration = Duration::from_millis(16);

/// And this often while the build runs.
const BUILD_POLL: Duration = Duration::from_millis(100);

/// What the canvas drew in a frame, for the benchmark and the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameSummary {
    /// The generation of the source drawn, if any.
    pub generation: Option<u64>,
    /// The source drawn is the index (not a preview).
    pub indexed: bool,
    /// Scenes drawn in their own tile, and stand-in draws (one for each missing tile a stand-in
    /// serves).
    pub exact: usize,
    /// Tiles drawn from a scene of another generation while the new one is built.
    pub stand_ins: usize,
    /// Visible tiles with no exact scene of the current generation.
    pub loading: usize,
    /// Over the scenes drawn: cell outlines, coverage blocks of layers (a density view), neutral
    /// coverage blocks (cells drawn as their boxes), triangles, and polygons that failed.
    pub outlines: usize,
    /// Coverage blocks drawn.
    pub coverage_blocks: usize,
    /// Coverage blocks drawn for cells that were not descended into.
    pub neutral_blocks: usize,
    /// Triangles drawn.
    pub triangles: u64,
    /// Polygons the tessellator could not take.
    pub scene_failed: u64,
    /// Texts left out because they would print over a text drawn.
    pub labels_hidden: usize,
}

/// What the window is opened with.
#[derive(Clone, Debug)]
pub struct ViewerArgs {
    /// The layout to open at once, if any.
    pub file: Option<PathBuf>,
    /// The index file to use for `file` instead of the default place.
    pub index: Option<PathBuf>,
    /// The memory the window and its queries keep within.
    pub budget: ViewerBudget,
    /// Workers of the prepass, the build and the tile queries.
    pub threads: usize,
    /// A `.lyp` layer properties file, applied to every layout the window opens.
    pub lyp: Option<PathBuf>,
    /// A view document (`docs/view.md`) to open in place of `file`.
    pub view: Option<PathBuf>,
    /// A list of views to open in the Bookmarks panel in place of `file`, going to its first.
    pub views: Option<PathBuf>,
    /// A findings file (`rectilis check --findings`) to list in the findings panel.
    pub findings: Option<PathBuf>,
    /// A second layout to compare the first against, its difference drawn over the view.
    pub against: Option<PathBuf>,
}

/// An open layout.
struct Opened {
    path: PathBuf,
    doc: Document,
    /// The source in use. The window's own handle, dropped before a close or a reload.
    source: Option<DataSource>,
    shape: Option<QueryShape>,
    /// The sizing of the queries of `shape`'s top, for the snap queries.
    sizing: Option<QuerySizing>,
    layers: Arc<Vec<LayerKey>>,
    /// The layer panel, which holds the styles of `layers` and the user's changes to them.
    panel: LayerPanel,
    /// The cells panel: the top, the levels shown, the tree and the searches.
    cells: CellsPanel,
    /// The top the user chose, by name, so that it holds across the swap to the index.
    chosen_top: Option<String>,
    /// The levels shown (`u32::MAX` for all).
    depth: u32,
    /// The placement picked from the placement search, outlined.
    outline: Option<Rect>,
    /// Why the cell last asked for as the top cannot be drawn (the view stays as it was).
    top_refused: Option<String>,
    /// The build's failure, shown in a banner.
    failed: Option<String>,
    /// The file changed on disk: a banner offers a reload.
    changed: bool,
    /// Why the source could not be drawn (its query sizing failed, or it has no top cell).
    unusable: Option<String>,
    /// The box the view was last fitted to, while the user has not moved the view.
    fitted: Option<Rect>,
    /// The user has moved the view since the file was opened.
    moved: bool,
    /// What the view document this was opened from was taken of, until an index says whether it
    /// is these bytes.
    view_source: Option<SourceFingerprint>,
    /// What the view document asked for that this file cannot give: other bytes, or a cell it
    /// does not hold. A banner says each.
    view_warnings: Vec<String>,
    /// The placement looked into, the cells hidden and the grid, as a view document names them.
    look: Look,
    /// What `look` leaves out of the tiles, found in the index.
    filter: Arc<ViewFilter>,
}

/// The banner while a view that looks into a placement or hides cells is drawn from the preview.
pub const LOOK_WAITS: &str = "The cell looked into and the hidden cells are drawn once the index \
                              is ready; until then the whole top is drawn, nothing dimmed.";

/// What a view adds to the top and the box: the placements looked into from the top down, the
/// cells hidden and the grid (`rectilis_index::view`, version 2).
#[derive(Clone, Debug, Default, PartialEq)]
struct Look {
    context: Vec<ContextStep>,
    hidden_cells: Vec<String>,
    grid: Option<Grid>,
}

impl Opened {
    /// The shapes the tiles are drawn by, in order: the top's shape, or with a placement looked
    /// into, its two passes, the rest dimmed first.
    fn shapes(&self) -> Vec<QueryShape> {
        let Some(base) = self.shape else {
            return Vec::new();
        };
        if self.filter.id == 0 {
            return vec![base];
        }
        view_passes(&self.filter.path)
            .into_iter()
            .map(|pass| QueryShape {
                filter: self.filter.id,
                pass: pass.side.map(|_| pass),
                ..base
            })
            .collect()
    }
}

/// The viewer.
pub struct ViewerApp {
    args: ViewerArgs,
    device: wgpu::Device,
    sink: ErrorSink,
    report: Arc<Mutex<CanvasReport>>,
    scheduler: TileScheduler,
    open: Option<Opened>,
    camera: Camera,
    /// A fit to do once the canvas has a size.
    pending_fit: Option<Rect>,
    /// The view last handed to the scheduler.
    last_view: Option<(Camera, Vec<QueryShape>)>,
    /// The places left, for back and forward.
    history: ViewHistory,
    /// Numbers each [`ViewFilter`] made, so a tile drawn with one is never taken for another's.
    filters_made: u64,
    canvas: Option<[u32; 4]>,
    pointer: Option<Point>,
    loading: usize,
    path_field: String,
    open_error: Option<String>,
    title: String,
    lost_told: bool,
    /// The user's choice to show or hide the cells panel; `None` shows it while the window is
    /// wide enough (see [`MIN_CANVAS`]).
    cells_shown: Option<bool>,
    /// The window was wide enough for the cells panel last frame.
    cells_fit: bool,
    /// The cells panel's width when it was last shown, in points.
    cells_width: f32,
    /// The styles with no file open.
    no_styles: LayerStyles,
    /// The last layer properties file loaded, applied to each layout opened, and the file it was
    /// read from, which a view taken names.
    lyp: Option<(LayerTable, LayerFile)>,
    lyp_field: String,
    /// Why the last layer properties file could not be loaded.
    lyp_error: Option<String>,
    /// The file loaded is the one `--lyp` named: a view shown is drawn from it in place of the
    /// layer file the view names, since it was asked for by name. Loading another file in the
    /// window ends it.
    lyp_pinned: bool,
    /// The help window with the keys and mouse gestures is open.
    help_open: bool,
    /// The file field takes the keyboard next frame (File > Open).
    focus_path: bool,
    /// The rulers.
    measure: Measure,
    /// The snap queries of the ruler.
    snapper: Snapper,
    /// The width or the gap at a point (`W`), and what the last one found.
    measurer: Measurer,
    /// The pick of a click, and what it selected.
    inspect: Inspector,
    /// The findings panel and the file it lists.
    findings: FindingsPanel,
    /// The Go to field in the status bar, and the places it found.
    goto: GoTo,
    /// The look for where the chosen finding's cell is placed: a go-to of its name, run apart from
    /// the status bar's so neither cancels the other.
    finding_place: GoTo,
    /// The finding being placed, by its place in the file, its box in its cell's frame, and
    /// whether the view is to frame it once it is placed.
    finding_wanted: Option<(usize, Rect, bool)>,
    /// A placement of the chosen finding's cell to look for once the layout shown is indexed, and
    /// whether to frame it then: asked for before the index was built, or after the layout shown
    /// changed under a finding already placed.
    finding_later: Option<bool>,
    /// What the pointer snaps to this frame, while the ruler is on and Shift is not held.
    snap: Option<Snapped>,
    /// A snap was asked for this frame.
    snap_asked: bool,
    /// Where the pointer's end was when the primary button went down: a ruler starts there.
    press_end: Option<(Point, Point)>,
    /// The zoom box being drawn.
    zoom_box: Option<ZoomBox>,
    /// The text labels of the last frame.
    labels: Vec<Label>,
    /// The overlay of the last frame.
    overlay: Overlay,
    /// What the last frame drew.
    summary: FrameSummary,
    /// What the last view command did, or why it could not.
    view_notice: Option<String>,
    /// Text for the clipboard, handed to egui on the next frame.
    clipboard: Option<String>,
    /// The box the view was last fitted to, and the camera the fit made. While the camera is
    /// still that one, the box is the view's: a fit is not exactly invertible, so a view saved
    /// and reopened would drift by a margin each time if it were read back off the camera.
    fit_made: Option<(Rect, Camera)>,
    /// The fit margin in physical pixels, at the last frame's scale factor.
    margin_px: f64,
    /// The layout not on screen while two are open: the second, or the first while the second is
    /// shown. Its document is polled every frame, so its index is ready when it is shown.
    other: Option<Opened>,
    /// The second layout is the one on screen.
    showing_second: bool,
    /// How two layouts open are shown: both at once, or one at a time.
    show: Show,
    /// The difference of the two over the window on screen.
    difference: Difference,
    /// The file field opens what is typed as the second layout (File > Compare against).
    path_for_against: bool,
    /// The Bookmarks panel and the list of views it holds.
    bookmarks: Bookmarks,
}

impl ViewerApp {
    /// The window eframe opens: draws with eframe's wgpu device.
    pub fn new(cc: &eframe::CreationContext<'_>, args: ViewerArgs) -> Result<ViewerApp, String> {
        let rs = cc
            .wgpu_render_state
            .as_ref()
            .ok_or("the window has no wgpu renderer")?;
        crate::ui::install_fonts(&cc.egui_ctx);
        Ok(ViewerApp::with_render_state(args, rs))
    }

    /// The window over `render_state`'s device: the layout renderer goes into its callback
    /// resources, with the error sink installed on the device (once: this is the device's only
    /// renderer). Opens `args.file` if there is one.
    pub fn with_render_state(args: ViewerArgs, render_state: &RenderState) -> ViewerApp {
        let sink = ErrorSink::install(&render_state.device);
        let renderer = LayoutRenderer::with_sink(
            &render_state.device,
            args.budget.gpu,
            render_state.target_format,
            EGUI_SAMPLES,
            sink.clone(),
        );
        let report = Arc::new(Mutex::new(CanvasReport::default()));
        render_state
            .renderer
            .write()
            .callback_resources
            .insert(CanvasResources {
                renderer,
                report: report.clone(),
            });
        let scheduler = TileScheduler::new(args.budget.scenes, args.budget.queries, args.threads);
        // A snap query is charged to the queries share the tiles draw from.
        let mut snapper = Snapper::new();
        snapper.set_reserver(scheduler.reserver());
        let mut app = ViewerApp {
            device: render_state.device.clone(),
            sink,
            report,
            scheduler,
            open: None,
            camera: Camera::new((0, 0), 1.0, [0, 0]),
            pending_fit: None,
            last_view: None,
            history: ViewHistory::default(),
            filters_made: 0,
            canvas: None,
            pointer: None,
            loading: 0,
            path_field: String::new(),
            open_error: None,
            title: String::new(),
            lost_told: false,
            cells_shown: None,
            cells_fit: true,
            cells_width: PANEL_WIDTH,
            no_styles: LayerStyles::new(0),
            lyp: None,
            lyp_field: String::new(),
            lyp_error: None,
            lyp_pinned: false,
            help_open: false,
            focus_path: false,
            measure: Measure::default(),
            snapper,
            measurer: Measurer::default(),
            inspect: Inspector::default(),
            findings: FindingsPanel::default(),
            goto: GoTo::default(),
            finding_place: GoTo::default(),
            finding_wanted: None,
            finding_later: None,
            snap: None,
            snap_asked: false,
            press_end: None,
            zoom_box: None,
            labels: Vec::new(),
            overlay: Overlay::default(),
            summary: FrameSummary::default(),
            view_notice: None,
            clipboard: None,
            fit_made: None,
            margin_px: FIT_MARGIN,
            other: None,
            showing_second: false,
            show: Show::Both,
            difference: Difference::default(),
            path_for_against: false,
            bookmarks: Bookmarks::default(),
            args,
        };
        // `--lyp` is loaded before anything is opened, and wins over the layer file of every view
        // shown from `--view` or `--views`: it is asked for by name.
        if let Some(lyp) = app.args.lyp.clone() {
            app.lyp_field = lyp.display().to_string();
            app.load_lyp(&lyp);
            app.lyp_pinned = app.lyp.is_some();
        }
        if let Some(view) = app.args.view.clone() {
            if let Err(e) = app.open_view(&view) {
                app.view_notice = Some(e);
            }
        } else if let Some(list) = app.args.views.clone() {
            app.open_bookmarks(&list);
        } else if let Some(file) = app.args.file.clone() {
            app.open_file(file);
        }
        if let Some(second) = app.args.against.clone() {
            app.open_against(second);
        }
        if let Some(findings) = app.args.findings.clone() {
            app.open_findings(&findings);
        }
        app
    }

    // -----------------------------------------------------------------------------------
    // Views: a place in the layout written down (`rectilis_index::view`, `docs/view.md`).
    // -----------------------------------------------------------------------------------

    /// Opens the file a view document names and shows what it shows: its cell, depth, layers,
    /// rulers and box. A relative path in the document is read against the document's folder.
    /// Whether the file holds the bytes the view was taken of is known once the index is, and
    /// a banner says so if it does not; the view is shown either way, since a revision of the
    /// same layout is usually what the reader wants to see the place on.
    pub fn open_view(&mut self, path: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let view = View::from_json(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let mut view = view;
        view.path = portable_path(&dir.join(&view.path));
        // `--index` names the index of the file the command line opens, which with `--view` is
        // the one the view names.
        if self.args.view.as_deref() == Some(path) {
            self.args.file = Some(PathBuf::from(&view.path));
        }
        if let Some(a) = view.against.as_mut() {
            a.path = portable_path(&dir.join(&a.path));
        }
        if let Some(f) = view.layer_file.as_mut() {
            f.path = portable_path(&dir.join(&f.path));
        }
        self.show_view(&view)
    }

    /// Shows `view`, whose paths are as a file is opened by: the layouts it names are opened
    /// unless they are the ones open, a second layout open that it does not name is closed, and
    /// then it is shown as [`ViewerApp::apply_view`] shows it. A layout already open is checked
    /// against the bytes the view names at once, as one opened is when its index is ready.
    fn show_view(&mut self, view: &View) -> Result<(), String> {
        let file = PathBuf::from(&view.path);
        let against = view.against.as_ref().map(|a| PathBuf::from(&a.path));
        let first_kept = self
            .first_opened()
            .is_some_and(|o| same_file(&o.path, &file));
        if !first_kept {
            self.open_file(file);
            if let Some(e) = &self.open_error {
                return Err(e.clone());
            }
        } else if self.showing_second {
            self.show_other();
        }
        let second_kept = match (self.other.as_ref(), against.as_deref()) {
            (Some(o), Some(p)) => same_file(&o.path, p),
            (None, None) => true,
            _ => false,
        };
        match (&against, second_kept) {
            (_, true) => {}
            (Some(p), false) => {
                self.open_against(p.clone());
                if let Some(e) = &self.open_error {
                    return Err(e.clone());
                }
            }
            (None, false) => self.close_other(),
        }
        if let Some(a) = &view.against {
            self.show = a.show;
        }
        if let (Some(a), Some(o)) = (&view.against, self.other.as_mut()) {
            o.view_source = Some(a.source);
            o.view_warnings.clear();
            check_against(o);
        }
        // The view's layer file, refused as its layout would be if it holds other bytes now; the
        // view is shown either way, over the defaults, and the field says why. A view that names
        // none leaves the file loaded in place (one the reader loaded is the reader's choice), as
        // `rectilis render --view --lyp` draws it; so does one shown while `--lyp` holds.
        if let Some(f) = &view.layer_file
            && !self.lyp_pinned
        {
            match f.read() {
                Ok(table) => {
                    self.lyp_field = f.path.clone();
                    self.lyp = Some((table, f.clone()));
                    self.lyp_error = None;
                }
                Err(e) => {
                    self.lyp = None;
                    self.lyp_error = Some(e.to_string());
                }
            }
        }
        self.apply_view(view);
        if first_kept && let Some(src) = self.open.as_mut().and_then(|o| o.source.take()) {
            self.take_source(src);
        }
        Ok(())
    }

    /// Shows `view` on the open file: the layers as the file opened shows them, then as the view
    /// changes them, so a view looks the same whatever was on screen before it.
    pub fn apply_view(&mut self, view: &View) {
        let Some(o) = self.open.as_mut() else { return };
        o.panel
            .set_user_styles(view_styles(self.lyp.as_ref().map(|l| &l.0), &view.layers));
        o.chosen_top = view.cell.clone();
        // Past `MAX_LEVELS` is every level, as a depth key makes it.
        o.depth = match view.depth {
            Depth::Levels(n) if n <= MAX_LEVELS => n,
            _ => u32::MAX,
        };
        // The view's box is held through every source: the user has, in effect, moved there.
        o.moved = true;
        o.fitted = None;
        o.view_source = Some(view.source);
        o.view_warnings.clear();
        o.look = Look {
            context: view.context.clone(),
            hidden_cells: view.hidden_cells.clone(),
            grid: view.grid,
        };
        self.measure.set_view_rulers(&view.rulers);
        self.pending_fit = Some(view.window);
        self.refresh_filter();
    }

    /// Finds what the open file's look leaves out in its index, as `rectilis render` does: the
    /// hidden cells by name and the placements looked into below the top. A name or a placement
    /// the file does not hold is said in a banner and left out of the filter. Before the index is
    /// ready nothing is left out.
    fn refresh_filter(&mut self) {
        let Some(o) = self.open.as_mut() else { return };
        let index = match o.source.as_ref() {
            Some(DataSource::Indexed { index, .. }) => Some(index.clone()),
            _ => None,
        };
        let (Some(index), Some(top)) = (index, o.shape.map(|s| s.top)) else {
            o.filter = Arc::new(ViewFilter::default());
            self.last_view = None;
            return;
        };
        let mut warnings = Vec::new();
        let known: Vec<String> = o
            .look
            .hidden_cells
            .iter()
            .filter(|n| {
                let there = index.cell_by_name(n).is_some();
                if !there {
                    warnings.push(format!(
                        "The view hides {n}, which this file does not hold."
                    ));
                }
                there
            })
            .cloned()
            .collect();
        let hidden = HiddenCells::of_names(&index, &known)
            .ok()
            .filter(|h| !h.is_empty());
        let path = match index.context_path(top, &o.look.context) {
            Ok(path) => path,
            Err(e) => {
                warnings.push(format!(
                    "The view looks into a placement this file lacks: {e}."
                ));
                Vec::new()
            }
        };
        for w in warnings {
            if !o.view_warnings.contains(&w) {
                o.view_warnings.push(w);
            }
        }
        o.filter = Arc::new(if hidden.is_none() && path.is_empty() {
            ViewFilter::default()
        } else {
            self.filters_made += 1;
            ViewFilter {
                id: self.filters_made,
                hidden: hidden.map(Arc::new),
                path,
            }
        });
        self.last_view = None;
    }

    /// The view as it is now, as a document: refused until the index is ready, because the
    /// document names the file by the hash the index holds of it. The path is the file's full
    /// path, which is what a colleague on the same shared disk can open; Save view writes the
    /// file name instead, since that document sits beside the layout.
    pub fn current_view(&self) -> Result<View, String> {
        let o = self.open.as_ref().ok_or("no file is open")?;
        let indexed = |o: &Opened| match o.source.as_ref() {
            Some(DataSource::Indexed { index, .. }) => Some((
                portable_path(&std::fs::canonicalize(&o.path).unwrap_or_else(|_| o.path.clone())),
                index.clone(),
            )),
            _ => None,
        };
        let not_ready = || "a view can be taken once the index is ready".to_string();
        // The document's file is the first layout and its `against` the second, whichever is on
        // screen: the view is of the comparison, not of the side shown.
        let (path, index) = indexed(self.first_opened().unwrap_or(o)).ok_or_else(not_ready)?;
        let against = match self.second_opened() {
            Some(second) => {
                let (path, index) = indexed(second).ok_or_else(not_ready)?;
                Some(Against {
                    path,
                    source: index.source_fingerprint(),
                    show: self.show,
                })
            }
            None => None,
        };
        let window = match (self.pending_fit, self.fit_made) {
            (Some(w), _) => w,
            (None, Some((w, cam))) if cam == self.camera => w,
            _ => self.camera.framed(self.margin_px),
        };
        let mut view = View::of_index(&index, &path, window);
        view.against = against;
        // The top shown, by name, not only the one the user picked: with several tops the viewer
        // shows the largest, and a reader that is not told which would have to guess.
        view.cell = o.shape.and_then(|s| o.source.as_ref()?.cell_name(s.top));
        view.depth = if o.depth > MAX_LEVELS {
            Depth::All
        } else {
            Depth::Levels(o.depth)
        };
        // The layers as they differ from what the layer file gives them: the file is named, and
        // what it holds is not written again.
        view.layer_file = self.lyp.as_ref().map(|l| l.1.clone());
        view.layers = self.own_changes(o);
        view.rulers = self.measure.view_rulers();
        view.context = o.look.context.clone();
        view.hidden_cells = o.look.hidden_cells.clone();
        view.grid = o.look.grid;
        Ok(view)
    }

    /// What the panel of `o` changes over what the loaded layer file gives (the defaults, with
    /// none loaded), as a view lists it: the layers shown, hidden or recoloured by hand.
    fn own_changes(&self, o: &Opened) -> Vec<LayerView> {
        let base = view_styles(self.lyp.as_ref().map(|l| &l.0), &[]);
        o.panel
            .user_styles()
            .changes()
            .map(|(key, c)| {
                let from_file = base.get(key);
                LayerView {
                    key,
                    visible: c.visible.filter(|v| from_file.visible != Some(*v)),
                    colour: c.colour.filter(|v| from_file.colour != Some(*v)),
                }
            })
            .filter(|l| l.visible.is_some() || l.colour.is_some())
            .collect()
    }

    /// Where Save view writes: beside the layout, as `<file name>.view.json`; beside the first of
    /// two, whichever is on screen, since the document names the first by its file name.
    pub fn view_path(&self) -> Option<PathBuf> {
        let o = self.first_opened()?;
        let mut name = o.path.file_name()?.to_os_string();
        name.push(".view.json");
        Some(o.path.with_file_name(name))
    }

    /// Writes the view beside the layout. The path it records is the layout's file name, so the
    /// two can be moved or shared as a pair, and the second layout is named relative to it when it
    /// is in the same folder or below it. It is written as [`View::write`] writes a document, and
    /// a path that is one of the layouts open, by a link or another name, is refused.
    pub fn save_view(&mut self) {
        let result = self.current_view().and_then(|mut v| {
            let path = self.view_path().ok_or("no file is open")?;
            let open = [self.first_opened(), self.second_opened()];
            if let Some(o) = open
                .into_iter()
                .flatten()
                .find(|o| same_file(&path, &o.path))
            {
                return Err(format!(
                    "{} is the layout {}, and saving would overwrite it",
                    path.display(),
                    o.path.display()
                ));
            }
            if let (Some(name), Some(dir)) = (Path::new(&v.path).file_name(), path.parent())
                && let Ok(dir) = std::fs::canonicalize(dir)
            {
                v.path = portable_path(&dir.join(name));
            }
            v.write(&path).map(|()| path).map_err(|e| e.to_string())
        });
        self.view_notice = Some(match result {
            Ok(path) => format!("The view is saved to {}.", path.display()),
            Err(e) => format!("The view could not be saved: {e}"),
        });
    }

    /// The last view command's outcome.
    pub fn view_notice(&self) -> Option<&str> {
        self.view_notice.as_deref()
    }

    /// What the view asked of the files open that they cannot give, each said in a banner: the
    /// one on screen, then the other of two. While a file's index is being made its look waits
    /// for it, and that is said too.
    pub fn view_warnings(&self) -> Vec<String> {
        self.open
            .iter()
            .chain(&self.other)
            .flat_map(|o| {
                let waiting = (!o.look.context.is_empty() || !o.look.hidden_cells.is_empty())
                    && !o.source.as_ref().is_some_and(DataSource::is_indexed);
                o.view_warnings
                    .iter()
                    .cloned()
                    .chain(waiting.then(|| LOOK_WAITS.to_string()))
            })
            .collect()
    }

    // -----------------------------------------------------------------------------------
    // Bookmarks: a list of views (`ViewList`), added to, named, walked and saved.
    // -----------------------------------------------------------------------------------

    /// The Bookmarks panel's list and where the reader is in it.
    pub fn bookmarks(&self) -> &Bookmarks {
        &self.bookmarks
    }

    /// Adds the view on screen to the end of the bookmarks, as `Bookmark N`, and makes it the
    /// current one. Refused, and said in the panel, until the index is ready, as Save view is.
    pub fn add_bookmark(&mut self) {
        self.bookmarks.shown = true;
        match self.current_view() {
            Ok(view) => {
                let n = self.bookmarks.entries.len() + 1;
                let entry = ViewEntry::checked(format!("Bookmark {n}"), None, view)
                    .expect("the name is one line");
                self.bookmarks.entries.push(entry);
                self.bookmarks.changed();
                self.bookmarks.choose(n - 1);
                self.bookmarks.notice = None;
            }
            Err(e) => self.bookmarks.notice = Some(format!("No bookmark was added: {e}.")),
        }
    }

    /// Goes to bookmark `i`, as a click on its row does: its layouts are opened unless they are
    /// open, and it is framed as a view document opened is, with a banner when its file holds
    /// other bytes than it was taken of.
    pub fn go_to_bookmark(&mut self, i: usize) {
        let Some(view) = self.bookmarks.entries.get(i).map(|e| e.view.clone()) else {
            return;
        };
        self.bookmarks.choose(i);
        self.view_notice = self.show_view(&view).err();
    }

    /// Goes to the bookmark after the current one, or the one before it; the same one at either
    /// end of the list.
    pub fn step_bookmark(&mut self, forward: bool) {
        if let Some(i) = self.bookmarks.step(forward) {
            self.go_to_bookmark(i);
        }
    }

    /// Names bookmark `i`; a blank name, or one of more than a line, is not taken.
    pub fn rename_bookmark(&mut self, i: usize, name: &str) {
        self.bookmarks.rename(i, name);
    }

    /// Gives bookmark `i` a line of note, or takes it away.
    pub fn set_bookmark_note(&mut self, i: usize, note: Option<&str>) {
        self.bookmarks.set_note(i, note);
    }

    /// Moves bookmark `i` one place up or down the list.
    pub fn move_bookmark(&mut self, i: usize, up: bool) {
        self.bookmarks.move_entry(i, up);
    }

    /// Deletes bookmark `i`.
    pub fn delete_bookmark(&mut self, i: usize) {
        self.bookmarks.delete(i);
    }

    /// Whether the bookmarks held may be dropped: when they are saved, and when the reader was
    /// told once that they are not and asked again (`again` names what to do again).
    fn may_drop_bookmarks(&mut self, again: &str) -> bool {
        if !self.bookmarks.unsaved || std::mem::take(&mut self.bookmarks.drop_asked) {
            return true;
        }
        self.bookmarks.drop_asked = true;
        self.bookmarks.shown = true;
        self.bookmarks.notice = Some(format!(
            "The bookmarks are not saved: Save them, or {again} again to drop them."
        ));
        false
    }

    /// Reads the list of views at `path` into the Bookmarks panel, in place of the one held, and
    /// goes to its first entry. A list that cannot be read leaves the one held; the panel says
    /// why. Bookmarks not saved are kept the first time, and the panel says so.
    pub fn open_bookmarks(&mut self, path: &Path) {
        if !self.may_drop_bookmarks("open a list") {
            return;
        }
        self.bookmarks.shown = true;
        self.bookmarks.field = path.display().to_string();
        match ViewList::read(path) {
            Ok(list) => {
                self.bookmarks.base = Some((path.to_path_buf(), list.clone()));
                self.bookmarks.entries = list.entries;
                self.bookmarks.unsaved = false;
                self.bookmarks.current = None;
                self.bookmarks.notice = None;
                self.step_bookmark(true);
            }
            Err(e) => self.bookmarks.notice = Some(format!("The bookmarks could not be read: {e}")),
        }
    }

    /// Where Save bookmarks writes: the panel's path, else beside the first layout as
    /// `<file name>.views.json`.
    pub fn bookmarks_path(&self) -> Option<PathBuf> {
        let typed = self.bookmarks.field.trim();
        if !typed.is_empty() {
            return Some(PathBuf::from(typed));
        }
        let o = self.first_opened()?;
        let mut name = o.path.file_name()?.to_os_string();
        name.push(".views.json");
        Some(o.path.with_file_name(name))
    }

    /// Writes the bookmarks to `path` as a list of views, each layout named relative to the
    /// list's folder when it is in it ([`ViewList::save`]). Views added to that file since it was
    /// opened or saved here, as `rectilis view --add` adds them, are kept after the bookmarks and
    /// shown. A file that changed in any other way, or a list this window did not read, is not
    /// written: the panel says so, and a second Save writes over it.
    pub fn save_bookmarks(&mut self, path: &Path) {
        self.bookmarks.shown = true;
        self.bookmarks.field = path.display().to_string();
        let base = match &self.bookmarks.base {
            Some((read, list)) if same_file(read, path) => Some(list),
            _ => None,
        };
        let saved = self.bookmarks.list().save(path, base);
        self.bookmarks.notice = Some(match saved {
            Ok(Saved::Written {
                now,
                added_elsewhere,
            }) => {
                self.bookmarks.entries.clone_from(&now.entries);
                self.bookmarks.base = Some((path.to_path_buf(), now));
                self.bookmarks.unsaved = false;
                self.bookmarks.drop_asked = false;
                match added_elsewhere {
                    0 => format!("The bookmarks are saved to {}.", path.display()),
                    n => format!(
                        "The bookmarks are saved to {}, with the {n} {} added to it elsewhere \
                         since it was opened kept at the end.",
                        path.display(),
                        if n == 1 { "view" } else { "views" }
                    ),
                }
            }
            Ok(Saved::Changed(there)) => {
                let n = there.entries.len();
                self.bookmarks.base = Some((path.to_path_buf(), there));
                format!(
                    "The bookmarks are not saved: {} holds a list of {n} {} that is not the one \
                     opened here. Save again to replace it with these bookmarks, or Open it to \
                     see it.",
                    path.display(),
                    if n == 1 { "view" } else { "views" }
                )
            }
            Err(e) => format!("The bookmarks could not be saved: {e}"),
        });
    }

    fn bookmarks_action(&mut self, action: BookmarksAction) {
        match action {
            BookmarksAction::Add => self.add_bookmark(),
            BookmarksAction::Go(i) => self.go_to_bookmark(i),
            BookmarksAction::Step(forward) => self.step_bookmark(forward),
            BookmarksAction::Rename(i, name) => self.rename_bookmark(i, &name),
            BookmarksAction::Note(i, note) => self.set_bookmark_note(i, note.as_deref()),
            BookmarksAction::Move(i, up) => self.move_bookmark(i, up),
            BookmarksAction::Delete(i) => self.delete_bookmark(i),
            BookmarksAction::Open(path) => self.open_bookmarks(&path),
            BookmarksAction::Save(path) => self.save_bookmarks(&path),
            BookmarksAction::Close => self.bookmarks.shown = false,
        }
    }

    // -----------------------------------------------------------------------------------
    // What the window shows, for tests and for the later panels.
    // -----------------------------------------------------------------------------------

    /// Where the view is.
    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// The canvas in physical pixels of the window, `[left, top, width, height]`, as of the last
    /// frame.
    pub fn canvas_pixels(&self) -> Option<[u32; 4]> {
        self.canvas
    }

    /// The open file, if one is open.
    pub fn path(&self) -> Option<&Path> {
        self.open.as_ref().map(|o| o.path.as_path())
    }

    /// What the open document is doing: previewing, building or indexed.
    pub fn document_state(&self) -> Option<&DocState> {
        self.open.as_ref().map(|o| o.doc.state())
    }

    /// The source being drawn.
    pub fn source(&self) -> Option<&DataSource> {
        self.open.as_ref()?.source.as_ref()
    }

    /// What the open layout looks like to a query: how deep, how wide, how many cells.
    pub fn shape(&self) -> Option<QueryShape> {
        self.open.as_ref()?.shape
    }

    /// The styles of the current source's layers, in its layer order.
    pub fn styles(&self) -> &LayerStyles {
        self.open
            .as_ref()
            .map_or(&self.no_styles, |o| o.panel.styles())
    }

    /// The layer panel of the open file.
    pub fn layer_panel(&self) -> Option<&LayerPanel> {
        self.open.as_ref().map(|o| &o.panel)
    }

    /// Shows or hides a layer, as its toggle in the panel does.
    pub fn set_layer_visible(&mut self, key: LayerKey, visible: bool) {
        if let Some(o) = self.open.as_mut() {
            o.panel.set_visible(key, visible);
        }
    }

    /// Gives a layer a colour, as its colour button in the panel does.
    pub fn set_layer_colour(&mut self, key: LayerKey, colour: [u8; 3]) {
        if let Some(o) = self.open.as_mut() {
            o.panel.set_colour(key, colour);
        }
    }

    /// Loads the layer properties file at `path` in place of the one loaded before: the layers
    /// look as it gives them (and so does each layout opened later), with the panel's own changes
    /// kept for the layers it does not name. What only the file before gave goes, so what is on
    /// screen is what a view naming this file draws. A file that cannot be read changes nothing;
    /// [`ViewerApp::lyp_error`] says why.
    pub fn load_lyp(&mut self, path: &Path) {
        let read = || -> Result<(LayerTable, LayerFile), String> {
            let table = layer_file::read_path(path)?;
            let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let file = LayerFile::of(&portable_path(&full)).map_err(|e| e.to_string())?;
            Ok((table, file))
        };
        match read() {
            Ok(loaded) => {
                let kept = self.open.as_ref().map(|o| self.own_changes(o));
                if let (Some(o), Some(kept)) = (self.open.as_mut(), kept) {
                    let mut user = UserStyles::default();
                    for l in &kept {
                        if let Some(v) = l.visible {
                            user.set_visible(l.key, v);
                        }
                        if let Some(c) = l.colour {
                            user.set_colour(l.key, c);
                        }
                    }
                    // The file wins over a change of the layers it names, as loading one always
                    // has.
                    user.apply_table(&loaded.0);
                    o.panel.set_user_styles(user);
                }
                self.lyp = Some(loaded);
                self.lyp_error = None;
                self.lyp_pinned = false;
            }
            Err(e) => self.lyp_error = Some(e),
        }
    }

    /// Why the last layer properties file could not be loaded.
    pub fn lyp_error(&self) -> Option<&str> {
        self.lyp_error.as_deref()
    }

    /// What the tile scheduler has done.
    pub fn scheduler_stats(&self) -> SchedStats {
        self.scheduler.stats()
    }

    /// The tile workers the scheduler asks for now.
    pub fn scheduler_workers(&self) -> usize {
        self.scheduler.workers()
    }

    /// What the last frame drew.
    pub fn frame_summary(&self) -> FrameSummary {
        self.summary
    }

    /// The open file's layers, in the order the panel lists them.
    pub fn layer_keys(&self) -> &[LayerKey] {
        self.open.as_ref().map_or(&[], |o| o.layers.as_slice())
    }

    /// The box of the top cell being drawn, when it is known: of what is left of it when the
    /// view hides cells.
    pub fn top_bbox(&self) -> Option<Rect> {
        let o = self.open.as_ref()?;
        self.cell_extent(o.shape?.top)
    }

    /// The box of a cell as the view draws it: what the hidden cells leave of it
    /// ([`HiddenCells::visible_bbox`]), or its stored box when the view hides nothing that
    /// changes it, hides the cell itself or leaves it nothing to draw (an empty view has nothing
    /// to frame, and the stored box keeps it on the layout), or the index is not ready.
    fn cell_extent(&self, id: CellId) -> Option<Rect> {
        let o = self.open.as_ref()?;
        let src = o.source.as_ref()?;
        if let (DataSource::Indexed { index, .. }, Some(hidden)) = (src, o.filter.hidden.as_ref())
            && let Ok(Some(b)) = hidden.visible_bbox(index, id)
        {
            return Some(b);
        }
        src.cell_bbox(id)
    }

    /// The device's error sink, for drawing a still on the window's device.
    pub fn error_sink(&self) -> &ErrorSink {
        &self.sink
    }

    /// Whether the GPU went away, in which case nothing more is drawn.
    pub fn gpu_lost(&self) -> bool {
        self.sink.is_lost()
    }

    /// Frames the canvas has drawn.
    pub fn frames_drawn(&self) -> u64 {
        self.report().frames
    }

    /// What the canvas did in its last frame.
    pub fn report(&self) -> CanvasReport {
        self.report
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether the view is complete: the scheduler has nothing left to do, every visible tile has
    /// its exact scene, and the last frame drew them all with nothing left to upload.
    pub fn settled(&self) -> bool {
        let f = self.report().last_frame;
        self.source().is_some()
            && self.scheduler.idle()
            && self.loading == 0
            && f.deferred == 0
            && f.not_resident == 0
            && f.no_layers == 0
    }

    /// The status bar's text.
    pub fn status(&self) -> StatusLine {
        let o = self.open.as_ref();
        let src = o.and_then(|o| o.source.as_ref());
        let metres = src.map(DataSource::meters_per_dbu);
        let mut notices = Vec::new();
        if let Some(o) = o {
            notices.extend(o.doc.notice().map(str::to_string));
            if let Some(e) = o.doc.preview_error() {
                notices.push(format!("no preview until the index is built: {e}"));
            }
            notices.extend(o.unusable.clone());
            notices.extend(o.top_refused.clone());
        }
        notices.extend(self.difference_notice());
        if let Some(share) = self.scheduler.memory_short() {
            notices.push(budget_notice(share));
        }
        let report = self.report();
        if report.over_share {
            let share = gpu_share_wanted(report.gpu_bytes, report.scene_gpu_bytes);
            notices.push(window_notice(share));
        }
        if report.failed_scenes > 0 {
            notices.push(never_fits_notice(report.failed_scenes));
        }
        let error = if self.sink.is_lost() {
            Some(DEVICE_LOST.to_string())
        } else {
            self.open_error
                .clone()
                .or_else(|| self.sink.errors().into_iter().next())
                .or_else(|| tile_failure_text(&self.scheduler, &self.args.budget))
        };
        StatusLine {
            file: o
                .and_then(|o| o.path.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
            pointer: self.pointer.zip(metres).map(|(p, m)| pointer_text(p, m)),
            ruler: self.measure.latest().zip(metres).map(|(r, m)| r.text(m)),
            measured: self.measured_text(metres),
            mode: self
                .measure
                .on()
                .then(|| "Ruler on: drag to measure, Shift for no snap, Esc clears".to_string()),
            scale: scale_text(self.camera.scale(), metres),
            levels: o
                .and_then(|o| o.shape)
                .map(|shape| levels_text(shape.depth, self.depth_bottom())),
            document: o.map_or_else(
                || "Drop a GDSII or OASIS file here, or type its path above".to_string(),
                |o| document_text(o.doc.state()),
            ),
            loading: (self.loading > 0).then(|| format!("{} tiles loading", self.loading)),
            error,
            notices,
        }
    }

    // -----------------------------------------------------------------------------------
    // Opening and closing.
    // -----------------------------------------------------------------------------------

    /// Opens `path`, closing the open file first. A path that is not a file is refused, and the
    /// open file stays.
    pub fn open_file(&mut self, path: PathBuf) {
        if !path.is_file() {
            self.open_error = Some(format!("cannot open {}: not a file", path.display()));
            return;
        }
        self.open_error = None;
        self.close();
        // The index named on the command line is for the file named there.
        let index = (self.args.file.as_deref() == Some(path.as_path()))
            .then_some(self.args.index.as_deref())
            .flatten();
        let doc = Document::open(&path, index, &self.args.budget, self.args.threads);
        // Rulers are in the coordinates of the file they were drawn on.
        self.measure.clear();
        self.measurer.clear();
        self.open = Some(self.opened(path, doc));
        self.last_view = None;
    }

    /// An open layout over `doc`, with nothing shown of it yet.
    fn opened(&self, path: PathBuf, doc: Document) -> Opened {
        let mut panel = LayerPanel::new();
        if let Some((table, _)) = &self.lyp {
            panel.apply_table(table);
        }
        // A placement page is charged to the queries share the tiles draw from.
        let mut cells = CellsPanel::new(&self.args.budget);
        cells.search_mut().set_reserver(self.scheduler.reserver());
        Opened {
            path,
            doc,
            source: None,
            shape: None,
            sizing: None,
            layers: Arc::new(Vec::new()),
            panel,
            cells,
            chosen_top: None,
            depth: u32::MAX,
            outline: None,
            top_refused: None,
            failed: None,
            changed: false,
            unusable: None,
            fitted: None,
            moved: false,
            view_source: None,
            view_warnings: Vec::new(),
            look: Look::default(),
            filter: Arc::new(ViewFilter::default()),
        }
    }

    // -----------------------------------------------------------------------------------
    // A second layout: the difference of the two drawn over the view, either one shown.
    // -----------------------------------------------------------------------------------

    /// Opens `path` as the second layout, against the one open, in place of any second layout
    /// before it. Its index is its own, beside it or in the cache. The view stays where it is and
    /// shows the first layout; [`ViewerApp::show_other`] shows the second.
    pub fn open_against(&mut self, path: PathBuf) {
        if self.open.is_none() {
            self.open_error = Some("open a layout before one to compare it against".to_string());
            return;
        }
        if !path.is_file() {
            self.open_error = Some(format!("cannot open {}: not a file", path.display()));
            return;
        }
        self.open_error = None;
        if self.showing_second {
            self.show_other();
        }
        self.close_other();
        let doc = Document::open(&path, None, &self.args.budget, self.args.threads);
        let mut other = self.opened(path, doc);
        if let Some(o) = self.open.as_ref() {
            other.chosen_top = self.shown_top_name().or_else(|| o.chosen_top.clone());
            other.depth = o.depth;
        }
        // It is shown where the first is, never fitted to its own box.
        other.moved = true;
        self.other = Some(other);
    }

    /// Shows the other of the two layouts at the same place, cell and depth: the second when the
    /// first is shown, and back. Nothing happens with one layout open.
    pub fn show_other(&mut self) {
        if self.other.is_none() {
            return;
        }
        let top = self.shown_top_name();
        let depth = self.open.as_ref().map(|o| o.depth);
        self.scheduler.reload();
        self.snapper.release(QUIET_WITHIN);
        self.inspect.release(QUIET_WITHIN);
        self.measurer.release(QUIET_WITHIN);
        self.goto.release(QUIET_WITHIN);
        self.finding_place.release(QUIET_WITHIN);
        self.forget_finding_place();
        self.snap = None;
        self.labels.clear();
        std::mem::swap(&mut self.open, &mut self.other);
        self.showing_second = !self.showing_second;
        // What the user changed of the layers goes across, and the second layout is coloured as
        // the first, layer for layer, so the toggle moves only what changed.
        let (user, palette) = match self.other.as_ref() {
            Some(hidden) => (
                Some(hidden.panel.user_styles().clone()),
                if self.showing_second {
                    hidden.layers.to_vec()
                } else {
                    Vec::new()
                },
            ),
            None => (None, Vec::new()),
        };
        let Some(o) = self.open.as_mut() else { return };
        if let Some(user) = user {
            o.panel.set_user_styles(user);
        }
        o.panel.set_palette(palette);
        o.moved = true;
        o.fitted = None;
        o.shape = None;
        if top.is_some() {
            o.chosen_top = top;
        }
        if let Some(d) = depth {
            o.depth = d;
        }
        self.last_view = None;
        if let Some(src) = o.source.take() {
            self.take_source(src);
        }
    }

    /// Whether the second layout is the one on screen.
    pub fn showing_second(&self) -> bool {
        self.showing_second
    }

    /// How two layouts open are shown.
    pub fn showing(&self) -> Show {
        self.show
    }

    /// The second layout's path, while one is open.
    pub fn against_path(&self) -> Option<&Path> {
        self.second_opened().map(|o| o.path.as_path())
    }

    /// The comparison of the window on screen.
    pub fn difference(&self) -> &Difference {
        &self.difference
    }

    /// What the status bar says of the comparison, while a second layout is open.
    pub fn difference_notice(&self) -> Option<String> {
        let (a, b) = (self.first_opened()?, self.second_opened()?);
        let (first, second) = self.pair_names()?;
        let pair = match self.show {
            Show::Both => format!("{first} against {second}, both shown (D shows one at a time)"),
            Show::One => {
                let shown = if self.showing_second { &second } else { &first };
                format!("{first} against {second}, {shown} shown (B shows the other)")
            }
        };
        if let Some((o, why)) = [(a, &first), (b, &second)]
            .into_iter()
            .find_map(|(o, name)| o.failed.as_ref().map(|why| (name, why)))
        {
            return Some(format!("{pair}: {o} could not be indexed: {why}"));
        }
        Some(match self.difference.state() {
            DifferenceState::Idle => {
                format!("{pair}: the difference is drawn once both are indexed")
            }
            DifferenceState::Comparing(_) => format!("{pair}: comparing the window…"),
            DifferenceState::Done(c) => {
                let mut whole = if c.complete {
                    String::new()
                } else {
                    format!(
                        "; not complete: {} layers refused, {} cells rounded",
                        c.refused, c.rounded
                    )
                };
                // What `rectilis render` draws and the screen does not, said where it is seen.
                let pieces = self.shown_pieces(c);
                let rects: usize = pieces.iter().map(|p| p.region.rects().len()).sum();
                let edges: usize = pieces
                    .iter()
                    .flat_map(|p| &p.finding.piece)
                    .map(|ring| ring.points.len())
                    .sum();
                if self.show == Show::Both && rects > DIFFERENCE_EDGES {
                    whole.push_str(&format!(
                        "; past {DIFFERENCE_EDGES} rectangles the pieces are not filled"
                    ));
                }
                if edges > DIFFERENCE_EDGES {
                    whole.push_str(&format!(
                        "; past {DIFFERENCE_EDGES} edges the pieces are drawn as their boxes"
                    ));
                }
                match self.show {
                    Show::Both => {
                        let only = |side| pieces.iter().filter(|p| p.side == side).count();
                        format!(
                            "{pair}: {} pieces only in {first} (orange), {} only in {second} \
                             (blue){whole}",
                            only(Which::First),
                            only(Which::Second)
                        )
                    }
                    Show::One => format!(
                        "{pair}: {} pieces differ in the window{whole}",
                        pieces.len()
                    ),
                }
            }
            DifferenceState::TooLarge { bound, .. } => format!(
                "{pair}: the window holds more than {} MiB of geometry, the comparison's share \
                 of the memory budget, so nothing is drawn; zoom in to see what differs",
                bound >> 20
            ),
            DifferenceState::Failed(e) => format!("{pair}: the window cannot be compared: {e}"),
        })
    }

    /// The names of the two layouts open, as the status bar and the legend give them: the file
    /// name, and its folder too when the two have the same file name, as two revisions often do.
    fn pair_names(&self) -> Option<(String, String)> {
        let (a, b) = (self.first_opened()?, self.second_opened()?);
        let same = a.path.file_name() == b.path.file_name();
        let name = |o: &Opened| {
            let mut parts: Vec<String> = o
                .path
                .components()
                .rev()
                .take(if same { 2 } else { 1 })
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            parts.reverse();
            parts.join("/")
        };
        Some((name(a), name(b)))
    }

    /// What each colour of the difference means while both layouts are shown at once: a swatch
    /// and the layout that alone covers what is drawn in it, for the top of the layers panel.
    pub fn difference_legend(&self) -> Option<[([u8; 3], String); 2]> {
        if self.show != Show::Both {
            return None;
        }
        let (first, second) = self.pair_names()?;
        Some([
            (FIRST_ONLY, format!("only in {first}")),
            (SECOND_ONLY, format!("only in {second}")),
        ])
    }

    /// The first layout, wherever it is.
    fn first_opened(&self) -> Option<&Opened> {
        if self.showing_second {
            self.other.as_ref()
        } else {
            self.open.as_ref()
        }
    }

    /// The second layout, wherever it is.
    fn second_opened(&self) -> Option<&Opened> {
        if self.showing_second {
            self.open.as_ref()
        } else {
            self.other.as_ref()
        }
    }

    /// The name of the top on screen.
    fn shown_top_name(&self) -> Option<String> {
        let o = self.open.as_ref()?;
        o.source.as_ref()?.cell_name(o.shape?.top)
    }

    /// Closes the layout not on screen, letting go of its comparison first.
    fn close_other(&mut self) {
        self.difference.release(QUIET_WITHIN);
        if let Some(mut o) = self.other.take() {
            o.source = None;
            o.doc.close();
        }
    }

    /// Takes what the layout not on screen has sent: its sources, its failure, a change on disk.
    fn poll_other(&mut self) {
        let Some(o) = self.other.as_mut() else { return };
        for event in o.doc.poll() {
            match event {
                DocEvent::Source(src) => {
                    o.source = Some(src);
                    check_against(o);
                }
                DocEvent::Failed(message) => o.failed = Some(message),
                DocEvent::ChangedOnDisk => o.changed = true,
                DocEvent::Status(_) => {}
            }
        }
    }

    /// The two layouts as the comparison takes them, once both are indexed and one is drawn: the
    /// cell on screen in each, by name. `Err` names the file that has no such cell, since its top
    /// in its place would be another cell's difference drawn as this one's.
    fn layouts(&self) -> Option<Result<(Layout, Layout), String>> {
        let shown = self.open.as_ref()?;
        shown.shape?;
        let name = self.shown_top_name()?;
        let side = |o: &Opened| -> Option<Result<Layout, String>> {
            let Some(DataSource::Indexed {
                index, generation, ..
            }) = o.source.as_ref()
            else {
                return None;
            };
            Some(match index.cell_by_name(&name) {
                Some(top) => Ok(Layout {
                    index: index.clone(),
                    top,
                    generation: *generation,
                }),
                None => Err(format!(
                    "{} has no cell {name}, the cell on screen",
                    o.path.display()
                )),
            })
        };
        let first = side(self.first_opened()?)?;
        let second = side(self.second_opened()?)?;
        Some(first.and_then(|f| second.map(|s| (f, s))))
    }

    /// Asks for the difference over the window just drawn, and takes the answer when it comes.
    fn update_difference(&mut self) {
        self.difference.poll();
        let (first, second) = match self.layouts() {
            Some(Ok(pair)) => pair,
            Some(Err(why)) => {
                self.difference.refuse(why);
                return;
            }
            None => {
                self.difference.clear();
                return;
            }
        };
        if self.camera.size().contains(&0) {
            return;
        }
        // A quarter of the queries share, charged to it while the comparison runs.
        let bound = self.args.budget.queries / 4;
        self.difference.ask(
            &first,
            &second,
            self.camera.visible(),
            bound,
            Some(self.scheduler.reserver()),
        );
    }

    /// Closes the open file: the scheduler and the window let go of its sources, then the
    /// document cancels its threads (and lets go of any that do not stop within its deadline).
    pub fn close(&mut self) {
        self.close_other();
        self.showing_second = false;
        if let Some(mut o) = self.open.take() {
            self.scheduler.reload();
            self.snapper.release(QUIET_WITHIN);
            self.inspect.release(QUIET_WITHIN);
            self.measurer.release(QUIET_WITHIN);
            self.goto.release(QUIET_WITHIN);
            self.finding_place.release(QUIET_WITHIN);
            o.source = None;
            o.doc.close();
        }
        self.forget_finding_place();
        self.snap = None;
        self.labels.clear();
        self.last_view = None;
        self.pending_fit = None;
        self.loading = 0;
    }

    /// Opens the same file again after it changed on disk.
    fn reload(&mut self) {
        let Some(o) = self.open.as_mut() else { return };
        self.scheduler.reload();
        o.source = None;
        o.panel.release(QUIET_WITHIN);
        o.cells.release(QUIET_WITHIN);
        self.snapper.release(QUIET_WITHIN);
        self.inspect.release(QUIET_WITHIN);
        self.measurer.release(QUIET_WITHIN);
        self.goto.release(QUIET_WITHIN);
        self.finding_place.release(QUIET_WITHIN);
        self.snap = None;
        o.outline = None;
        self.forget_finding_place();
        let Some(o) = self.open.as_mut() else { return };
        // A query that is still running holds its own handle on the old source; the new build
        // cannot rename its index over a mapped file on Windows. If one does not stop in time,
        // the reload goes ahead and that build falls back as the document describes.
        let _ = self.scheduler.wait_quiescent(QUIET_WITHIN);
        o.doc.reload();
        o.failed = None;
        o.changed = false;
        o.unusable = None;
        o.shape = None;
        o.sizing = None;
        o.fitted = None;
        self.last_view = None;
    }

    // -----------------------------------------------------------------------------------
    // The frame.
    // -----------------------------------------------------------------------------------

    /// Shows the window in `ui` for one frame.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // Cmd (Ctrl) `=` and `-` zoom the layout, not egui's interface (ADR 0003).
        if ctx.options(|o| o.zoom_with_keyboard) {
            ctx.options_mut(|o| o.zoom_with_keyboard = false);
        }
        // Runs the device-lost callback if the device has gone, whether or not the canvas is
        // drawn this frame (a window that cannot present may not get as far as the callback).
        let _ = self.device.poll(wgpu::PollType::Poll);
        if ctx.input(|i| i.viewport().close_requested())
            && !self.may_drop_bookmarks("close the window")
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.take_dropped(&ctx);
        self.poll_document();
        self.poll_other();
        // Taken before the frame is drawn, so the frame shows the answer that came.
        self.difference.poll();
        if let Some(text) = self.clipboard.take() {
            ctx.copy_text(text);
        }

        egui::Panel::top("open").show(ui, |ui| self.open_bar(ui));
        self.help_window(&ctx);
        self.banners(ui);
        let line = self.status();
        let mut go = None;
        egui::Panel::bottom("status").show(ui, |ui| {
            go = self.goto.show(ui);
            line.show(ui);
        });
        match go {
            Some(GoToAction::Go(typed)) => self.go_to(&typed),
            Some(GoToAction::Choose(i)) => self.go_to_place(i),
            None => {}
        }
        if let Some(place) = self.goto.poll() {
            self.frame_place(&place);
        }
        if let Some(answer) = self.finding_place.poll_answer() {
            self.finding_placed(answer);
        }
        if let Some(frame) = self.finding_later
            && self.finding_place_ready().is_some()
        {
            self.finding_later = None;
            self.place_chosen_finding(frame);
        }
        if self.findings.shown {
            let metres = self.source().map(DataSource::meters_per_dbu);
            let mut asked = None;
            FindingsPanel::frame().show(ui, |ui| asked = self.findings.show(ui, metres));
            if let Some(a) = asked {
                self.findings_action(a);
            }
        }
        if self.bookmarks.shown {
            let open = self.first_opened().map(|o| o.path.clone());
            let mut asked = None;
            Bookmarks::frame().show(ui, |ui| asked = self.bookmarks.show(ui, open.as_deref()));
            if let Some(a) = asked {
                self.bookmarks_action(a);
            }
        }
        let mut lyp = None;
        let legend = self.difference_legend();
        LayerPanel::frame().show(ui, |ui| {
            if let Some(rows) = &legend {
                ui.heading("Difference");
                for ([r, g, b], text) in rows {
                    ui.horizontal(|ui| {
                        let (swatch, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        ui.painter()
                            .rect_filled(swatch, 2.0, egui::Color32::from_rgb(*r, *g, *b));
                        ui.label(text);
                    });
                }
                ui.separator();
            }
            lyp = LayerPanel::lyp_bar(ui, &mut self.lyp_field, self.lyp_error.as_deref());
            match self.open.as_mut() {
                Some(o) => o.panel.show(ui),
                None => LayerPanel::show_empty(ui),
            }
        });
        if let Some(path) = lyp {
            self.load_lyp(&path);
        }
        let mut actions = Vec::new();
        // The width the panel had when it was last shown: the user may have widened it.
        self.cells_fit = ui.available_width() >= self.cells_width + MIN_CANVAS;
        if self.cells_shown.unwrap_or(self.cells_fit) {
            let shown = CellsPanel::frame().show(ui, |ui| match self.open.as_mut() {
                Some(o) => {
                    actions = o
                        .cells
                        .show_with(ui, o.source.as_ref(), &o.look.hidden_cells)
                }
                None => {
                    ui.heading("Cells");
                    ui.weak("No file open");
                }
            });
            self.cells_width = shown.response.rect.width();
        }
        for action in actions {
            self.apply(action);
        }
        // The outline is of a placement the search still lists; a new search or a cleared one
        // drops it.
        if let Some(o) = self.open.as_mut()
            && o.cells.search().selected().is_none()
        {
            o.outline = None;
        }
        if self.inspect.poll() {
            self.find_selected_placements();
        }
        self.measurer.poll();
        // The placements of the selected cell are outlined whether the cells panel, which polls
        // its search when it is shown, is shown or not.
        if let Some(o) = self.open.as_mut()
            && o.cells.search_mut().poll()
        {
            ctx.request_repaint_after(TILE_POLL);
        }
        match crate::ui::inspect::show(&ctx, &self.inspect, self.source()) {
            Some(InspectAction::Choose(i)) => self.choose_hit(i),
            Some(InspectAction::Clear) => self.inspect.clear(),
            None => {}
        }
        egui::CentralPanel::no_frame().show(ui, |ui| self.canvas(ui));
        self.update_difference();

        self.ask_for_repaint(&ctx);
        self.update_title(&ctx);
    }

    fn take_dropped(&mut self, ctx: &egui::Context) {
        let dropped: Option<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped {
            self.open_file(path);
        }
    }

    fn poll_document(&mut self) {
        let Some(o) = self.open.as_mut() else { return };
        let events = o.doc.poll();
        for event in events {
            match event {
                DocEvent::Source(src) => self.take_source(src),
                DocEvent::Status(_) => {}
                DocEvent::Failed(message) => {
                    if let Some(o) = self.open.as_mut() {
                        o.failed = Some(message);
                    }
                }
                DocEvent::ChangedOnDisk => {
                    if let Some(o) = self.open.as_mut() {
                        o.changed = true;
                    }
                }
            }
        }
    }

    /// A newer source: hand it to the scheduler and point the scheduler at the view again. The
    /// top is the one the user chose, by name, while the source has it; else the largest top.
    fn take_source(&mut self, src: DataSource) {
        let Some(o) = self.open.as_mut() else { return };
        let from_view = src.is_indexed() && o.view_source.is_some();
        if let DataSource::Indexed { index, .. } = &src
            && let Some(expected) = o.view_source.take()
        {
            let found = index.source_fingerprint();
            if found != expected {
                o.view_warnings.push(format!(
                    "The view was taken of other bytes: {} bytes with {}, and this file holds {} \
                     bytes with {}. It is shown where the view says, on this file.",
                    expected.length,
                    expected.hash_text(),
                    found.length,
                    found.hash_text()
                ));
            }
        }
        let layers = src.layers();
        if layers.as_slice() != o.layers.as_slice() {
            o.layers = Arc::new(layers);
        }
        let chosen = o
            .chosen_top
            .as_deref()
            .map(|name| (name, src.cell_by_name(name)));
        if from_view && let Some((name, None)) = chosen {
            o.view_warnings.push(format!(
                "The view shows the cell {name}, which this file does not hold; its largest top \
                 is shown instead."
            ));
        }
        let top = chosen
            .and_then(|(_, id)| id)
            .or_else(|| src.top_cells().first().copied());
        o.source = Some(src);
        self.use_top(top, false);
    }

    /// Draws the current source from `top` at the levels chosen: the scheduler is given the
    /// source with the sizing of that top (a new top is another set of tiles, so the scheduler
    /// starts afresh), and the panels count and list under it. `refit` fits the view to the top
    /// whatever the user did; otherwise only a view the user has not moved follows the top's box.
    fn use_top(&mut self, top: Option<CellId>, refit: bool) {
        // A selection, and the places a go-to found, are in the coordinates of their top.
        self.inspect.clear();
        self.goto.clear();
        let Some(o) = self.open.as_mut() else { return };
        let Some(src) = o.source.clone() else { return };
        o.unusable = None;
        o.shape = None;
        o.sizing = None;
        match top {
            None => {
                o.unusable = Some("the layout has no top cell to show".to_string());
            }
            Some(top) => match src.sizing(top, self.args.budget.total) {
                Ok(sizing) => {
                    self.scheduler.set_source(src.clone(), sizing);
                    o.sizing = Some(sizing);
                    // Texts come with the tiles of the text level and finer only
                    // (`scheduler::tile_shape`), drawn as labels.
                    o.shape = Some(QueryShape {
                        top,
                        depth: o.depth,
                        texts: true,
                        filter: 0,
                        pass: None,
                    });
                    if refit {
                        o.moved = false;
                        o.fitted = None;
                    }
                }
                Err(e) => {
                    let total = self.args.budget.total;
                    o.unusable = Some(explain_error(&e, total, total));
                }
            },
        }
        if o.shape.is_none() {
            // Nothing of this source can be drawn; the scheduler lets go of the one before
            // (a preview holds the skeleton's memory) rather than keep drawing it.
            self.scheduler.reload();
        }
        let top = o.shape.map(|s| s.top);
        // The panel keeps the user's styles by layer and counts under the new source and top.
        o.panel.set_source(&src, o.layers.as_slice(), top);
        o.cells.set_source(&src, top, o.depth);
        // The scheduler forgets the view with a new source or top; it is handed the view again.
        self.last_view = None;
        self.refresh_filter();
        // A view the user has not moved follows the top's box, as the view draws it: what the
        // hidden cells leave of it, so the filter is made first.
        let fit = top.and_then(|top| self.cell_extent(top));
        let Some(o) = self.open.as_mut() else { return };
        if !o.moved
            && let Some(bbox) = fit
            && o.fitted != Some(bbox)
        {
            o.fitted = Some(bbox);
            self.pending_fit = Some(bbox);
        }
    }

    // -----------------------------------------------------------------------------------
    // The top, the levels and the searches: what the cells panel asks for.
    // -----------------------------------------------------------------------------------

    /// The cells panel of the open file.
    pub fn cells_panel(&self) -> Option<&CellsPanel> {
        self.open.as_ref().map(|o| &o.cells)
    }

    /// The search part of the cells panel.
    pub fn search_panel_mut(&mut self) -> Option<&mut SearchPanel> {
        self.open.as_mut().map(|o| o.cells.search_mut())
    }

    /// Makes `cell` the top, as "Show as top" and the top selector do, and fits the view to it.
    pub fn show_as_top(&mut self, cell: CellId) {
        self.apply(CellAction::ShowAsTop(cell));
    }

    /// How many levels lie below the top in use, `None` while that is not known.
    fn depth_bottom(&self) -> Option<u32> {
        let o = self.open.as_ref()?;
        o.source.as_ref()?.depth_below(o.shape?.top)
    }

    /// Shows `depth` levels below the top (more than [`MAX_LEVELS`] is every level), as the
    /// levels control does.
    pub fn set_depth(&mut self, depth: u32) {
        self.apply(CellAction::Depth(depth));
    }

    /// Searches the cell names, as typing in the search field does.
    pub fn search_cells(&mut self, needle: &str) {
        if let Some(s) = self.search_panel_mut() {
            s.search(needle);
        }
    }

    /// Starts a placement search for `target` under the top.
    pub fn find_placements(&mut self, target: CellId) {
        if let Some(s) = self.search_panel_mut() {
            s.find(target);
        }
    }

    /// The next page of the placement search.
    pub fn more_placements(&mut self) {
        if let Some(s) = self.search_panel_mut() {
            s.more();
        }
    }

    /// Fits the view to placement `i` of those found and outlines it, as a click on it does.
    pub fn show_placement(&mut self, i: usize) {
        let Some(s) = self.search_panel_mut() else {
            return;
        };
        let Some(p) = s.placement(i) else { return };
        s.select(i);
        if let Some(b) = p.bbox {
            self.apply(CellAction::FitPlacement(b));
        }
    }

    /// The placement outlined, in the top's coordinates.
    pub fn outline(&self) -> Option<Rect> {
        self.open.as_ref()?.outline
    }

    // -----------------------------------------------------------------------------------
    // Selecting and inspecting.
    // -----------------------------------------------------------------------------------

    /// What the last click selected.
    pub fn selection(&self) -> Option<&Selection> {
        self.inspect.selection()
    }

    /// Why the last click selected nothing it could have, if it did not.
    pub fn inspect_notice(&self) -> Option<&str> {
        self.inspect.notice()
    }

    /// Whether the pick of a click is under way.
    pub fn picking(&self) -> bool {
        self.inspect.picking()
    }

    /// Chooses hit `i` of the selection, as a click on it in the inspect panel does, and finds
    /// the placements of its cell.
    pub fn choose_hit(&mut self, i: usize) {
        self.inspect.choose(i);
        self.find_selected_placements();
    }

    /// Drops the selection, as `Esc` does.
    pub fn clear_selection(&mut self) {
        self.inspect.clear();
    }

    /// Starts the placement search for the selected cell, unless it is the top or already the
    /// search's target: its placements are outlined as they are found.
    fn find_selected_placements(&mut self) {
        let Some(cell) = self.selection().map(Selection::cell) else {
            return;
        };
        let top = self.open.as_ref().and_then(|o| o.shape).map(|s| s.top);
        let searched = self.open.as_ref().and_then(|o| o.cells.search().target());
        if top != Some(cell) && searched != Some(cell) {
            self.find_placements(cell);
        }
    }

    /// A primary click on the canvas, with the ruler off and no zoom box, picks what is under the
    /// pointer; `Esc` drops the selection.
    fn click_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        boxing: bool,
        to_px: &dyn Fn(egui::Pos2) -> [f32; 2],
    ) {
        let (esc, alt) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.modifiers.alt));
        if esc && !boxing && !ctx.egui_wants_keyboard_input() {
            self.inspect.clear();
            self.goto.clear();
        }
        if self.measure.on() || boxing || alt || !response.clicked_by(egui::PointerButton::Primary)
        {
            return;
        }
        let Some(pos) = response.interact_pointer_pos() else {
            return;
        };
        let at = nearest_dbu(&self.camera, to_px(pos));
        let tolerance = (PICK_PX * self.camera.scale()).ceil();
        let layers = self
            .visible_layers()
            .map_or(LayerFilter::All, |v| LayerFilter::Only(v.to_vec()));
        let Some(o) = self.open.as_ref() else { return };
        let (Some(shape), Some(src), Some(sizing)) = (o.shape, o.source.clone(), o.sizing) else {
            return;
        };
        let pick = Pick {
            top: shape.top,
            at,
            tolerance: if tolerance.is_finite() && tolerance > 0.0 {
                tolerance.min(u64::MAX as f64) as u64
            } else {
                0
            },
            depth: shape.depth,
            layers,
        };
        let reserver = self.scheduler.reserver();
        let hidden = o.filter.hidden.clone();
        self.inspect
            .pick(pick, &src, &sizing, Some(reserver), hidden);
    }

    // -----------------------------------------------------------------------------------
    // Findings: what a check reported, listed and walked.
    // -----------------------------------------------------------------------------------

    /// Reads the findings file at `path` into the findings panel and shows it. A file that
    /// cannot be read leaves the list as it was; [`ViewerApp::findings_error`] says why.
    pub fn open_findings(&mut self, path: &Path) {
        self.findings.shown = true;
        self.findings.field = path.display().to_string();
        self.findings.placed = None;
        self.findings.place_notice = None;
        self.finding_wanted = None;
        self.finding_later = None;
        self.finding_place.clear();
        if self.findings.decider.is_empty() {
            // Who is signed in is the likeliest reviewer; the field is there to change it.
            self.findings.decider = std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .unwrap_or_default();
        }
        match Findings::read(path) {
            Ok(list) => {
                self.findings.list = Some(list);
                self.findings.error = None;
            }
            Err(e) => self.findings.error = Some(e),
        }
    }

    /// The findings file listed, if one was read.
    pub fn findings(&self) -> Option<&Findings> {
        self.findings.list.as_ref()
    }

    /// Why the last findings file could not be read.
    pub fn findings_error(&self) -> Option<&str> {
        self.findings.error.as_deref()
    }

    /// Whether the findings panel is shown.
    pub fn findings_shown(&self) -> bool {
        self.findings.shown
    }

    /// Chooses finding `i` (its place in the file), as a click on its row does: the view frames
    /// it with the shapes round it in sight ([`framing`]), and its rings are outlined.
    ///
    /// A finding in a cell other than the top has its coordinates in that cell's frame, so it is
    /// framed where the cell is placed under the top: the placement is looked for as a go-to of
    /// the cell's name looks for it ([`rectilis_index::locate`]), on a thread, and the view moves
    /// when it is found. A cell placed more than once is shown in the first placement found, and
    /// the panel says so; one not placed under the top is not shown, and the panel says that.
    pub fn choose_finding(&mut self, i: usize) {
        let Some(list) = self.findings.list.as_mut() else {
            return;
        };
        if list.choose(i).is_none() {
            return;
        }
        self.place_chosen_finding(true);
    }

    /// Shows the chosen finding: framed in the view when `frame` is set, and for a finding in a
    /// cell, looked for where the cell is placed under the top.
    fn place_chosen_finding(&mut self, frame: bool) {
        self.findings.placed = None;
        self.findings.place_notice = None;
        self.finding_wanted = None;
        self.finding_later = None;
        self.finding_place.clear();
        let Some((i, f)) = self
            .findings
            .list
            .as_ref()
            .and_then(|l| l.chosen().map(|i| (i, &l.all()[i])))
        else {
            return;
        };
        let (bbox, cell) = (f.bbox(), f.cell.clone().filter(|c| !c.is_empty()));
        let Some(bbox) = bbox else {
            return;
        };
        match cell {
            None if frame => self.frame_finding(bbox),
            None => {}
            Some(name) => self.place_finding(i, &name, bbox, frame),
        }
    }

    /// Lets go of where the chosen finding was placed, when the layout shown changes under it: a
    /// placement in one layout says nothing of another, or of the same file changed. It is looked
    /// for again, without moving the view, once the layout shown is indexed.
    fn forget_finding_place(&mut self) {
        self.findings.placed = None;
        self.findings.place_notice = None;
        self.finding_wanted = None;
        self.finding_place.clear();
        let in_cell = self.findings.shown
            && self.findings.list.as_ref().is_some_and(|l| {
                l.chosen()
                    .is_some_and(|i| l.all()[i].cell.as_deref().is_some_and(|c| !c.is_empty()))
            });
        self.finding_later = in_cell.then_some(false);
    }

    /// What a cell's placement is looked for on, once the layout shown is indexed.
    fn finding_place_ready(&self) -> Option<(QueryShape, DataSource, QuerySizing)> {
        self.open
            .as_ref()
            .and_then(|o| Some((o.shape?, o.source.clone()?, o.sizing?)))
            .filter(|(_, src, _)| src.is_indexed())
    }

    /// Frames a finding whose box in the top's coordinates is `bbox`.
    fn frame_finding(&mut self, bbox: Rect) {
        self.pending_fit = Some(framing(bbox, self.top_bbox()));
        if let Some(o) = self.open.as_mut() {
            o.moved = true;
        }
    }

    /// Looks for where cell `name` is placed under the top, to frame finding `i`, whose box in
    /// that cell's coordinates is `bbox`, there once it is found ([`ViewerApp::finding_placed`]).
    fn place_finding(&mut self, i: usize, name: &str, bbox: Rect, frame: bool) {
        let Some((shape, src, sizing)) = self.finding_place_ready() else {
            self.findings.place_notice = Some(format!(
                "This finding is drawn in {name}, and is shown where {name} is placed once the \
                 index is built."
            ));
            self.finding_later = Some(frame);
            return;
        };
        let find = find_limits(&self.args.budget);
        let reserver = self.scheduler.reserver();
        self.finding_place.look_for(
            rectilis_index::locate::Target::Name(name.to_string()),
            name,
            &src,
            shape.top,
            &sizing,
            find,
            Some(reserver),
            None,
        );
        self.finding_wanted = Some((i, bbox, frame));
    }

    /// Frames the finding looked for in the first placement of its cell the answer gives.
    fn finding_placed(&mut self, answer: Result<Located, String>) {
        let Some((i, bbox, frame)) = self.finding_wanted.take() else {
            return;
        };
        let name = self
            .findings()
            .and_then(|l| l.all().get(i))
            .and_then(|f| f.cell.clone())
            .unwrap_or_default();
        let located = match answer {
            Ok(located) => located,
            Err(e) => {
                self.findings.place_notice =
                    Some(format!("Where {name} is placed could not be found: {e}"));
                return;
            }
        };
        let placements: Vec<Transform> = located
            .found
            .iter()
            .filter_map(|f| match f {
                Found::Placement { transform, .. } => Some(*transform),
                _ => None,
            })
            .collect();
        let Some(first) = placements.first().copied() else {
            self.findings.place_notice = Some(if located.truncated {
                format!(
                    "{name} was not found under the top before the search reached its limit, \
                     so this finding is not shown."
                )
            } else {
                format!("{name} is not placed under the top, so this finding is not shown.")
            });
            return;
        };
        let Some(at) = first.apply_rect(&bbox) else {
            self.findings.place_notice = Some(format!(
                "This finding, placed where {name} is, is outside the coordinates the view holds."
            ));
            return;
        };
        if placements.len() > 1 || located.truncated {
            let more = if located.truncated { " or more" } else { "" };
            self.findings.place_notice = Some(format!(
                "{name} is placed {}{more} times under the top; this finding is shown in the \
                 first placement found.",
                placements.len()
            ));
        }
        self.findings.placed = Some((i, first));
        if frame {
            self.frame_finding(at);
        }
    }

    /// Whether the placement of the chosen finding's cell is still being looked for.
    pub fn finding_placing(&self) -> bool {
        self.finding_wanted.is_some() || self.finding_later.is_some()
    }

    /// What the panel says of where the chosen finding is shown, if anything.
    pub fn finding_notice(&self) -> Option<&str> {
        self.findings.place_notice.as_deref()
    }

    /// Narrows the findings listed to one rule, or widens them to every rule.
    pub fn set_findings_rule(&mut self, rule: Option<&str>) {
        if let Some(list) = self.findings.list.as_mut() {
            list.set_rule(rule);
        }
    }

    /// Narrows the findings listed to a branch of the tree - a category and what is under it, or
    /// one rule - or widens them to every finding.
    pub fn set_findings_branch(&mut self, path: Option<&[String]>) {
        if let Some(list) = self.findings.list.as_mut() {
            list.set_branch(path);
        }
    }

    /// Reviews the chosen finding with `flag`, the panel's note and its decider, as the panel's
    /// buttons do. A waived finding is written as a waiver.
    pub fn flag_finding(&mut self, flag: Flag) {
        let note = Some(std::mem::take(&mut self.findings.note));
        let decider = Some(self.findings.decider.clone());
        if let Some(list) = self.findings.list.as_mut()
            && let Some(i) = list.chosen()
        {
            list.flag(i, flag, note, decider);
        }
    }

    /// Sets the decider the panel writes on every flag.
    pub fn set_findings_decider(&mut self, who: &str) {
        self.findings.decider = who.to_string();
    }

    /// Sets the note the next flag is written with.
    pub fn set_findings_note(&mut self, note: &str) {
        self.findings.note = note.to_string();
    }

    fn findings_action(&mut self, action: FindingsAction) {
        match action {
            FindingsAction::Open(path) => self.open_findings(&path),
            FindingsAction::Choose(i) => self.choose_finding(i),
            FindingsAction::Branch(path) => self.set_findings_branch(path.as_deref()),
            FindingsAction::Flag(flag) => self.flag_finding(flag),
            FindingsAction::Step(forward) => self.step_finding(forward),
            FindingsAction::Close => self.findings.shown = false,
        }
    }

    /// Chooses the finding after the chosen one in the list, or the one before it, and scrolls
    /// the list to it. A click leaves the list where it is, since its row is already in sight.
    /// With the panel closed there is nothing to step through.
    fn step_finding(&mut self, forward: bool) {
        if !self.findings.shown {
            return;
        }
        if let Some(i) = self.findings.list.as_ref().and_then(|l| l.step(forward)) {
            self.choose_finding(i);
            self.findings.scroll = true;
        }
    }

    // -----------------------------------------------------------------------------------
    // Go to: a place typed in the status bar.
    // -----------------------------------------------------------------------------------

    /// Goes to `typed`, as Enter in the Go to field does: a point or a box at once, a cell's name
    /// or a text label once the search answers ([`GoTo`]). One place is framed; several are listed
    /// under the field.
    pub fn go_to(&mut self, typed: &str) {
        let Some(o) = self.open.as_ref() else {
            self.goto.field = typed.to_string();
            return;
        };
        let (Some(shape), Some(src), Some(sizing)) = (o.shape, o.source.clone(), o.sizing) else {
            self.goto.field = typed.to_string();
            return;
        };
        let find = find_limits(&self.args.budget);
        let hidden = o.filter.hidden.clone();
        let reserver = self.scheduler.reserver();
        if let Some(place) = self.goto.start(
            typed,
            &src,
            shape.top,
            &sizing,
            find,
            Some(reserver),
            hidden,
        ) {
            self.frame_place(&place);
        }
    }

    /// Goes to place `i` of those the last go-to listed, as a click on its row does.
    pub fn go_to_place(&mut self, i: usize) {
        if let Some(place) = self.goto.place(i).cloned() {
            self.frame_place(&place);
        }
    }

    /// The Go to field, the go-to under way and the places it listed.
    pub fn goto(&self) -> &GoTo {
        &self.goto
    }

    /// Frames `place` as the command line's `view --at` does ([`Found::window`]), with the margin
    /// every fit leaves.
    fn frame_place(&mut self, place: &Found) {
        let span = self
            .source()
            .map_or(10_000, |s| point_span(s.meters_per_dbu()));
        self.pending_fit = Some(place.window(self.top_bbox(), span));
        self.goto.went(place);
        if let Some(o) = self.open.as_mut() {
            o.moved = true;
        }
    }

    // -----------------------------------------------------------------------------------
    // Rulers, snapping and labels.
    // -----------------------------------------------------------------------------------

    /// Whether the ruler is on (`R`): a drag draws a ruler, and the pointer snaps.
    pub fn measuring(&self) -> bool {
        self.measure.on()
    }

    /// What the zoom box being drawn would do if let go now.
    pub fn zoom_box(&self) -> Option<BoxZoom> {
        let b = self.zoom_box.filter(|b| !b.cancelled)?;
        self.camera.box_zoom(b.from, b.to, b.min)
    }

    /// The rulers kept, oldest first.
    pub fn rulers(&self) -> Vec<Ruler> {
        self.measure.rulers()
    }

    /// The ruler being drawn.
    pub fn active_ruler(&self) -> Option<Ruler> {
        self.measure.active()
    }

    /// What the pointer snapped to in the last frame (`None` while no snap is asked for or its
    /// answer has not come).
    pub fn snap_target(&self) -> Option<Snapped> {
        self.snap
    }

    /// Measures the width or the gap at `at` on each layer shown, as `W` does at the pointer:
    /// the core's `measure_with` over the source, on a thread of its own. Never waits.
    pub fn measure_at(&mut self, at: Point) {
        let Some(o) = self.open.as_ref() else { return };
        let (Some(shape), Some(src), Some(sizing)) = (o.shape, o.source.clone(), o.sizing) else {
            self.measurer.clear();
            return;
        };
        let req = MeasureRequest {
            at,
            top: shape.top,
            depth: shape.depth,
            visible: self.visible_layers(),
            hidden: o.filter.hidden.clone(),
        };
        let reserver = self.scheduler.reserver();
        self.measurer.measure(req, &src, &sizing, Some(reserver));
    }

    /// `W`: the width or the gap at the pointer, or at the middle of the canvas when the pointer
    /// is off it.
    fn measure_here(&mut self) {
        let [w, h] = self.camera.size().map(|n| n as f32);
        let at = self
            .pointer
            .unwrap_or_else(|| nearest_dbu(&self.camera, [w / 2.0, h / 2.0]));
        self.measure_at(at);
    }

    /// What the last measure found, once it has come.
    pub fn measured(&self) -> Option<&MeasureAnswer> {
        self.measurer.answer()
    }

    /// Whether a measure is under way.
    pub fn measuring_width(&self) -> bool {
        self.measurer.measuring()
    }

    /// Why the last measure failed, if it did.
    pub fn measure_error(&self) -> Option<&str> {
        self.measurer.error()
    }

    /// The status bar's word on the last measure.
    fn measured_text(&self, metres: Option<f64>) -> Option<String> {
        if self.measurer.measuring() {
            return Some("Measuring…".to_string());
        }
        if let Some(e) = self.measurer.error() {
            return Some(e.to_string());
        }
        let a = self.measurer.answer()?;
        Some(match metres {
            Some(m) => answer_text(a, m),
            None => answer_text(a, f64::NAN),
        })
    }

    /// What the pointer's snap searches cost.
    pub fn snap_stats(&self) -> SnapStats {
        self.snapper.stats()
    }

    /// Holds every snap query up this long, for tests.
    #[doc(hidden)]
    pub fn set_snap_delay(&mut self, delay: Duration) {
        self.snapper.set_delay(delay);
    }

    /// The text labels drawn in the last frame, nearest the centre first.
    pub fn labels(&self) -> &[Label] {
        &self.labels
    }

    /// What was drawn over the layout in the last frame.
    pub fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    /// Centres the view on `centre` at `dbu_per_px`, as if the user had moved it there.
    pub fn look_at(&mut self, centre: Point, dbu_per_px: f64) {
        let size = self.camera.size();
        self.camera = Camera::new(
            (i128::from(centre.x) << 16, i128::from(centre.y) << 16),
            dbu_per_px,
            size,
        );
        self.pending_fit = None;
        if let Some(o) = self.open.as_mut() {
            o.moved = true;
        }
    }

    /// Puts the view at `cam` (its size is the canvas's), as if the user had moved it there.
    pub fn set_camera(&mut self, cam: Camera) {
        let size = self.camera.size();
        self.camera = cam;
        self.camera.set_size(size);
        self.pending_fit = None;
        if let Some(o) = self.open.as_mut() {
            o.moved = true;
        }
    }

    /// Fits the view to the top cell, as `F` does (once the canvas has a size).
    pub fn fit_view(&mut self) {
        self.apply(CellAction::Fit);
    }

    fn apply(&mut self, action: CellAction) {
        let Some(o) = self.open.as_mut() else { return };
        match action {
            CellAction::ShowAsTop(cell) => {
                let Some(src) = o.source.as_ref() else { return };
                // A cell whose queries cannot be sized is refused here, and the view stays.
                let total = self.args.budget.total;
                if let Err(e) = src.sizing(cell, total) {
                    let name = src.cell_name(cell).unwrap_or_default();
                    o.top_refused = Some(format!(
                        "{name} cannot be shown as the top: {}",
                        explain_error(&e, total, total)
                    ));
                    return;
                }
                o.top_refused = None;
                o.chosen_top = src.cell_name(cell);
                o.outline = None;
                // The placements looked into were below the old top.
                o.look.context.clear();
                self.use_top(Some(cell), true);
            }
            CellAction::Depth(depth) => {
                let depth = if depth > MAX_LEVELS { u32::MAX } else { depth };
                o.depth = depth;
                if let Some(shape) = o.shape.as_mut() {
                    shape.depth = depth;
                }
                if let Some(src) = o.source.as_ref() {
                    o.cells.set_source(src, o.shape.map(|s| s.top), depth);
                }
                // The same tiles at another depth: the view is handed over again with the new
                // shape, and the scheduler cancels the queries of the old one.
                self.last_view = None;
            }
            CellAction::Fit => self.pending_fit = self.top_bbox(),
            CellAction::FitPlacement(bbox) => {
                o.outline = Some(bbox);
                o.moved = true;
                self.pending_fit = Some(bbox);
            }
            CellAction::Hide(cell) | CellAction::Unhide(cell) => {
                let Some(name) = o.source.as_ref().and_then(|s| s.cell_name(cell)) else {
                    return;
                };
                if matches!(action, CellAction::Hide(_)) {
                    self.hide_cell(name);
                } else {
                    self.change_look(|l| l.hidden_cells.retain(|n| *n != name));
                }
            }
        }
    }

    /// The menu bar, then the file field and the cells toggle on the same line.
    fn open_bar(&mut self, ui: &mut egui::Ui) {
        let mut run = None;
        egui::MenuBar::new().ui(ui, |ui| {
            for menu in Menu::ALL {
                ui.menu_button(menu.title(), |ui| {
                    for cmd in Command::ALL.into_iter().filter(|c| c.menu() == menu) {
                        if self.menu_item(ui, cmd) {
                            run = Some(cmd);
                            ui.close();
                        }
                    }
                });
            }
            ui.separator();
            // "Path", as the File menu is beside it; the field gives way in a narrow window so
            // the Open and Against buttons and the cells toggle stay on screen.
            let label = ui.label("Path");
            let width = (ui.available_width() - 210.0).clamp(120.0, 420.0);
            let field = ui
                .add(egui::TextEdit::singleline(&mut self.path_field).desired_width(width))
                .labelled_by(label.id);
            if std::mem::take(&mut self.focus_path) {
                field.request_focus();
            }
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let open = ui.button("Open").clicked();
            let against = ui
                .add_enabled(self.open.is_some(), egui::Button::new("Against"))
                .on_hover_text("Open it as the second layout, to compare the first against")
                .clicked();
            if (open || against || entered) && !self.path_field.trim().is_empty() {
                let path = PathBuf::from(self.path_field.trim());
                if against || (entered && self.path_for_against) {
                    self.open_against(path);
                } else {
                    self.open_file(path);
                }
                self.path_for_against = false;
            }
            ui.separator();
            let mut shown = self.cells_shown.unwrap_or(self.cells_fit);
            let toggle = ui
                .toggle_value(&mut shown, "Cells")
                .accessible_name("Show the cells panel");
            if toggle.changed() {
                self.cells_shown = Some(shown);
            }
        });
        if let Some(cmd) = run {
            self.run(cmd);
        }
    }

    /// One menu item, shown selected while what it toggles is on, greyed out when it has
    /// nothing to act on. Whether it was clicked.
    fn menu_item(&self, ui: &mut egui::Ui, cmd: Command) -> bool {
        let open = self.open.is_some();
        let enabled = match cmd {
            Command::Reload
            | Command::Close
            | Command::Fit
            | Command::DepthTop
            | Command::DepthDeeper
            | Command::DepthShallower
            | Command::DepthAll
            | Command::Ruler
            | Command::ClearRulers
            | Command::MeasureHere => open,
            Command::NextFinding | Command::PreviousFinding => {
                self.findings.shown && self.findings().is_some_and(|l| !l.shown().is_empty())
            }
            Command::OpenAgainst => open,
            Command::NextBookmark | Command::PreviousBookmark | Command::SaveBookmarks => {
                !self.bookmarks.entries.is_empty()
            }
            Command::LookInto | Command::HideCell => self.inspect.selection().is_some(),
            Command::LookOut => self
                .open
                .as_ref()
                .is_some_and(|o| !o.look.context.is_empty()),
            Command::ShowCells => !self.hidden_cells().is_empty(),
            Command::Back => self.history.behind() > 0,
            Command::Forward => self.history.ahead() > 0,
            Command::Grid => open,
            Command::AddBookmark => self
                .open
                .as_ref()
                .is_some_and(|o| o.source.as_ref().is_some_and(DataSource::is_indexed)),
            Command::OtherLayout | Command::BothLayouts => self.other.is_some(),
            Command::SaveView | Command::CopyView => self
                .open
                .as_ref()
                .is_some_and(|o| o.source.as_ref().is_some_and(DataSource::is_indexed)),
            _ => true,
        };
        let checked = match cmd {
            Command::CellsPanel => Some(self.cells_shown.unwrap_or(self.cells_fit)),
            Command::Ruler => Some(self.measure.on()),
            Command::Shortcuts => Some(self.help_open),
            Command::OpenFindings => Some(self.findings.shown),
            Command::BookmarksPanel => Some(self.bookmarks.shown),
            Command::OtherLayout => Some(self.showing_second),
            Command::BothLayouts => Some(self.show == Show::Both),
            Command::Grid => Some(self.open.as_ref().is_some_and(|o| o.look.grid.is_some())),
            _ => None,
        };
        let mut button = egui::Button::new(cmd.label());
        if let Some(on) = checked {
            button = button.selected(on);
        }
        if let Some(keys) = cmd.keys_text(ui.ctx()) {
            button = button.shortcut_text(keys);
        }
        ui.add_enabled(enabled, button).clicked()
    }

    /// Runs `cmd`, as its menu item and its key do.
    pub fn run(&mut self, cmd: Command) {
        let [w, h] = self.camera.size().map(|n| n as f32);
        let middle = [w / 2.0, h / 2.0];
        let depth = |app: &ViewerApp, step| {
            app.open
                .as_ref()
                .and_then(|o| o.shape)
                .map(|s| step_depth(s.depth, app.depth_bottom(), step))
        };
        let step = match cmd {
            Command::DepthTop => Some(DepthStep::To(0)),
            Command::DepthDeeper => Some(DepthStep::Deeper),
            Command::DepthShallower => Some(DepthStep::Shallower),
            Command::DepthAll => Some(DepthStep::All),
            _ => None,
        };
        if let Some(d) = step.and_then(|s| depth(self, s)) {
            self.set_depth(d);
            return;
        }
        match cmd {
            Command::Open => self.focus_path = true,
            Command::Reload => self.reload(),
            Command::Close => self.close(),
            Command::SaveView => self.save_view(),
            Command::CopyView => match self.current_view() {
                Ok(v) => {
                    self.clipboard = Some(v.to_json());
                    self.view_notice = Some("The view is on the clipboard.".to_string());
                }
                Err(e) => self.view_notice = Some(e),
            },
            // The canvas fits it next frame, with the margin in its own pixels.
            Command::Fit => self.pending_fit = self.top_bbox(),
            Command::ZoomIn => self.camera.zoom_about(middle, 2.0),
            Command::ZoomOut => self.camera.zoom_about(middle, 0.5),
            Command::CellsPanel => {
                self.cells_shown = Some(!self.cells_shown.unwrap_or(self.cells_fit));
            }
            Command::Ruler => self.measure.toggle(),
            Command::ClearRulers => {
                self.measure.clear();
                self.measurer.clear();
            }
            Command::MeasureHere => self.measure_here(),
            Command::Shortcuts => self.help_open = !self.help_open,
            Command::OpenFindings => {
                self.findings.shown = true;
                self.findings.focus = true;
            }
            Command::NextFinding => self.step_finding(true),
            Command::PreviousFinding => self.step_finding(false),
            Command::GoTo => self.goto.focus = true,
            Command::OpenAgainst => {
                self.focus_path = true;
                self.path_for_against = true;
            }
            Command::OtherLayout => self.show_other(),
            Command::BothLayouts => {
                self.show = match self.show {
                    Show::Both => Show::One,
                    Show::One => Show::Both,
                };
            }
            Command::OpenBookmarks => {
                self.bookmarks.shown = true;
                self.bookmarks.focus = true;
            }
            Command::SaveBookmarks => match self.bookmarks_path() {
                Some(path) => self.save_bookmarks(&path),
                None => {
                    self.bookmarks.notice =
                        Some("Type a path for the bookmarks, or open a layout.".to_string());
                }
            },
            Command::AddBookmark => self.add_bookmark(),
            Command::NextBookmark => self.step_bookmark(true),
            Command::PreviousBookmark => self.step_bookmark(false),
            Command::BookmarksPanel => self.bookmarks.shown = !self.bookmarks.shown,
            Command::LookInto => self.look_into(),
            Command::LookOut => self.look_out(),
            Command::HideCell => self.hide_inspected(),
            Command::ShowCells => self.change_look(|l| l.hidden_cells.clear()),
            Command::Back => self.step_history(false),
            Command::Forward => self.step_history(true),
            Command::Grid => {
                let step = grid_step(self.camera.scale());
                self.change_look(|l| {
                    l.grid = match l.grid {
                        Some(_) => None,
                        None => Some(Grid {
                            step,
                            origin: Point::new(0, 0),
                        }),
                    };
                });
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------------------
    // Moving about the hierarchy: looking into a placement, hiding cells, back and forward.
    // -----------------------------------------------------------------------------------

    /// Keeps the view on screen in the history, before a move somewhere else.
    fn remember(&mut self) {
        if let Ok(v) = self.current_view() {
            self.history.visit(v);
        }
    }

    /// Changes the open file's look, keeping the view before it in the history.
    fn change_look(&mut self, change: impl FnOnce(&mut Look)) {
        if self.open.is_none() {
            return;
        }
        self.remember();
        if let Some(o) = self.open.as_mut() {
            change(&mut o.look);
        }
        self.refresh_filter();
    }

    /// The view before or after this one in the history, shown as a view document is.
    fn step_history(&mut self, forward: bool) {
        let Ok(current) = self.current_view() else {
            return;
        };
        let to = if forward {
            self.history.forward(current)
        } else {
            self.history.back(current)
        };
        if let Some(view) = to {
            self.apply_view(&view);
        }
    }

    /// How many views back and forward there are.
    pub fn history_steps(&self) -> (usize, usize) {
        (self.history.behind(), self.history.ahead())
    }

    /// Looks into what the inspector holds: the placement picked, or the cell holding the shape
    /// picked. The chain of placements from the top down to it is the view's context, and the
    /// view is fitted to that cell's box.
    pub fn look_into(&mut self) {
        let Some(sel) = self.inspect.selection() else {
            self.view_notice = Some("Click a placement to look into it first.".to_string());
            return;
        };
        let path = sel.hit().path.clone();
        let Some(index) = self.index() else { return };
        if path.is_empty() {
            self.view_notice =
                Some("That shape is the top's own; there is nothing to look into.".into());
            return;
        }
        let Ok(context) = ContextStep::of_path(&index, &path) else {
            return;
        };
        let last = &path[path.len() - 1];
        let window = self
            .cell_extent(last.cell)
            .and_then(|b| last.transform.apply_rect(&b));
        self.change_look(|l| l.context = context);
        if let Some(w) = window.filter(|w| w.width() > 0 && w.height() > 0) {
            self.pending_fit = Some(w);
        }
    }

    /// Looks out one level: the last placement of the context is let go, and the view is fitted
    /// to the cell above, or to the top.
    pub fn look_out(&mut self) {
        let Some(o) = self.open.as_ref() else { return };
        if o.look.context.is_empty() {
            return;
        }
        let path = o.filter.path.clone();
        self.change_look(|l| {
            l.context.pop();
        });
        let window = match path.len().checked_sub(2) {
            Some(i) => {
                let step = &path[i];
                self.cell_extent(step.cell)
                    .and_then(|b| step.transform.apply_rect(&b))
            }
            None => self.top_bbox(),
        };
        if let Some(w) = window.filter(|w| w.width() > 0 && w.height() > 0) {
            self.pending_fit = Some(w);
        }
    }

    /// Hides the cell of the shape or placement the inspector holds.
    pub fn hide_inspected(&mut self) {
        let Some(sel) = self.inspect.selection() else {
            self.view_notice = Some("Click a shape or placement to hide its cell.".to_string());
            return;
        };
        let cell = sel.cell();
        let top = sel.top;
        let Some(index) = self.index() else { return };
        if cell == top {
            self.view_notice = Some("The top cell cannot be hidden.".to_string());
            return;
        }
        let Ok(name) = index.cell(cell).map(|c| c.name.to_owned()) else {
            return;
        };
        self.inspect.clear();
        self.hide_cell(name);
    }

    /// Hides the cell named `name`, and everything below it.
    pub fn hide_cell(&mut self, name: String) {
        self.change_look(|l| {
            if !l.hidden_cells.contains(&name) {
                l.hidden_cells.push(name);
                l.hidden_cells.sort();
            }
        });
    }

    /// The cells hidden, by name.
    pub fn hidden_cells(&self) -> &[String] {
        self.open.as_ref().map_or(&[], |o| &o.look.hidden_cells)
    }

    /// The open file's index, once it is ready.
    fn index(&self) -> Option<Arc<rectilis_index::Index>> {
        match self.open.as_ref()?.source.as_ref()? {
            DataSource::Indexed { index, .. } => Some(index.clone()),
            DataSource::Preview { .. } => None,
        }
    }

    /// Whether the help window is open.
    pub fn help_open(&self) -> bool {
        self.help_open
    }

    /// The help window: every command with its key, by menu, then the mouse gestures.
    fn help_window(&mut self, ctx: &egui::Context) {
        let mut open = self.help_open;
        egui::Window::new("Keys and mouse")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                // Scrolls when the window is shorter than the list.
                let room = (ctx.content_rect().height() - 120.0).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(room)
                    .show(ui, |ui| {
                        egui::Grid::new("help-keys")
                            .num_columns(2)
                            .spacing([24.0, 4.0])
                            .show(ui, |ui| {
                                for menu in Menu::ALL {
                                    ui.strong(menu.title());
                                    ui.end_row();
                                    for cmd in Command::ALL.into_iter().filter(|c| c.menu() == menu)
                                    {
                                        ui.label(cmd.label());
                                        ui.monospace(cmd.keys_text(ctx).unwrap_or_default());
                                        ui.end_row();
                                    }
                                }
                                ui.strong("Mouse and other keys");
                                ui.end_row();
                                for (keys, what) in GESTURES {
                                    ui.label(what);
                                    ui.monospace(keys);
                                    ui.end_row();
                                }
                            });
                    });
            });
        self.help_open = open;
    }

    fn banners(&mut self, ui: &mut egui::Ui) {
        let notice = self.view_notice.clone();
        let Some(o) = self.open.as_ref() else {
            if let Some(n) = notice {
                egui::Panel::top("banners").show(ui, |ui| {
                    ui.label(n);
                });
            }
            return;
        };
        let warnings = self.view_warnings();
        if o.failed.is_none() && !o.changed && warnings.is_empty() && notice.is_none() {
            return;
        }
        let failed = o.failed.clone();
        let has_preview = matches!(o.doc.state(), DocState::Failed { preview: true, .. });
        let changed = o.changed;
        let mut reload = false;
        egui::Panel::top("banners").show(ui, |ui| {
            if let Some(n) = &notice {
                ui.label(n);
            }
            for w in &warnings {
                ui.colored_label(ui.visuals().warn_fg_color, w);
            }
            if let Some(message) = &failed {
                let headline = if has_preview {
                    "The index could not be built; the preview stays as it is."
                } else {
                    "The index could not be built, and there is no preview to show."
                };
                ui.colored_label(ui.visuals().error_fg_color, headline);
                ui.label(message);
            }
            if changed {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "The file has changed on disk since it was opened.",
                    );
                    reload = ui.button("Reload").clicked();
                });
            }
        });
        if reload {
            self.reload();
        }
    }

    fn canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, egui::Sense::click_and_drag());
        let ppp = ctx.pixels_per_point();
        let screen = ctx.content_rect().size() * ppp;
        let screen = [screen.x.round() as u32, screen.y.round() as u32];
        let px = canvas_pixels(rect, ppp, screen);
        self.canvas = Some(px);
        // A view that is still the fit it was given is fitted again when the canvas changes size,
        // so a fit made before the panels round it settled goes on showing its box.
        if self.camera.size() != [px[2], px[3]]
            && self.pending_fit.is_none()
            && let Some((bbox, cam)) = self.fit_made
            && cam == self.camera
        {
            self.pending_fit = Some(bbox);
        }
        self.camera.set_size([px[2], px[3]]);
        let to_px = |pos: egui::Pos2| [pos.x * ppp - px[0] as f32, pos.y * ppp - px[1] as f32];

        if px[2] > 0
            && px[3] > 0
            && let Some(bbox) = self.pending_fit.take()
        {
            self.camera.fit(bbox, FIT_MARGIN * f64::from(ppp));
            self.fit_made = Some((bbox, self.camera));
        }
        self.margin_px = FIT_MARGIN * f64::from(ppp);

        let before = self.camera;
        let boxing = self.zoom_box_input(&ctx, &response, ppp, &to_px);
        self.measure_input(&ctx, &response, boxing, &to_px);
        self.handle_input(&ctx, &response, boxing, ppp, &to_px);
        self.click_input(&ctx, &response, boxing, &to_px);
        if self.camera != before
            && let Some(o) = self.open.as_mut()
        {
            o.moved = true;
        }
        if self.measure.on() && response.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        self.pointer = response
            .hover_pos()
            .map(|p| self.camera.screen_to_world(to_px(p)));

        self.draw(ui, rect);
    }

    /// The zoom box: drawn with the secondary button, or the primary with Alt (Option) held. Let
    /// go, it zooms by [`Camera::zoom_box`]; `Esc` drops it. Returns whether the canvas's drag is a
    /// zoom box this frame, so neither the pan nor the ruler takes it.
    fn zoom_box_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        ppp: f32,
        to_px: &dyn Fn(egui::Pos2) -> [f32; 2],
    ) -> bool {
        let keys = !ctx.egui_wants_keyboard_input();
        let (alt, esc, origin, latest) = ctx.input(|i| {
            (
                i.modifiers.alt,
                keys && i.key_pressed(egui::Key::Escape),
                i.pointer.press_origin(),
                i.pointer.latest_pos(),
            )
        });
        if response.drag_started_by(egui::PointerButton::Secondary)
            || (response.drag_started_by(egui::PointerButton::Primary) && alt)
        {
            self.zoom_box = origin.map(|o| ZoomBox {
                from: to_px(o),
                to: to_px(o),
                min: ZOOM_BOX_MIN * ppp,
                cancelled: false,
            });
        }
        let Some(mut b) = self.zoom_box else {
            return false;
        };
        if let Some(p) = latest {
            b.to = to_px(p);
        }
        b.cancelled |= esc;
        if response.drag_stopped() {
            if !b.cancelled {
                self.camera.zoom_box(b.from, b.to, b.min);
            }
            self.zoom_box = None;
        } else if response.dragged() {
            self.zoom_box = Some(b);
        } else {
            self.zoom_box = None;
            return false;
        }
        true
    }

    fn handle_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        boxing: bool,
        ppp: f32,
        to_px: &dyn Fn(egui::Pos2) -> [f32; 2],
    ) {
        // With the ruler on, a drag draws a ruler instead; a zoom box is not a pan either.
        if response.dragged() && !self.measure.on() && !boxing {
            let d = response.drag_delta() * ppp;
            self.camera.pan_px([d.x, d.y]);
        }
        if let Some(at) = response.hover_pos() {
            let line = ctx.options(|o| o.input_options.line_scroll_speed);
            let page = response.rect.height();
            let (wheel, pinch) =
                ctx.input(|i| (wheel_points(&i.events, line, page), i.zoom_delta()));
            let factor = 2f64.powf(f64::from(wheel) / 480.0) * f64::from(pinch);
            if factor.is_finite() && factor > 0.0 && factor != 1.0 {
                self.camera.zoom_about(to_px(at), factor);
            }
        }
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        self.depth_keys(ctx);
        let (open, help) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, egui::Key::O)),
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Text(t) if t == "?")),
            )
        });
        if open {
            self.run(Command::Open);
        }
        let (next, previous, go, other, both) = ctx.input(|i| {
            let plain = !i.modifiers.command && !i.modifiers.alt;
            (
                plain && i.key_pressed(egui::Key::N),
                plain && i.key_pressed(egui::Key::P),
                plain && i.key_pressed(egui::Key::G),
                plain && i.key_pressed(egui::Key::B),
                plain && i.key_pressed(egui::Key::D),
            )
        });
        let (mark, next_mark, previous_mark, width) = ctx.input(|i| {
            let plain = !i.modifiers.command && !i.modifiers.alt;
            (
                plain && i.key_pressed(egui::Key::M),
                plain && i.key_pressed(egui::Key::CloseBracket),
                plain && i.key_pressed(egui::Key::OpenBracket),
                plain && i.key_pressed(egui::Key::W),
            )
        });
        if width {
            self.run(Command::MeasureHere);
        }
        let (into, out, hide, back, forward, grid) = ctx.input(|i| {
            let plain = !i.modifiers.command && !i.modifiers.alt;
            let command = i.modifiers.command && !i.modifiers.alt;
            (
                plain && i.key_pressed(egui::Key::E),
                plain && i.key_pressed(egui::Key::U),
                plain && i.key_pressed(egui::Key::H),
                command && i.key_pressed(egui::Key::OpenBracket),
                command && i.key_pressed(egui::Key::CloseBracket),
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Text(t) if t == "#")),
            )
        });
        for (pressed, cmd) in [
            (into, Command::LookInto),
            (out, Command::LookOut),
            (hide, Command::HideCell),
            (back, Command::Back),
            (forward, Command::Forward),
            (grid, Command::Grid),
        ] {
            if pressed {
                self.run(cmd);
            }
        }
        if mark {
            self.run(Command::AddBookmark);
        }
        if next_mark {
            self.run(Command::NextBookmark);
        }
        if previous_mark {
            self.run(Command::PreviousBookmark);
        }
        if other {
            self.run(Command::OtherLayout);
        }
        if both {
            self.run(Command::BothLayouts);
        }
        if go {
            self.run(Command::GoTo);
        }
        if next {
            self.run(Command::NextFinding);
        }
        if previous {
            self.run(Command::PreviousFinding);
        }
        if help {
            self.run(Command::Shortcuts);
        }
        let [w, h] = self.camera.size().map(|n| n as f32);
        let middle = [w / 2.0, h / 2.0];
        let command = ctx.input(|i| i.modifiers.command);
        let keys = ctx.input(|i| {
            [
                egui::Key::F,
                egui::Key::Home,
                egui::Key::Plus,
                egui::Key::Equals,
                egui::Key::Minus,
                egui::Key::ArrowLeft,
                egui::Key::ArrowRight,
                egui::Key::ArrowUp,
                egui::Key::ArrowDown,
            ]
            .map(|k| i.key_pressed(k))
        });
        let [fit, home, plus, equals, minus, left, right, up, down] = keys;
        if (fit || home)
            && let Some(bbox) = self.top_bbox()
        {
            self.camera.fit(bbox, FIT_MARGIN * f64::from(ppp));
        }
        // Cmd (Ctrl) `=` and `-` zoom; without it they set the depth (`depth_keys`).
        if command && (plus || equals) {
            self.camera.zoom_about(middle, 2.0);
        }
        if command && minus {
            self.camera.zoom_about(middle, 0.5);
        }
        // An arrow moves the view a quarter of the window that way: the content goes the other.
        if left {
            self.camera.pan_px([w / 4.0, 0.0]);
        }
        if right {
            self.camera.pan_px([-w / 4.0, 0.0]);
        }
        if up {
            self.camera.pan_px([0.0, h / 4.0]);
        }
        if down {
            self.camera.pan_px([0.0, -h / 4.0]);
        }
    }

    /// The depth keys, without Cmd (Ctrl): `0`-`9` that many levels, `=` or `+` one more, `-` one
    /// less, `*` every level, by [`step_depth`]. They never move the view.
    fn depth_keys(&mut self, ctx: &egui::Context) {
        const DIGITS: [egui::Key; 10] = [
            egui::Key::Num0,
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
            egui::Key::Num5,
            egui::Key::Num6,
            egui::Key::Num7,
            egui::Key::Num8,
            egui::Key::Num9,
        ];
        let steps: Vec<DepthStep> = ctx.input(|i| {
            if i.modifiers.command || i.modifiers.alt {
                return Vec::new();
            }
            let mut steps = Vec::new();
            for e in &i.events {
                match e {
                    // `*` is Shift and `8` on most keyboards: the text says which was meant.
                    egui::Event::Text(t) if t == "*" => steps.push(DepthStep::All),
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        if let Some(n) = DIGITS.iter().position(|k| k == key) {
                            if !modifiers.shift {
                                steps.push(DepthStep::To(n as u32));
                            }
                        } else if matches!(key, egui::Key::Plus | egui::Key::Equals) {
                            steps.push(DepthStep::Deeper);
                        } else if *key == egui::Key::Minus {
                            steps.push(DepthStep::Shallower);
                        }
                    }
                    _ => {}
                }
            }
            steps
        });
        let Some(shape) = self.open.as_ref().and_then(|o| o.shape) else {
            return;
        };
        let bottom = self.depth_bottom();
        let depth = steps
            .into_iter()
            .fold(shape.depth, |d, step| step_depth(d, bottom, step));
        if depth != shape.depth {
            self.set_depth(depth);
        }
    }

    /// The ruler's keys, the snap and the drag of a ruler. `R` turns the ruler on and off, `Esc`
    /// clears the rulers; while the ruler is on (and Shift is not held) the pointer's dbu is
    /// handed to the snapper, and the end of a ruler is the snap's answer for it once it has
    /// come, else the pointer's dbu. Nothing here waits for the snap.
    fn measure_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        boxing: bool,
        to_px: &dyn Fn(egui::Pos2) -> [f32; 2],
    ) {
        if !ctx.egui_wants_keyboard_input() {
            let (r, esc) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::R),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if r {
                self.measure.toggle();
            }
            // While a zoom box is drawn, `Esc` drops the box and keeps the rulers.
            if esc && !boxing {
                self.measure.clear();
                self.measurer.clear();
            }
        }
        let (shift, latest, pressed, origin) = ctx.input(|i| {
            (
                i.modifiers.shift,
                i.pointer.latest_pos(),
                i.pointer.primary_pressed(),
                i.pointer.press_origin(),
            )
        });
        let held = response.dragged() || response.drag_stopped();
        let pos = latest.filter(|&p| held || response.rect.contains(p));
        let raw = pos.map(|p| nearest_dbu(&self.camera, to_px(p)));
        let request = raw
            .filter(|_| self.measure.on() && !shift)
            .and_then(|p| self.snap_request(p));
        let asked = request.is_some();
        match self
            .open
            .as_ref()
            .and_then(|o| o.source.as_ref().zip(o.sizing))
        {
            Some((src, sizing)) if asked => self.snapper.want(request, Some(src), &sizing),
            _ => self.snapper.cancel(),
        }
        self.snap_asked = asked;
        self.snap = if asked { self.snapper.snapped() } else { None };
        // A point snaps to geometry first, and to the grid where there is none to snap to.
        let grid = self
            .open
            .as_ref()
            .and_then(|o| o.look.grid)
            .filter(|_| self.measure.on() && !shift);
        let end = raw.map(|r| {
            self.snap
                .map_or_else(|| grid.map_or(r, |g| g.snap(r)), |s| s.at)
        });
        if pressed {
            self.press_end = raw.zip(end);
        }
        if boxing {
            return;
        }
        if self.measure.on() && response.drag_started() {
            let from = origin.map(|p| nearest_dbu(&self.camera, to_px(p)));
            let start = match (from, self.press_end) {
                (Some(f), Some((r, e))) if f == r => Some(e),
                (f, _) => f,
            };
            if let Some(start) = start {
                self.measure.start(start);
            }
        }
        if let Some(end) = end {
            if response.dragged() {
                self.measure.update(end);
            }
            if response.drag_stopped() {
                self.measure.finish(end);
            }
        } else if response.drag_stopped() {
            let last = self.measure.active().map(|r| r.to);
            if let Some(to) = last {
                self.measure.finish(to);
            }
        }
    }

    /// The snap query of the view for the pointer at `pointer`: the shown layers within
    /// [`SNAP_PX`] pixels of it.
    fn snap_request(&self, pointer: Point) -> Option<SnapRequest> {
        let o = self.open.as_ref()?;
        let shape = o.shape?;
        let src = o.source.as_ref()?;
        Some(SnapRequest {
            pointer,
            radius: SNAP_PX * self.camera.scale(),
            top: shape.top,
            depth: shape.depth,
            visible: self.visible_layers(),
            hidden: o.filter.hidden.clone(),
            generation: src.generation(),
        })
    }

    /// The pieces of `c` on a layer shown: a hidden layer hides its difference as well, on either
    /// layout. Every layer is compared, so showing one again draws its pieces at once.
    fn shown_pieces<'a>(&self, c: &'a Compared) -> Vec<&'a DifferencePiece> {
        let hidden: Vec<LayerKey> = self.open.as_ref().map_or_else(Vec::new, |o| {
            let styles = o.panel.styles();
            o.layers
                .iter()
                .enumerate()
                .filter(|&(i, _)| !styles.visible(i))
                .map(|(_, k)| *k)
                .collect()
        });
        c.pieces
            .iter()
            .filter(|p| !hidden.contains(&p.key))
            .collect()
    }

    /// The layers shown, `None` when every layer is.
    fn visible_layers(&self) -> Option<Arc<Vec<LayerKey>>> {
        let o = self.open.as_ref()?;
        let styles = o.panel.styles();
        let shown = |i: usize| styles.visible(i);
        (!(0..o.layers.len()).all(shown)).then(|| {
            Arc::new(
                o.layers
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| shown(i))
                    .map(|(_, k)| *k)
                    .collect::<Vec<_>>(),
            )
        })
    }

    /// The overlay of the frame: the outlined placement, the place gone to, the selection and the
    /// placements of its cell, the finding chosen, the rulers, and a mark on what the pointer
    /// snaps to.
    fn frame_overlay(&self) -> Overlay {
        let mut outlines: Vec<OverlayOutline> = Vec::new();
        // The finding chosen, outlined after the difference, as `rectilis render --annotate`
        // draws findings last.
        let mut chosen: Option<OverlayOutline> = None;
        let mut boxes: Vec<OverlayBox> = Vec::new();
        let mut lines: Vec<OverlayLine> = Vec::new();
        // The grid first, under everything else drawn over the layout; the lines are the ones
        // `rectilis render` draws (`grid_lines`).
        if let Some(grid) = self.open.as_ref().and_then(|o| o.look.grid) {
            let seen = self.camera.visible();
            if let Some((xs, ys)) = grid_lines(&grid, seen, 1.0 / self.camera.scale()) {
                let [r, g, b] = GRID;
                let colour = [r, g, b, alpha_byte(GRID_ALPHA)];
                lines.extend(xs.iter().map(|&x| OverlayLine {
                    from: Point::new(x, seen.min.y),
                    to: Point::new(x, seen.max.y),
                    colour,
                }));
                lines.extend(ys.iter().map(|&y| OverlayLine {
                    from: Point::new(seen.min.x, y),
                    to: Point::new(seen.max.x, y),
                    colour,
                }));
            }
        }
        if let Some(sel) = self.selection() {
            let cell = sel.cell();
            if let Some(o) = self.open.as_ref()
                && o.cells.search().target() == Some(cell)
            {
                boxes.extend(o.cells.search().placements().iter().filter_map(|p| {
                    p.bbox.map(|rect| OverlayBox {
                        rect,
                        colour: PLACEMENTS,
                    })
                }));
            }
            let hit = sel.hit();
            match &hit.target {
                Target::Shape { polygon, .. } if polygon.points.len() <= OUTLINE_EDGES => {
                    let pts = &polygon.points;
                    lines.extend((0..pts.len()).map(|i| OverlayLine {
                        from: pts[i],
                        to: pts[(i + 1) % pts.len()],
                        colour: SELECTED,
                    }));
                }
                _ => boxes.push(OverlayBox {
                    rect: hit.bbox,
                    colour: SELECTED,
                }),
            }
        }
        boxes.extend(self.outline().map(|rect| OverlayBox {
            rect,
            colour: OUTLINE,
        }));
        // The place a go-to went to, as a placement picked from the search is; a point or a label
        // as a square a few pixels across.
        boxes.extend(self.goto.gone().map(|b| OverlayBox {
            rect: if b.width() == 0 && b.height() == 0 {
                self.marker(b.min)
            } else {
                b
            },
            colour: OUTLINE,
        }));
        if self.findings.shown
            && let Some(list) = self.findings()
            && let Some(i) = list.chosen()
        {
            let f = &list.all()[i];
            // A finding in a cell is in that cell's frame: outlined where the cell is placed, once
            // the placement is found, and not at all before.
            let placed = match self.findings.placed {
                Some((at, t)) if at == i => Some(t),
                _ => None,
            };
            let in_cell = f.cell.as_deref().is_some_and(|c| !c.is_empty());
            let piece: Option<Vec<Polygon>> = match (in_cell, placed) {
                (false, _) => Some(f.piece.clone()),
                (true, Some(t)) => Some(
                    f.piece
                        .iter()
                        .map(|ring| Polygon {
                            points: ring.points.iter().map(|p| t.apply(*p)).collect(),
                        })
                        .collect(),
                ),
                (true, None) => None,
            };
            let [r, g, b] = FINDING;
            let colour = [r, g, b, 255];
            if let Some(piece) = piece {
                let edges: usize = piece.iter().map(|ring| ring.points.len()).sum();
                if edges <= OUTLINE_EDGES {
                    chosen = Some(OverlayOutline { piece, colour });
                } else if let Some(rect) =
                    Rect::bounding(piece.iter().flat_map(|r| r.points.iter().copied()))
                {
                    boxes.push(OverlayBox { rect, colour });
                }
            }
        }
        // The difference of the two layouts while a second is open. Both at once: the layout
        // dimmed, and each side filled and outlined in its own colour, the first side's pieces
        // before the second's as `rectilis render` draws them. One at a time: outlined as a
        // finding is.
        let mut fills = Vec::new();
        if self.other.is_some()
            && let Some(c) = self.difference.shown()
        {
            let both = self.show == Show::Both;
            let strength = alpha_byte;
            if both {
                let [r, g, b] = BACKGROUND;
                let seen = self.camera.visible();
                let margin = seen.width().max(seen.height()).min(i64::MAX as u64 / 4) as i64;
                fills.push(OverlayFill {
                    rect: Rect {
                        min: Point::new(
                            seen.min.x.saturating_sub(margin),
                            seen.min.y.saturating_sub(margin),
                        ),
                        max: Point::new(
                            seen.max.x.saturating_add(margin),
                            seen.max.y.saturating_add(margin),
                        ),
                    },
                    colour: [r, g, b, strength(SHARED_DIM)],
                });
            }
            let (mut edges, mut rects) = (0, 0);
            for side in [Which::First, Which::Second] {
                let [r, g, b] = match (both, side) {
                    (false, _) => FINDING,
                    (true, Which::First) => FIRST_ONLY,
                    (true, Which::Second) => SECOND_ONLY,
                };
                let colour = [r, g, b, 255];
                for p in self.shown_pieces(c).into_iter().filter(|p| p.side == side) {
                    if both {
                        rects += p.region.rects().len();
                        if rects <= DIFFERENCE_EDGES {
                            fills.extend(p.region.rects().iter().map(|&rect| OverlayFill {
                                rect,
                                colour: [r, g, b, strength(SIDE_FILL_ALPHA)],
                            }));
                        }
                    }
                    let f = &p.finding;
                    let n: usize = f.piece.iter().map(|ring| ring.points.len()).sum();
                    edges += n;
                    if edges <= DIFFERENCE_EDGES {
                        outlines.push(OverlayOutline {
                            piece: f.piece.clone(),
                            colour,
                        });
                    } else if let Some(rect) = f.bbox() {
                        boxes.push(OverlayBox { rect, colour });
                    }
                }
            }
        }
        if let Some(s) = self.snap.filter(|s| s.kind != SnapKind::Dbu) {
            boxes.push(OverlayBox {
                rect: self.marker(s.at),
                colour: SNAP_COLOUR,
            });
        }
        lines.extend(
            self.measure
                .all()
                .map(|r| (r.from, r.to))
                .chain(self.measure.kept_segments())
                .chain(self.measurer.answer().into_iter().flat_map(answer_segments))
                .map(|(from, to)| OverlayLine {
                    from,
                    to,
                    colour: RULER_COLOUR,
                }),
        );
        outlines.extend(chosen);
        Overlay {
            fills,
            outlines,
            lines,
            boxes,
        }
    }

    /// A square six pixels across round `at`, which marks a point.
    fn marker(&self, at: Point) -> Rect {
        let half = (3.0 * self.camera.scale()).round().clamp(1.0, 1e15) as i64;
        Rect {
            min: Point::new(at.x.saturating_sub(half), at.y.saturating_sub(half)),
            max: Point::new(at.x.saturating_add(half), at.y.saturating_add(half)),
        }
    }

    /// The labels of the texts of `tiles`: each text where its tile is drawn (a text on the edge
    /// between two tiles is in both scenes, and is kept by the one whose pixels it falls in),
    /// in its layer's colour, left out when its layer is hidden; a cell's name in the depth cut's
    /// colour, left out unless its box on screen holds it as `ctx`'s fonts lay it out (asked first
    /// of [`name_fits`], which can only say no); of the [`MAX_LABELS`] nearest the centre, those
    /// that print over no text placed before them ([`place_labels`]).
    fn frame_labels(
        &self,
        ctx: &egui::Context,
        tiles: &[TileDraw],
        layer_lists: &HashMap<u64, Option<Arc<Vec<LayerKey>>>>,
        styles: &LayerStyles,
        current: &[LayerKey],
    ) -> Placed {
        let ppp = f64::from(ctx.pixels_per_point());
        let cam = &self.camera;
        let positions: HashMap<LayerKey, usize> = current
            .iter()
            .enumerate()
            .rev()
            .map(|(i, k)| (*k, i))
            .collect();
        let mut cands = Vec::new();
        for t in tiles {
            let s = &t.scene;
            if s.texts.is_empty() {
                continue;
            }
            let Some(Some(layers)) = layer_lists.get(&s.generation) else {
                continue;
            };
            let Some([x0, y0, w, h]) = t.clip.or_else(|| tile_pixels(cam, s.key)) else {
                continue;
            };
            let inside = |v: f64, lo: u32, n: u32| {
                let p = v.floor();
                p >= f64::from(lo) && p < f64::from(lo) + f64::from(n)
            };
            for text in &s.texts {
                let Some([x, y]) = text_px(cam, s.key, text.pos) else {
                    continue;
                };
                let (colour, visible, room) = match text.kind {
                    TextKind::Label { slot } => {
                        let slot = slot as usize;
                        match layers.get(slot).and_then(|k| positions.get(k)) {
                            Some(&i) => (styles.colour(i), styles.visible(i), None),
                            None => (default_colour(slot), true, None),
                        }
                    }
                    TextKind::CellName { room } => {
                        // Screen pixels to a tile pixel, from where the next tile pixel lands.
                        let next = [text.pos[0] + 1.0, text.pos[1]];
                        let per = text_px(cam, s.key, next).map_or(0.0, |p| p[0] - x);
                        let room = room.map(|v| f64::from(v) * per);
                        let inner = room.map(|v| (v - 2.0 * NAME_INSET_PX * ppp) as f32);
                        (DEPTH_CUT, name_fits(&text.string, room, ppp), Some(inner))
                    }
                };
                if !visible {
                    continue;
                }
                if inside(x, x0, w) && inside(y, y0, h) {
                    cands.push(LabelRef {
                        text: &text.string,
                        px: [x as f32, y as f32],
                        colour,
                        room,
                    });
                }
            }
        }
        let [w, h] = cam.size().map(f64::from);
        let picked = pick_labels(cands, [w / 2.0, h / 2.0], MAX_LABELS);
        let font = egui::FontId::proportional(LABEL_FONT_PT);
        let ppp = ppp as f32;
        ctx.fonts_mut(|fonts| {
            place_labels(picked, |l| {
                let [r, g, b] = l.colour;
                let colour = egui::Color32::from_rgb(r, g, b);
                let size = fonts
                    .layout_no_wrap(l.text.to_string(), font.clone(), colour)
                    .size();
                [size.x * ppp, size.y * ppp]
            })
        })
    }

    /// Draws the labels, the rulers' lengths and the zoom box over the canvas with egui's painter.
    fn paint_text(&self, ui: &egui::Ui, rect: egui::Rect) {
        let ppp = ui.ctx().pixels_per_point();
        let Some([left, top, _, _]) = self.canvas else {
            return;
        };
        let at = |px: [f64; 2]| {
            egui::pos2(
                (left as f32 + px[0] as f32) / ppp,
                (top as f32 + px[1] as f32) / ppp,
            )
        };
        let painter = ui.painter_at(rect);
        let font = egui::FontId::proportional(LABEL_FONT_PT);
        for l in &self.labels {
            let [r, g, b] = l.colour;
            painter.text(
                at([f64::from(l.px[0]), f64::from(l.px[1])]),
                egui::Align2::LEFT_BOTTOM,
                &l.text,
                font.clone(),
                egui::Color32::from_rgb(r, g, b),
            );
        }
        if let (Some(b), Some(z)) = (self.zoom_box, self.zoom_box()) {
            let stroke = ui.visuals().selection.stroke.color;
            let fill = ui.visuals().selection.bg_fill.gamma_multiply(0.15);
            let (from, to) = (at(b.from.map(f64::from)), at(b.to.map(f64::from)));
            painter.rect(
                egui::Rect::from_two_pos(from, to),
                0.0,
                fill,
                egui::Stroke::new(1.0, stroke),
                egui::StrokeKind::Middle,
            );
            let way = if z.out { "out" } else { "in" };
            let digits = if z.factor < 10.0 { 1 } else { 0 };
            painter.text(
                to + egui::vec2(8.0, 8.0),
                egui::Align2::LEFT_TOP,
                format!("zoom {way} ×{:.*}", digits, z.factor),
                font.clone(),
                stroke,
            );
        }
        let metres = self.source().map(DataSource::meters_per_dbu);
        if let Some(m) = metres {
            let [r, g, b, _] = RULER_COLOUR;
            for ruler in self.measure.all() {
                let p = self.camera.world_to_screen(ruler.to);
                if !(p[0].is_finite() && p[1].is_finite()) {
                    continue;
                }
                painter.text(
                    at(p) + egui::vec2(6.0, -6.0),
                    egui::Align2::LEFT_BOTTOM,
                    units::um_text(ruler.length_dbu(), m),
                    font.clone(),
                    egui::Color32::from_rgb(r, g, b),
                );
            }
        }
    }

    /// Points the scheduler at the view, takes what landed, and adds the frame's callback.
    fn draw(&mut self, ui: &mut egui::Ui, rect: egui::Rect) {
        let shape = self.open.as_ref().and_then(|o| o.shape);
        // The layers drawn with an outline, which the scenes must keep the edges of, and how wide.
        let framed: Vec<(LayerKey, u32)> = self.open.as_ref().map_or_else(Vec::new, |o| {
            let styles = o.panel.styles();
            o.layers
                .iter()
                .zip(styles.iter())
                .filter(|(_, s)| s.frame.is_some())
                .map(|(k, s)| (*k, s.width))
                .collect()
        });
        if self.scheduler.set_framed(framed) {
            self.last_view = None;
        }
        let shapes = self.open.as_ref().map(Opened::shapes).unwrap_or_default();
        if !shapes.is_empty()
            && self
                .last_view
                .as_ref()
                .is_none_or(|(c, s)| *c != self.camera || *s != shapes)
            && let Some(o) = self.open.as_ref()
        {
            self.scheduler
                .set_views(&self.camera, &shapes, o.filter.clone());
            self.last_view = Some((self.camera, shapes));
        }
        // The renderer uploads what it draws; what landed is let go of here so the list does not
        // grow.
        drop(self.scheduler.poll());

        let generation = self.source().map(DataSource::generation);
        let (tiles, loading) = match generation {
            Some(g) if shape.is_some() => {
                // The rest dimmed first, then the cell looked into over it.
                let mut all = Vec::new();
                let mut missing = 0;
                for (s, list) in self.scheduler.draw_lists(&self.camera) {
                    let dimmed = s.pass.is_some_and(|p| p.dimmed);
                    let (draws, lost) = tile_draws(&self.camera, g, &list);
                    all.extend(draws.into_iter().map(|t| t.dimmed(dimmed)));
                    missing += lost;
                }
                (all, missing)
            }
            _ => (Vec::new(), 0),
        };
        self.loading = loading;
        self.summary = FrameSummary {
            generation: shape.and(generation),
            indexed: self.source().is_some_and(DataSource::is_indexed),
            exact: tiles.iter().filter(|t| t.clip.is_none()).count(),
            stand_ins: tiles.iter().filter(|t| t.clip.is_some()).count(),
            loading,
            outlines: tiles.iter().map(|t| t.scene.outlines.len()).sum(),
            coverage_blocks: tiles
                .iter()
                .map(|t| {
                    t.scene
                        .coverage
                        .iter()
                        .filter(|b| matches!(b.slot, BlockSlot::Layer(_)))
                        .count()
                })
                .sum(),
            neutral_blocks: tiles
                .iter()
                .map(|t| {
                    t.scene
                        .coverage
                        .iter()
                        .filter(|b| !matches!(b.slot, BlockSlot::Layer(_)))
                        .count()
                })
                .sum(),
            triangles: tiles.iter().map(|t| t.scene.stats.triangles).sum(),
            scene_failed: tiles.iter().map(|t| t.scene.stats.failed).sum(),
            labels_hidden: 0,
        };
        let mut layer_lists = HashMap::new();
        for t in &tiles {
            layer_lists
                .entry(t.scene.generation)
                .or_insert_with(|| self.scheduler.layers_of(t.scene.generation));
        }
        let (styles, current) = self.open.as_ref().map_or_else(
            || (Arc::new(LayerStyles::new(0)), Arc::new(Vec::new())),
            |o| (o.panel.shared_styles(), o.layers.clone()),
        );
        let placed = self.frame_labels(ui.ctx(), &tiles, &layer_lists, &styles, &current);
        self.labels = placed.labels;
        self.summary.labels_hidden = placed.hidden;
        self.overlay = self.frame_overlay();
        let callback = CanvasCallback {
            cam: self.camera,
            tiles,
            styles,
            current,
            layer_lists,
            background: BACKGROUND,
            overlay: self.overlay.clone(),
        };
        ui.painter()
            .add(egui_wgpu::Callback::new_paint_callback(rect, callback));
        self.paint_text(ui, rect);
    }

    fn ask_for_repaint(&mut self, ctx: &egui::Context) {
        if self.sink.is_lost() {
            if !self.lost_told {
                self.lost_told = true;
                eprintln!("rectilis-view: {DEVICE_LOST}");
            }
            return;
        }
        let Some(o) = self.open.as_ref() else { return };
        let frame = self.report().last_frame;
        let tiles_moving = !self.scheduler.idle() || frame.deferred > 0;
        // A snap asked for and not yet answered lands in a later frame.
        let snap_pending = self.snap_asked && self.snap.is_none();
        let other_building = self
            .other
            .as_ref()
            .is_some_and(|o| matches!(o.doc.state(), DocState::Opening | DocState::Preview(_)));
        if tiles_moving
            || snap_pending
            || self.inspect.picking()
            || self.measurer.measuring()
            || self.goto.going()
            || self.difference.comparing()
        {
            ctx.request_repaint_after(TILE_POLL);
        } else if other_building
            || matches!(o.doc.state(), DocState::Opening | DocState::Preview(_))
        {
            ctx.request_repaint_after(BUILD_POLL);
        } else {
            // The document looks at the file on disk when it is polled.
            ctx.request_repaint_after(CHECK_EVERY / 2);
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let mut title = match self.path().and_then(Path::file_name) {
            Some(name) => format!("{} - rectilis-view", name.to_string_lossy()),
            None => "rectilis-view".to_string(),
        };
        if self.sink.is_lost() {
            title = format!("{title} - {DEVICE_LOST}");
        }
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}

/// A zoom box being drawn, in physical pixels of the canvas.
#[derive(Clone, Copy, Debug)]
struct ZoomBox {
    from: [f32; 2],
    to: [f32; 2],
    /// [`ZOOM_BOX_MIN`] in physical pixels.
    min: f32,
    /// `Esc` was pressed: the drag goes on, but nothing zooms.
    cancelled: bool,
}

/// The vertical wheel movement of `events`, in points: a line is `line` points and a page is
/// `page`. Wheel events with the command or control key held are zooms egui reports through
/// `zoom_delta`, so they are not counted again.
/// Says in a banner that the second layout holds other bytes than the view names, once its index
/// says what it holds.
fn check_against(o: &mut Opened) {
    if let Some(DataSource::Indexed { index, .. }) = &o.source
        && let Some(expected) = o.view_source.take()
    {
        let found = index.source_fingerprint();
        if found != expected {
            o.view_warnings.push(format!(
                "The view compares against other bytes: {} bytes with {}, and {} holds {} bytes \
                 with {}. The difference is of the file as it is.",
                expected.length,
                expected.hash_text(),
                o.path.display(),
                found.length,
                found.hash_text()
            ));
        }
    }
}

fn wheel_points(events: &[egui::Event], line: f32, page: f32) -> f32 {
    events
        .iter()
        .filter_map(|e| match e {
            egui::Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } if !(modifiers.ctrl || modifiers.command) => Some(match unit {
                egui::MouseWheelUnit::Point => delta.y,
                egui::MouseWheelUnit::Line => delta.y * line,
                egui::MouseWheelUnit::Page => delta.y * page,
            }),
            _ => None,
        })
        .sum()
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn on_exit(&mut self) {
        self.close();
    }
}

impl Drop for ViewerApp {
    fn drop(&mut self) {
        self.close();
    }
}

/// The step of a grid the Grid key shows at `scale` database units a pixel: the smallest of 1, 2
/// and 5 times a power of ten that puts its lines 32 pixels apart or more.
fn grid_step(scale: f64) -> u64 {
    let want = (scale * 32.0).max(1.0);
    let mut ten = 1u64;
    loop {
        for m in [1, 2, 5] {
            let step = ten.saturating_mul(m);
            if step as f64 >= want || step == u64::MAX {
                return step;
            }
        }
        ten = ten.saturating_mul(10);
    }
}
