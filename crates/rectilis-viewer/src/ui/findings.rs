// SPDX-License-Identifier: MIT OR Apache-2.0
//! The findings panel: what `rectilis check --findings` or `rectilis results import` wrote, listed
//! by its tree of categories and rules, walked, and reviewed.
//!
//! A findings file is read whole by [`rectilis_index::findings::read_findings`], the reader the
//! command line uses, so a bad line is refused with the same words; the tree is the core's
//! [`tree`], and the review beside the file is read and added to by the core's own reader and
//! writer ([`ReviewLog`]). The [`Findings`] hold the list, the branch it is
//! narrowed to, the finding chosen and the review; the window fits the view to the chosen finding's
//! box and outlines its rings in [`FINDING`](rectilis_index::style::FINDING), the colour
//! `rectilis render --annotate` draws them in. The panel lays out only the rows in sight, so a
//! file of a hundred thousand findings costs a frame what one of ten does.
//!
//! Choosing a finding marks it visited, as reading a message does. A flag the reader sets is one
//! more line at the end of the review file, and a waived line there is a waiver
//! `rectilis check --waivers` reads as it stands: waiving here is writing the waiver.
//!
//! A visited mark is never a decision. It is written only for a finding the review file does not
//! already hold, as the file is when the mark is made ([`ReviewLog::mark_unreviewed`]), so it
//! cannot take the place of a flag anyone set, in this window or another; a flag the reader sets
//! is written as it is, the later line winning. The file is read again only when it has changed
//! since this window last read or wrote it, so a mark costs a line, not a read of the whole
//! review. Browsing makes no file: until there is a review file, the visited marks are held here,
//! and they are written, before it, with the first flag the reader sets. Nothing is added to a
//! review file that does not read, or to a file of another kind.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui;
use rectilis_geom::{Rect, Transform};
use rectilis_index::findings::{
    Branch, Finding, Flag, Review, ReviewLog, date_today, read_findings, review_key, review_path,
    tree,
};
use rectilis_index::locate;
use rectilis_index::units;

use crate::ui::inspect::box_text;
use crate::ui::status::grouped;

/// The first row of the tree, which widens the list to every finding.
pub const EVERY_FINDING: &str = "Every finding";

/// The buttons that set a flag on the chosen finding, with what each says.
pub const FLAG_BUTTONS: [(Flag, &str); 3] = [
    (Flag::Visited, "Visited"),
    (Flag::Important, "Important"),
    (Flag::Waived, "Waive"),
];

/// A findings file as read, and where the reader is in it.
#[derive(Debug)]
pub struct Findings {
    path: PathBuf,
    findings: Vec<Finding>,
    /// Each rule with how many findings it has, in the order the file first names them.
    rules: Vec<(String, usize)>,
    /// Every branch of the tree, parents first.
    tree: Vec<Branch>,
    /// The branch the list is narrowed to, by its place in `tree`.
    branch: Option<usize>,
    /// The findings listed, as places in `findings`.
    shown: Vec<usize>,
    /// The finding chosen, as its place in `findings`.
    chosen: Option<usize>,
    /// Per finding, its review key, worked out once.
    keys: Vec<String>,
    /// The review file beside the findings, and what it says, by key.
    log: ReviewLog,
    /// The visited marks in `pending`, by key.
    held: HashMap<String, Review>,
    /// Why the review could not be read or written, when it could not.
    review_error: Option<String>,
    /// What the reader should know of the review that is not a failure: a cut-off last line
    /// passed over.
    review_notice: Option<String>,
    /// Visited marks made while there is no review file, written with the first flag set.
    pending: Vec<Review>,
}

impl Findings {
    /// Reads the file at `path`, and the review beside it when there is one.
    pub fn read(path: &Path) -> Result<Findings, String> {
        let findings = read_findings(path).map_err(|e| e.to_string())?;
        let mut rules: Vec<(String, usize)> = Vec::new();
        let mut place: HashMap<&str, usize> = HashMap::new();
        for f in &findings {
            match place.get(f.rule.as_str()) {
                Some(&i) => rules[i].1 += 1,
                None => {
                    place.insert(&f.rule, rules.len());
                    rules.push((f.rule.clone(), 1));
                }
            }
        }
        let shown = (0..findings.len()).collect();
        let mut log = ReviewLog::new(&review_path(path));
        let review_error = log.refresh().err().map(|e| e.to_string());
        let mut list = Findings {
            path: path.to_path_buf(),
            keys: findings.iter().map(review_key).collect(),
            tree: tree(&findings),
            findings,
            rules,
            branch: None,
            shown,
            chosen: None,
            log,
            held: HashMap::new(),
            review_error,
            review_notice: None,
            pending: Vec::new(),
        };
        list.noticed();
        Ok(list)
    }

    /// Says what the reader should know of the review as it was last read or written.
    fn noticed(&mut self) {
        self.review_notice = (self.log.cut_off() > 0).then(|| {
            "the last line was cut off as it was written and is passed over; the next line \
             written drops it"
                .to_string()
        });
    }

    /// Records how an addition to the review went.
    fn wrote(&mut self, done: std::io::Result<()>) -> bool {
        match done {
            Ok(()) => {
                self.review_error = None;
                self.noticed();
                true
            }
            Err(e) => {
                self.review_error = Some(format!("{}: {e}", self.log.path().display()));
                false
            }
        }
    }

    /// The file it was read from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every finding, in the file's order.
    pub fn all(&self) -> &[Finding] {
        &self.findings
    }

    /// Each rule with how many findings it has.
    pub fn rules(&self) -> &[(String, usize)] {
        &self.rules
    }

    /// Every branch of the tree of categories and rules, parents first.
    pub fn tree(&self) -> &[Branch] {
        &self.tree
    }

    /// The branch the list is narrowed to, as its path.
    pub fn branch(&self) -> Option<&[String]> {
        self.branch.map(|i| self.tree[i].path.as_slice())
    }

    /// The rule the list is narrowed to, when the branch is a rule with no category.
    pub fn rule(&self) -> Option<&str> {
        match self.branch() {
            Some([rule]) => Some(rule.as_str()),
            _ => None,
        }
    }

    /// The findings listed, as places in [`Findings::all`].
    pub fn shown(&self) -> &[usize] {
        &self.shown
    }

    /// The finding chosen, as its place in [`Findings::all`].
    pub fn chosen(&self) -> Option<usize> {
        self.chosen
    }

    /// The review file beside the findings.
    pub fn review_path(&self) -> &Path {
        self.log.path()
    }

    /// What the review says of finding `i`, if anything.
    pub fn review(&self, i: usize) -> Option<&Review> {
        let key = self.keys.get(i)?;
        self.log.get(key).or_else(|| self.held.get(key))
    }

    /// Why the review could not be read or written, when it could not.
    pub fn review_error(&self) -> Option<&str> {
        self.review_error.as_deref()
    }

    /// What the reader should know of the review that is not a failure, when there is something.
    pub fn review_notice(&self) -> Option<&str> {
        self.review_notice.as_deref()
    }

    /// The visited marks held until there is a review file to write them to.
    pub fn pending(&self) -> &[Review] {
        &self.pending
    }

    /// Narrows the list to the branch at `path` - a category and everything under it, or one
    /// rule - or widens it to every finding. The finding chosen stays chosen while it is still
    /// listed.
    pub fn set_branch(&mut self, path: Option<&[String]>) {
        self.branch = path.and_then(|p| self.tree.iter().position(|b| b.path == p));
        self.shown = match self.branch {
            None => (0..self.findings.len()).collect(),
            Some(b) => {
                let at = &self.tree[b].path;
                (0..self.findings.len())
                    .filter(|&i| {
                        let f = &self.findings[i];
                        let full = f.category.iter().chain(std::iter::once(&f.rule));
                        full.take(at.len()).eq(at.iter()) && f.category.len() + 1 >= at.len()
                    })
                    .collect()
            }
        };
        if self.chosen.is_some_and(|c| !self.shown.contains(&c)) {
            self.chosen = None;
        }
    }

    /// Narrows the list to the rule named with no category above it, or widens it to every
    /// finding.
    pub fn set_rule(&mut self, rule: Option<&str>) {
        let path = rule.map(|r| vec![r.to_string()]);
        self.set_branch(path.as_deref());
    }

    /// Chooses finding `i` (its place in [`Findings::all`]), and gives it back if there is one.
    /// A finding not yet reviewed is marked visited, which never takes the place of a flag.
    pub fn choose(&mut self, i: usize) -> Option<&Finding> {
        self.findings.get(i)?;
        self.chosen = Some(i);
        if self.review(i).is_none() {
            self.visit(i);
        }
        self.findings.get(i)
    }

    /// Finding `i` as a review line with `flag`, dated today.
    fn review_of(
        &self,
        i: usize,
        flag: Flag,
        note: Option<String>,
        decider: Option<String>,
    ) -> Review {
        Review {
            finding: Finding {
                source: None,
                ..self.findings[i].clone()
            },
            flag,
            note: note.filter(|n| !n.trim().is_empty()),
            decider: decider.filter(|d| !d.trim().is_empty()),
            date: Some(date_today()),
        }
    }

    /// Marks finding `i` visited: held while there is no review file, and otherwise written only
    /// when the file does not already review it, the review that stands taken from the file.
    fn visit(&mut self, i: usize) {
        let mark = self.review_of(i, Flag::Visited, None, None);
        if !self.log.path().exists() {
            self.held.insert(self.keys[i].clone(), mark.clone());
            self.pending.push(mark);
            return;
        }
        let done = self.log.mark_unreviewed(&[mark]).map(|_| ());
        self.wrote(done);
    }

    /// Reviews finding `i` with `flag`, the reader's `note` and their name, dated today, and adds
    /// the line to the review file, after the visited marks held until now. A flag the reader
    /// sets is written as it is, so a later one takes the place of an earlier; a waived finding is
    /// a waiver from then on.
    pub fn flag(&mut self, i: usize, flag: Flag, note: Option<String>, decider: Option<String>) {
        if i >= self.findings.len() {
            return;
        }
        let review = self.review_of(i, flag, note, decider);
        if !self.pending.is_empty() {
            let done = self.log.mark_unreviewed(&self.pending).map(|_| ());
            if !self.wrote(done) {
                return;
            }
            self.pending.clear();
            self.held.clear();
        }
        let done = self.log.append(&[review]);
        self.wrote(done);
    }

    /// The finding after the chosen one in the list (`forward`) or before it: the first or the
    /// last when none is chosen, and the same one at either end of the list.
    pub fn step(&self, forward: bool) -> Option<usize> {
        let at = self
            .chosen
            .and_then(|c| self.shown.iter().position(|&i| i == c));
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => self.shown.len().checked_sub(1)?,
            (Some(a), true) => (a + 1).min(self.shown.len() - 1),
            (Some(a), false) => a.saturating_sub(1),
        };
        self.shown.get(next).copied()
    }
}

/// The window a finding whose box is `finding` is framed in: the engine's [`locate::framing`]
/// with no floor, so the box takes a third of the view on the side that fills first, the shapes
/// round it are in sight, and a go-to of a place looks the same. A finding of a few database units
/// is held by the camera's finest scale, as any fit is.
pub fn framing(finding: Rect, layout: Option<Rect>) -> Rect {
    locate::framing(finding, layout, 0)
}

/// One row of the list: the review's mark, the category and rule, the cell, the area and the box.
pub fn row_text(f: &Finding, review: Option<&Review>, metres_per_dbu: Option<f64>) -> String {
    let area = match (f.area(), metres_per_dbu) {
        (Ok(area), Some(m)) => units::um2_text(area as f64, m),
        (Ok(area), None) => format!("{} dbu²", grouped(u64::try_from(area).unwrap_or(u64::MAX))),
        (Err(_), _) => "no area, a ring is not rectilinear".to_string(),
    };
    let at = match (f.bbox(), metres_per_dbu) {
        (Some(b), Some(m)) => box_text(&b, m),
        (Some(b), None) => format!("({}, {}) to ({}, {})", b.min.x, b.min.y, b.max.x, b.max.y),
        (None, _) => "no box".to_string(),
    };
    let mark = match review.map(|r| r.flag) {
        None => "  ",
        Some(Flag::Visited) => "v ",
        Some(Flag::Important) => "! ",
        Some(Flag::Waived) => "w ",
    };
    let name = f
        .category
        .iter()
        .chain(std::iter::once(&f.rule))
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" > ");
    let cell = f
        .cell
        .as_ref()
        .map_or(String::new(), |c| format!(" in {c}"));
    format!("{mark}{name}{cell}   {area}   {at}")
}

/// What the panel asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindingsAction {
    /// Read the findings file at this path.
    Open(PathBuf),
    /// Choose finding `i`, its place in [`Findings::all`].
    Choose(usize),
    /// Narrow the list to a branch of the tree, or widen it to every finding.
    Branch(Option<Vec<String>>),
    /// Review the chosen finding with this flag, the note and the decider in the panel's fields.
    Flag(Flag),
    /// The finding after the chosen one, or before it.
    Step(bool),
    /// Close the panel.
    Close,
}

/// The panel's own state: its path field, why the last file could not be read, and whether it is
/// shown.
#[derive(Default)]
pub struct FindingsPanel {
    /// The file read, if one was.
    pub list: Option<Findings>,
    /// The path field.
    pub field: String,
    /// Why the last file could not be read.
    pub error: Option<String>,
    /// The panel is shown.
    pub shown: bool,
    /// The path field takes the keyboard next frame.
    pub focus: bool,
    /// The list scrolls to the chosen row next frame.
    pub scroll: bool,
    /// The note field, for the chosen finding.
    pub note: String,
    /// Who is reviewing, written on every flag they set.
    pub decider: String,
    /// The finding chosen, by its place in the file, and the placement of its cell it is shown
    /// in: from the cell's coordinates to the top's. Set for a finding in a cell other than the
    /// top once the placement is found.
    pub placed: Option<(usize, Transform)>,
    /// What to say of where the finding chosen is shown: that its cell is placed more than once
    /// and it is shown in the first placement, or that it cannot be shown.
    pub place_notice: Option<String>,
}

impl FindingsPanel {
    /// The panel, along the foot of the window above the status bar.
    pub fn frame() -> egui::Panel {
        egui::Panel::bottom("findings")
            .resizable(true)
            .default_size(200.0)
    }

    /// Shows the panel's contents, with areas in square micrometres when the layout's unit is
    /// known.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        metres_per_dbu: Option<f64>,
    ) -> Option<FindingsAction> {
        let mut action = None;
        // Wrapped, so the buttons go to a second line in a narrow window rather than past its
        // edge.
        ui.horizontal_wrapped(|ui| {
            let label = ui.strong("Findings");
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut self.field)
                        .desired_width((ui.available_width() - 260.0).clamp(120.0, 480.0)),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.focus) {
                edit.request_focus();
            }
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Open").clicked() || entered) && !self.field.trim().is_empty() {
                action = Some(FindingsAction::Open(PathBuf::from(self.field.trim())));
            }
            if self.list.is_some() {
                if ui.button("Previous").clicked() {
                    action = Some(FindingsAction::Step(false));
                }
                if ui.button("Next").clicked() {
                    action = Some(FindingsAction::Step(true));
                }
            }
            if ui.button("Close").clicked() {
                action = Some(FindingsAction::Close);
            }
        });
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
        if let Some(n) = &self.place_notice {
            ui.label(n);
        }
        let Some(list) = &self.list else {
            ui.weak(
                "Type the path of a findings file, as `rectilis check --findings` or \
                 `rectilis results import` writes one.",
            );
            return action;
        };
        if let Some(e) = list.review_error() {
            ui.colored_label(ui.visuals().error_fg_color, format!("review: {e}"));
        }
        if let Some(n) = list.review_notice() {
            ui.weak(format!("review: {n}"));
        }
        if let Some(i) = list.chosen() {
            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Note");
                ui.add(
                    egui::TextEdit::singleline(&mut self.note)
                        .desired_width((ui.available_width() - 420.0).clamp(120.0, 480.0)),
                )
                .labelled_by(label.id);
                let label = ui.label("By");
                ui.add(egui::TextEdit::singleline(&mut self.decider).desired_width(100.0))
                    .labelled_by(label.id);
                for (flag, text) in FLAG_BUTTONS {
                    let on = list.review(i).is_some_and(|r| r.flag == flag);
                    if ui.selectable_label(on, text).clicked() {
                        action = Some(FindingsAction::Flag(flag));
                    }
                }
            });
        }
        let spacing = ui.spacing();
        let height = (ui.text_style_height(&egui::TextStyle::Monospace)
            + 2.0 * spacing.button_padding.y)
            .max(spacing.interact_size.y);
        let stride = height + spacing.item_spacing.y;
        let scroll = std::mem::take(&mut self.scroll);
        // The tree takes no more than a third of the panel, so a narrow window still leaves the
        // list most of the width.
        let tree_width = (ui.available_width() / 3.0).min(260.0);
        // Every row is one line, cut short where it does not fit: `show_rows` steps by one line's
        // height, and a row that wrapped would put the rows after it out of place.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        ui.horizontal_top(|ui| {
            // The tree: every category and rule with the findings under it. A click narrows the
            // list to that branch, and a click on the branch shown widens it again.
            ui.vertical(|ui| {
                ui.set_width(tree_width);
                egui::ScrollArea::vertical()
                    .id_salt("findings tree")
                    .auto_shrink([false, false])
                    .show_rows(ui, height, list.tree().len() + 1, |ui, rows| {
                        for n in rows {
                            if n == 0 {
                                let text = format!(
                                    "{EVERY_FINDING} ({})",
                                    grouped(list.all().len() as u64)
                                );
                                if ui.selectable_label(list.branch().is_none(), text).clicked() {
                                    action = Some(FindingsAction::Branch(None));
                                }
                                continue;
                            }
                            let b = &list.tree()[n - 1];
                            let on = list.branch() == Some(b.path.as_slice());
                            let text = format!(
                                "{}{} ({})",
                                "  ".repeat(b.path.len().saturating_sub(1)),
                                b.path.last().map_or("", String::as_str),
                                grouped(b.under)
                            );
                            if ui.selectable_label(on, text).clicked() {
                                action =
                                    Some(FindingsAction::Branch((!on).then(|| b.path.clone())));
                            }
                        }
                    });
            });
            ui.vertical(|ui| {
                if list.shown().is_empty() {
                    ui.weak("The file holds no findings.");
                    return;
                }
                // A row is a selectable label, as tall as the text and its padding and no less
                // than a widget is; the list steps by that and the space between rows.
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("findings list")
                    .auto_shrink([false, false]);
                if scroll
                    && let Some(at) = list
                        .chosen()
                        .and_then(|c| list.shown().iter().position(|&i| i == c))
                {
                    // The chosen row a few rows down from the top, so the ones before it are in
                    // sight.
                    area = area.vertical_scroll_offset(at.saturating_sub(3) as f32 * stride);
                }
                area.show_rows(ui, height, list.shown().len(), |ui, rows| {
                    for n in rows {
                        let i = list.shown()[n];
                        let text = egui::RichText::new(row_text(
                            &list.all()[i],
                            list.review(i),
                            metres_per_dbu,
                        ))
                        .monospace();
                        if ui
                            .selectable_label(list.chosen() == Some(i), text)
                            .clicked()
                        {
                            action = Some(FindingsAction::Choose(i));
                        }
                    }
                });
            });
        });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Camera, SCALE_MIN};
    use rectilis_geom::Point;
    use rectilis_index::findings::{read_reviews, review_lines};

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
        Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
    }

    #[test]
    fn the_box_takes_a_third_of_the_view_and_no_finer_than_the_camera_goes() {
        let margin = 12.0;
        let mut cam = Camera::new((0, 0), 1.0, [1280, 700]);
        let finding = rect(47_910, 14_860, 48_230, 15_000);
        cam.fit(framing(finding, None), margin);
        let [a, b] = [finding.min, finding.max].map(|p| cam.world_to_screen(p));
        let (wide, high) = ((b[0] - a[0]).abs(), (b[1] - a[1]).abs());
        let third = |px: f64, side: u32| (px / (f64::from(side) - 2.0 * margin) - 1.0 / 3.0).abs();
        assert!(
            third(wide, 1280).min(third(high, 700)) < 0.01,
            "{wide} x {high} px"
        );
        assert!(wide < 1280.0 / 2.0 && high < 700.0 / 2.0);
        // A single point is held at the finest scale.
        let mut cam = Camera::new((0, 0), 1.0, [4000, 4000]);
        cam.fit(framing(rect(5, 5, 5, 5), None), margin);
        assert_eq!(cam.scale(), SCALE_MIN);
    }

    /// A findings file of `n` unit squares a step apart, in a scratch directory.
    fn squares(n: i64) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.jsonl");
        let text: String = (0..n)
            .map(|i| {
                let x = i * 10;
                format!(
                    "{{\"rule\":\"r\",\"piece\":[[[{x},0],[{},0],[{},1],[{x},1]]]}}\n",
                    x + 1,
                    x + 1
                )
            })
            .collect();
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    /// Browsing makes no review file: the visited marks are held, and written before the first
    /// flag the reader sets, which is then the line that stands for its finding.
    #[test]
    fn browsing_makes_no_review_file_and_the_first_flag_writes_the_marks() {
        let (_dir, path) = squares(3);
        let mut list = Findings::read(&path).unwrap();
        list.choose(0);
        list.choose(1);
        assert!(!list.review_path().exists(), "browsing wrote a file");
        assert_eq!(list.pending().len(), 2);
        assert_eq!(list.review(0).map(|r| r.flag), Some(Flag::Visited));

        list.flag(1, Flag::Important, Some("first".into()), Some("me".into()));
        assert!(list.pending().is_empty());
        let read = read_reviews(list.review_path()).unwrap();
        let flags: Vec<Flag> = read.iter().map(|r| r.flag).collect();
        assert_eq!(flags, [Flag::Visited, Flag::Important]);
        // An explicit flag is the reader's to change, and the later one stands.
        list.flag(1, Flag::Visited, None, None);
        assert_eq!(
            read_reviews(list.review_path()).unwrap()[1].flag,
            Flag::Visited
        );
    }

    /// A visited mark never takes the place of a flag another reader set since the file was read:
    /// the file is read when the mark is made, and the flag there is the one that stands.
    #[test]
    fn a_visited_mark_never_demotes_a_flag_written_since() {
        let (_dir, path) = squares(2);
        let mut list = Findings::read(&path).unwrap();
        // Another reader waives the first finding, and marks the second important.
        let other = |i: usize, flag| Review {
            finding: list.all()[i].clone(),
            flag,
            note: Some("theirs".into()),
            decider: Some("them".into()),
            date: None,
        };
        let theirs = [other(0, Flag::Waived), other(1, Flag::Important)];
        std::fs::write(list.review_path(), review_lines(&theirs)).unwrap();
        let before = std::fs::read_to_string(list.review_path()).unwrap();
        list.choose(0);
        list.choose(1);
        assert_eq!(
            std::fs::read_to_string(list.review_path()).unwrap(),
            before,
            "nothing added"
        );
        assert_eq!(list.review(0).map(|r| r.flag), Some(Flag::Waived));
        assert_eq!(list.review(1).map(|r| r.flag), Some(Flag::Important));
    }

    /// A visited mark costs a line, not a read of the whole review: walking a run whose review
    /// is long takes no longer than walking one whose review is short.
    #[test]
    fn a_visited_mark_does_not_read_the_whole_review_again() {
        let n = 400;
        let (_dir, path) = squares(n);
        let list = Findings::read(&path).unwrap();
        // A long review, of findings elsewhere, already there.
        let others: Vec<Review> = (0..20_000)
            .map(|i| Review {
                finding: Finding::new(
                    "r",
                    vec![rectilis_geom::Polygon {
                        points: vec![
                            Point::new(i * 10, 100),
                            Point::new(i * 10 + 1, 100),
                            Point::new(i * 10 + 1, 101),
                            Point::new(i * 10, 101),
                        ],
                    }],
                ),
                flag: Flag::Visited,
                note: None,
                decider: None,
                date: None,
            })
            .collect();
        std::fs::write(list.review_path(), review_lines(&others)).unwrap();
        let mut list = Findings::read(&path).unwrap();
        let start = std::time::Instant::now();
        for i in 0..n as usize {
            list.choose(i);
        }
        let took = start.elapsed();
        assert!(list.review_error().is_none(), "{:?}", list.review_error());
        assert_eq!(
            read_reviews(list.review_path()).unwrap().len(),
            20_000 + n as usize
        );
        assert!(
            took < std::time::Duration::from_secs(10),
            "{n} marks took {took:?}"
        );
    }

    /// Nothing is added to a file of another kind, or to a review that does not read.
    #[test]
    fn nothing_is_added_to_a_file_of_another_kind_or_one_that_does_not_read() {
        for text in [
            "not a review at all\n",
            "{\"rule\":\"r\",\"piece\":[[[0,0],[1,0],[1,1],[0,1]]]}\n",
            "{\"key\":\"x\",\"flag\":\"visited\",\"rule\":\"r\",\"piece\":[[[0,0],[1,0],[1,1],[0,1]]]}\n{\n{}\n",
        ] {
            let (_dir, path) = squares(1);
            let review = review_path(&path);
            std::fs::write(&review, text).unwrap();
            let mut list = Findings::read(&path).unwrap();
            list.choose(0);
            list.flag(0, Flag::Waived, None, None);
            assert_eq!(std::fs::read_to_string(&review).unwrap(), text, "{text}");
            assert!(list.review_error().is_some(), "{text}");
        }
    }
}
