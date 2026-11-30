// SPDX-License-Identifier: MIT OR Apache-2.0
//! The layer panel: every layer as `layer/datatype`, with its name and its shape count under the
//! top, a visibility toggle and a colour per layer, a filter, and "All", "None" and "Invert".
//!
//! What the panel changes is a [`LayerStyles`] the canvas reads when it draws. The scenes carry
//! layer slots, not colours, so a toggle or a new colour needs no query and no new scene.
//!
//! The user's changes are kept by [`LayerKey`] ([`UserStyles`]) for as long as the document is
//! open, so they hold across the preview-to-index swap; a layer the user has not touched takes
//! the default of its slot in the current list (for the index, the colour `rectilis render` gives
//! it).
//!
//! **Counts** are the shapes of each layer with every placement expanded, from
//! [`top_totals_with`] over the stored child counts, on a thread of their own: never on the
//! UI thread. They show `…` until known and `—` in a preview (which has no child counts). A count
//! is for one source and one top; a new source or top cancels the count under way, whose result
//! is then never used. Texts are not counted.
//!
//! **The filter and the buttons.** The filter keeps the rows whose `layer/datatype` or name holds
//! its text, ignoring case. "All", "None" and "Invert" change the rows the panel shows: with a
//! filter, only those; without one, every layer.
//!
//! **Layer properties files** (`.lyp`, through `--lyp FILE` or the "Layer properties" field):
//! the looks of the first tab of the file's table (names, fill and frame colours, stipples,
//! widths and visibility, a group's taken in by its members) are recorded as the user's changes by
//! layer when the file is loaded ([`UserStyles::apply_table`]), so they hold across the preview-to-index swap, and a layer the file
//! names that the layout does not list yet applies when a source lists it. The order of
//! precedence is that of time: the last change to a layer's colour, visibility or name wins. An
//! edit in the panel after a file was loaded wins over the file; loading a file (again) wins over
//! earlier edits for the layers and the values it gives, and leaves every other value alone. A
//! name from the file is shown instead of the layout's own (LAYERNAME). The window applies its
//! file to every layout it opens.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::time::Duration;

use eframe::egui;
use rectilis_index::Index;
use rectilis_index::model::{CancelFlag, CellId, LayerKey};
use rectilis_index::totals::{Counts, top_totals_with};

use rectilis_index::style::LayerTable;

use crate::source::DataSource;
use crate::style::{LayerStyles, UserStyles};
use crate::ui::status::grouped;

/// How often the panel asks for a frame while a count is under way.
const COUNT_POLL: Duration = Duration::from_millis(100);

/// The width the panel opens at, in points.
const PANEL_WIDTH: f32 = 230.0;

/// A layer's shape count, as the panel knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerCount {
    /// Being counted.
    Waiting,
    /// Not known for this source: a preview has no child counts to count from.
    Preview,
    /// Counted, and this is the count.
    Known(u64),
    /// The count failed; the message says why.
    Failed(String),
}

impl LayerCount {
    /// What the panel shows: `…` while counting, `—` in a preview, the count with its thousands
    /// grouped, or `?` when it failed.
    pub fn text(&self) -> String {
        match self {
            LayerCount::Waiting => "…".to_string(),
            LayerCount::Preview => "—".to_string(),
            LayerCount::Known(n) => grouped(*n),
            LayerCount::Failed(_) => "?".to_string(),
        }
    }
}

/// One layer of the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRow {
    /// Which layer.
    pub key: LayerKey,
    /// `layer/datatype`.
    pub label: String,
    /// The name shown: a layer properties file's for the layer, else the layout's own (OASIS
    /// LAYERNAME), when either gives one.
    pub name: Option<String>,
    /// Its shape count, as the panel knows it.
    pub count: LayerCount,
    /// `name` in lower case, for the filter.
    folded: String,
    /// The layout's own name for the layer.
    layout_name: Option<String>,
}

impl LayerRow {
    /// Whether the filter `needle` (already lower case and trimmed) keeps this row.
    fn matches(&self, needle: &str) -> bool {
        needle.is_empty() || self.label.contains(needle) || self.folded.contains(needle)
    }
}

/// What a count thread sends back: each layer's count under the top, or why it failed.
type CountResult = Result<HashMap<LayerKey, u64>, String>;

/// A count under way.
struct CountJob {
    cancel: CancelFlag,
    rx: Receiver<CountResult>,
}

impl CountJob {
    /// Counts the layers under `top` of `index` on a thread of its own. The thread lets go of the
    /// index before it sends its answer, so an answer (or a closed channel) means the index is no
    /// longer held by it.
    fn start(index: Arc<Index>, top: CellId) -> Result<CountJob, String> {
        let cancel = CancelFlag::new();
        let (tx, rx) = channel();
        let flag = cancel.clone();
        std::thread::Builder::new()
            .name("rectilis-layer-counts".to_string())
            .spawn(move || {
                let result = top_totals_with(&index, top, Some(&flag))
                    .map(shape_counts)
                    .map_err(|e| e.to_string());
                drop(index);
                let _ = tx.send(result);
            })
            .map_err(|e| format!("cannot start counting: {e}"))?;
        Ok(CountJob { cancel, rx })
    }
}

impl Drop for CountJob {
    fn drop(&mut self) {
        // Nobody reads the answer now; the thread stops at its next cell.
        self.cancel.cancel();
    }
}

/// The shapes of each layer in `counts` (texts left out), saturating.
fn shape_counts(counts: Counts) -> HashMap<LayerKey, u64> {
    let mut out: HashMap<LayerKey, u64> = HashMap::new();
    for ((layer, datatype, text), n) in counts {
        if !text {
            let e = out.entry(LayerKey { layer, datatype }).or_default();
            *e = e.saturating_add(n);
        }
    }
    out
}

/// The layer panel of one open document.
pub struct LayerPanel {
    filter: String,
    user: UserStyles,
    rows: Vec<LayerRow>,
    /// Made again only when something changes; the window shares it with each frame's canvas.
    styles: Arc<LayerStyles>,
    /// The source generation and top the counts are for (or being made for).
    counted: Option<(u64, CellId)>,
    job: Option<CountJob>,
    /// The id of each shown layer's colour picker popup, as of the last frame.
    popups: HashMap<LayerKey, egui::Id>,
    /// The layers of another layout whose default colours these take after (a second layout
    /// compared against a first); empty, each layer has the default of its own slot.
    palette: Vec<LayerKey>,
}

impl Default for LayerPanel {
    fn default() -> LayerPanel {
        LayerPanel::new()
    }
}

impl LayerPanel {
    /// A panel with no layers and no filter.
    pub fn new() -> LayerPanel {
        LayerPanel {
            filter: String::new(),
            user: UserStyles::default(),
            rows: Vec::new(),
            styles: Arc::new(LayerStyles::new(0)),
            counted: None,
            job: None,
            popups: HashMap::new(),
            palette: Vec::new(),
        }
    }

    /// Colours each layer as `palette`'s same layer is by default, as [`LayerStyles::after`] does.
    pub fn set_palette(&mut self, palette: Vec<LayerKey>) {
        self.palette = palette;
        self.restyle();
    }

    /// Takes `user` as what the user has changed: a layer hidden or recoloured on one of two
    /// layouts stays so on the other.
    pub fn set_user_styles(&mut self, user: UserStyles) {
        self.user = user;
        // The names are the new changes' too: a name only the old ones gave goes.
        self.rename();
        self.restyle();
    }

    /// Every layer of the current source, in its order.
    pub fn rows(&self) -> &[LayerRow] {
        &self.rows
    }

    /// The rows the filter keeps, in order.
    pub fn shown(&self) -> Vec<&LayerRow> {
        let needle = self.needle();
        self.rows.iter().filter(|r| r.matches(&needle)).collect()
    }

    /// What the filter box holds.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Sets the filter box.
    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
    }

    /// The styles of the current layers, in their order: what the canvas draws with.
    pub fn styles(&self) -> &LayerStyles {
        &self.styles
    }

    /// The same styles, shared: what the canvas of a frame holds.
    pub fn shared_styles(&self) -> Arc<LayerStyles> {
        self.styles.clone()
    }

    /// What the user has changed, which outlives every source of the document.
    pub fn user_styles(&self) -> &UserStyles {
        &self.user
    }

    /// Shows or hides one layer.
    pub fn set_visible(&mut self, key: LayerKey, visible: bool) {
        self.user.set_visible(key, visible);
        self.restyle();
    }

    /// Gives one layer a colour.
    pub fn set_colour(&mut self, key: LayerKey, colour: [u8; 3]) {
        self.user.set_colour(key, colour);
        self.restyle();
    }

    /// Takes a layer properties file's table as the user's changes (see the module
    /// documentation for the order of precedence).
    pub fn apply_table(&mut self, table: &LayerTable) {
        self.user.apply_table(table);
        self.rename();
        self.restyle();
    }

    /// The id of the colour picker popup of `key`'s row, as of the last frame that showed it.
    pub fn colour_popup_id(&self, key: LayerKey) -> Option<egui::Id> {
        self.popups.get(&key).copied()
    }

    /// Whether a count is under way.
    pub fn counting(&self) -> bool {
        self.job.is_some()
    }

    /// The source in use is now `src`, with layer list `layers` and drawn from `top` (`None` when
    /// it has none). Keeps the user's changes; starts a count when the source or the top is new,
    /// dropping (and so cancelling) the one under way.
    pub fn set_source(&mut self, src: &DataSource, layers: &[LayerKey], top: Option<CellId>) {
        let wanted = top.map(|t| (src.generation(), t));
        let same = wanted.is_some() && wanted == self.counted;
        let old: HashMap<LayerKey, LayerCount> = if same {
            self.rows.iter().map(|r| (r.key, r.count.clone())).collect()
        } else {
            HashMap::new()
        };
        let name = |key: LayerKey| {
            src.layer_name(key, false)
                .or_else(|| src.layer_name(key, true))
        };
        self.rows = layers
            .iter()
            .map(|&key| LayerRow {
                key,
                label: format!("{}/{}", key.layer, key.datatype),
                folded: String::new(),
                name: None,
                count: LayerCount::Preview,
                layout_name: name(key),
            })
            .collect();
        self.rename();
        let mut failed = None;
        if !same {
            self.job = None;
            self.counted = None;
            if let (DataSource::Indexed { index, .. }, Some(top)) = (src, top) {
                self.counted = Some((src.generation(), top));
                match CountJob::start(index.clone(), top) {
                    Ok(job) => self.job = Some(job),
                    Err(e) => failed = Some(e),
                }
            }
        }
        for r in &mut self.rows {
            r.count = match (old.get(&r.key), self.counted, &self.job) {
                (Some(c), _, _) => c.clone(),
                (None, Some(_), Some(_)) => LayerCount::Waiting,
                // Counted already, and this layer was not among the counts.
                (None, Some(_), None) => LayerCount::Known(0),
                (None, None, _) => LayerCount::Preview,
            };
        }
        if let Some(e) = failed {
            self.fail(e);
        }
        self.restyle();
    }

    /// Takes a finished count, if there is one. Returns whether a count is still under way.
    pub fn poll(&mut self) -> bool {
        let Some(job) = &self.job else { return false };
        let result = match job.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => Err("the count stopped".to_string()),
        };
        self.job = None;
        match result {
            Ok(counts) => {
                for r in &mut self.rows {
                    r.count = LayerCount::Known(counts.get(&r.key).copied().unwrap_or(0));
                }
            }
            Err(e) => self.fail(e),
        }
        false
    }

    /// Stops the count under way and waits up to `limit` for its thread to let go of the index
    /// (a reload must, before the new index is renamed over the old file on Windows). Every count
    /// is forgotten (they were the old file's) and shows `—` until the next source is counted.
    /// Returns whether the panel's thread no longer holds the index.
    pub fn release(&mut self, limit: Duration) -> bool {
        self.counted = None;
        for r in &mut self.rows {
            r.count = LayerCount::Preview;
        }
        let Some(job) = self.job.take() else {
            return true;
        };
        job.cancel.cancel();
        !matches!(job.rx.recv_timeout(limit), Err(RecvTimeoutError::Timeout))
    }

    fn fail(&mut self, message: String) {
        for r in &mut self.rows {
            r.count = LayerCount::Failed(message.clone());
        }
    }

    fn needle(&self) -> String {
        self.filter.trim().to_lowercase()
    }

    /// Gives each row its shown name: the user's (a layer properties file's), else the layout's.
    fn rename(&mut self) {
        for r in &mut self.rows {
            r.name = self
                .user
                .name(r.key)
                .map(str::to_string)
                .or_else(|| r.layout_name.clone());
            r.folded = r.name.as_deref().map(str::to_lowercase).unwrap_or_default();
        }
    }

    fn restyle(&mut self) {
        let keys: Vec<LayerKey> = self.rows.iter().map(|r| r.key).collect();
        let names: Vec<Option<String>> = self.rows.iter().map(|r| r.name.clone()).collect();
        self.styles = Arc::new(LayerStyles::after(&keys, &names, &self.user, &self.palette));
    }

    /// Sets the visibility of every row shown to `f` of its visibility now. Only the layers whose
    /// visibility changes are recorded as the user's changes.
    fn set_shown(&mut self, f: impl Fn(bool) -> bool) {
        let needle = self.needle();
        let changed: Vec<(LayerKey, bool)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.matches(&needle))
            .map(|(slot, r)| (r.key, self.styles.visible(slot)))
            .filter(|&(_, visible)| f(visible) != visible)
            .collect();
        if changed.is_empty() {
            return;
        }
        for (key, visible) in changed {
            self.user.set_visible(key, !visible);
        }
        self.restyle();
    }

    /// Lays the panel out in `ui`. A change goes into the styles at once; the canvas of the same
    /// frame draws with it.
    pub fn show(&mut self, ui: &mut egui::Ui) {
        if self.poll() {
            ui.ctx().request_repaint_after(COUNT_POLL);
        }
        ui.heading("Layers");
        ui.horizontal(|ui| {
            let label = ui.label("Filter");
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(f32::INFINITY))
                .labelled_by(label.id);
        });
        ui.horizontal(|ui| {
            if ui.button("All").clicked() {
                self.set_shown(|_| true);
            }
            if ui.button("None").clicked() {
                self.set_shown(|_| false);
            }
            if ui.button("Invert").clicked() {
                self.set_shown(|v| !v);
            }
        });
        ui.separator();
        if self.rows.is_empty() {
            ui.weak("No layers yet");
            return;
        }
        let needle = self.needle();
        let shown: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.rows[i].matches(&needle))
            .collect();
        let height = ui.spacing().interact_size.y;
        let mut changes: Vec<(LayerKey, Option<bool>, Option<[u8; 3]>)> = Vec::new();
        let mut popups: Vec<(LayerKey, egui::Id)> = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, height, shown.len(), |ui, range| {
                for &slot in &shown[range] {
                    let row = &self.rows[slot];
                    let mut visible = self.styles.visible(slot);
                    let mut colour = self.styles.colour(slot);
                    // Ids from the layer, not the row's place in the list, so an open colour
                    // picker stays with its layer when the list scrolls or changes under it. A
                    // salted child (`push_id`) still mixes in its place; an explicit id does not.
                    let id = egui::Id::unique(("rectilis-layer-row", row.key));
                    ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| {
                        ui.horizontal(|ui| {
                            // The swatch first, so the swatches line up.
                            // The id egui gives the picker's popup (read, not taken).
                            popups.push((row.key, ui.auto_id_with("popup")));
                            let swatch = ui.color_edit_button_srgb(&mut colour);
                            let named = format!("Colour of {}", row.label);
                            swatch.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::accesskit::Role::ColorWell,
                                    true,
                                    &named,
                                )
                            });
                            if swatch.changed() {
                                changes.push((row.key, None, Some(colour)));
                            }
                            if ui.checkbox(&mut visible, row.label.as_str()).changed() {
                                changes.push((row.key, Some(visible), None));
                            }
                            if let Some(name) = &row.name {
                                ui.label(name.as_str());
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let count = ui.label(row.count.text());
                                    if let LayerCount::Failed(why) = &row.count {
                                        count.on_hover_text(why.as_str());
                                    }
                                },
                            );
                        })
                    });
                }
            });
        self.popups = popups.into_iter().collect();
        if changes.is_empty() {
            return;
        }
        for (key, visible, colour) in changes {
            if let Some(v) = visible {
                self.user.set_visible(key, v);
            }
            if let Some(c) = colour {
                self.user.set_colour(key, c);
            }
        }
        self.restyle();
    }

    /// The field that loads a layer properties file, above the panel: a path, then "Load" (or
    /// Enter), in the File bar's order. Returns the path to load when asked; `error` is the last
    /// load's failure.
    pub fn lyp_bar(ui: &mut egui::Ui, field: &mut String, error: Option<&str>) -> Option<PathBuf> {
        let label = ui.label("Layer properties");
        let mut load = false;
        ui.horizontal(|ui| {
            // The field takes what the button leaves, so the button stays inside the panel.
            let text = egui::WidgetText::from("Load").into_galley(
                ui,
                None,
                f32::INFINITY,
                egui::TextStyle::Button,
            );
            let spacing = ui.spacing();
            let button_width = (text.size().x + 2.0 * spacing.button_padding.x)
                .max(spacing.interact_size.x)
                + spacing.item_spacing.x;
            let edit = ui
                .add(
                    egui::TextEdit::singleline(field)
                        .desired_width((ui.available_width() - button_width).max(0.0)),
                )
                .labelled_by(label.id);
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let button = ui.button("Load");
            load = button.clicked() || entered;
        });
        if let Some(e) = error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        ui.separator();
        let path = field.trim();
        (load && !path.is_empty()).then(|| PathBuf::from(path))
    }

    /// The panel with no file open.
    pub fn show_empty(ui: &mut egui::Ui) {
        ui.heading("Layers");
        ui.weak("No file open");
    }

    /// The panel's place in the window: resizable, on the left.
    pub fn frame() -> egui::Panel {
        egui::Panel::left("layers")
            .resizable(true)
            .default_size(PANEL_WIDTH)
    }
}
