// SPDX-License-Identifier: MIT OR Apache-2.0
//! The Bookmarks panel: a list of views (`docs/view.md`), added to from the window, named, walked
//! and saved, read and written by [`rectilis_index::view::ViewList`] as `rectilis view --add` and
//! `rectilis render --views` read and write it.
//!
//! The entries are held with every path as a file can be opened by, the way
//! [`ViewList::read`](rectilis_index::view::ViewList::read) gives them, and the list makes them
//! relative to its own folder when it is written, so a list opened from one folder and saved to
//! another still names its layouts.
use std::path::{Path, PathBuf};

use eframe::egui;
use rectilis_index::outputs::same_file;
use rectilis_index::view::{ViewEntry, ViewList};

/// The list, where the reader is in it, and the panel's fields.
#[derive(Default)]
pub struct Bookmarks {
    /// The places, in order.
    pub entries: Vec<ViewEntry>,
    /// The entry last gone to, added or chosen.
    pub current: Option<usize>,
    /// The panel is shown.
    pub shown: bool,
    /// The path of the list file, to open or save.
    pub field: String,
    /// What the last open or save did, or why it could not, or why a view could not be added.
    pub notice: Option<String>,
    /// The path field takes the keyboard next frame.
    pub focus: bool,
    /// The list has changed since it was opened or saved.
    pub unsaved: bool,
    /// The reader was told the list is not saved, and the next open or close drops it.
    pub drop_asked: bool,
    /// The file the list was last read from or saved to, and what it held then: Save writes over
    /// that file only while it still holds it, so an entry added there since is not lost.
    pub base: Option<(PathBuf, ViewList)>,
    /// The current entry's name and note, as typed.
    name: String,
    note: String,
}

/// What the panel asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookmarksAction {
    /// Add the view on screen at the end.
    Add,
    /// Go to entry `i`.
    Go(usize),
    /// The entry after the current one, or before it.
    Step(bool),
    /// Name entry `i`.
    Rename(usize, String),
    /// Give entry `i` a note, or none.
    Note(usize, Option<String>),
    /// Move entry `i` one place up (`true`) or down.
    Move(usize, bool),
    /// Delete entry `i`.
    Delete(usize),
    /// Read the list at this path in place of the one held.
    Open(PathBuf),
    /// Write the list held to this path.
    Save(PathBuf),
    /// Close the panel.
    Close,
}

impl Bookmarks {
    /// The list as a document.
    pub fn list(&self) -> ViewList {
        ViewList {
            entries: self.entries.clone(),
        }
    }

    /// Makes entry `i` the current one, with its name and note in the fields.
    pub fn choose(&mut self, i: usize) {
        if let Some(e) = self.entries.get(i) {
            self.current = Some(i);
            self.name = e.name.clone();
            self.note = e.note.clone().unwrap_or_default();
        }
    }

    /// The entry after the current one (`forward`) or before it: the first or the last when none
    /// is current, and the same one at either end.
    pub fn step(&self, forward: bool) -> Option<usize> {
        let last = self.entries.len().checked_sub(1)?;
        Some(match (self.current, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(c), true) => (c + 1).min(last),
            (Some(c), false) => c.saturating_sub(1),
        })
    }

    /// Marks the list as changed since it was saved.
    pub fn changed(&mut self) {
        self.unsaved = true;
        self.drop_asked = false;
    }

    /// Names entry `i`, keeping the name it had when `name` is blank or more than one line.
    pub fn rename(&mut self, i: usize, name: &str) {
        if let Some(e) = self.entries.get_mut(i)
            && let Ok(named) = ViewEntry::checked(name.to_string(), e.note.clone(), e.view.clone())
        {
            *e = named;
            self.changed();
        }
    }

    /// Gives entry `i` a note, or takes it away; one of more than a line is not taken.
    pub fn set_note(&mut self, i: usize, note: Option<&str>) {
        let note = note.filter(|n| !n.is_empty()).map(str::to_string);
        if let Some(e) = self.entries.get_mut(i)
            && let Ok(noted) = ViewEntry::checked(e.name.clone(), note, e.view.clone())
        {
            *e = noted;
            self.changed();
        }
    }

    /// Moves entry `i` one place up or down; the current entry stays the same place.
    pub fn move_entry(&mut self, i: usize, up: bool) {
        let j = if up { i.checked_sub(1) } else { Some(i + 1) };
        let Some(j) = j.filter(|&j| j < self.entries.len() && i < self.entries.len()) else {
            return;
        };
        self.entries.swap(i, j);
        self.changed();
        self.current = self.current.map(|c| match c {
            c if c == i => j,
            c if c == j => i,
            c => c,
        });
    }

    /// Deletes entry `i`. The current entry stays the same place, and none is current when it is
    /// the one deleted.
    pub fn delete(&mut self, i: usize) {
        if i >= self.entries.len() {
            return;
        }
        self.entries.remove(i);
        self.changed();
        self.current = match self.current {
            Some(c) if c == i => None,
            Some(c) if c > i => Some(c - 1),
            c => c,
        };
    }

    /// The panel, along the foot of the window above the status bar.
    pub fn frame() -> egui::Panel {
        egui::Panel::bottom("bookmarks")
            .resizable(true)
            .default_size(180.0)
    }

    /// Shows the panel's contents; `open` names the first layout on screen, so an entry of
    /// another file says which.
    pub fn show(&mut self, ui: &mut egui::Ui, open: Option<&Path>) -> Option<BookmarksAction> {
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            let label = ui.strong(if self.unsaved {
                "Bookmarks (not saved)"
            } else {
                "Bookmarks"
            });
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut self.field)
                        .hint_text("list.views.json")
                        .desired_width((ui.available_width() - 360.0).clamp(120.0, 420.0)),
                )
                .labelled_by(label.id);
            if std::mem::take(&mut self.focus) {
                edit.request_focus();
            }
            let path = PathBuf::from(self.field.trim());
            let named = !self.field.trim().is_empty();
            if ui.add_enabled(named, egui::Button::new("Open")).clicked() {
                action = Some(BookmarksAction::Open(path.clone()));
            }
            let can_save = named && !self.entries.is_empty();
            if ui
                .add_enabled(can_save, egui::Button::new("Save"))
                .clicked()
            {
                action = Some(BookmarksAction::Save(path));
            }
            ui.separator();
            if ui
                .button("Add")
                .on_hover_text("Add the view on screen (M)")
                .clicked()
            {
                action = Some(BookmarksAction::Add);
            }
            let any = !self.entries.is_empty();
            if ui.add_enabled(any, egui::Button::new("Previous")).clicked() {
                action = Some(BookmarksAction::Step(false));
            }
            if ui.add_enabled(any, egui::Button::new("Next")).clicked() {
                action = Some(BookmarksAction::Step(true));
            }
            if ui.button("Close").clicked() {
                action = Some(BookmarksAction::Close);
            }
        });
        if let Some(n) = &self.notice {
            ui.label(n);
        }
        if let Some(c) = self.current.filter(|&c| c < self.entries.len()) {
            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Name");
                if ui
                    .add(egui::TextEdit::singleline(&mut self.name).desired_width(200.0))
                    .labelled_by(label.id)
                    .changed()
                {
                    action = Some(BookmarksAction::Rename(c, self.name.clone()));
                }
                let label = ui.label("Note");
                if ui
                    .add(egui::TextEdit::singleline(&mut self.note).desired_width(320.0))
                    .labelled_by(label.id)
                    .changed()
                {
                    action = Some(BookmarksAction::Note(c, Some(self.note.clone())));
                }
                if ui.add_enabled(c > 0, egui::Button::new("Up")).clicked() {
                    action = Some(BookmarksAction::Move(c, true));
                }
                let below = c + 1 < self.entries.len();
                if ui.add_enabled(below, egui::Button::new("Down")).clicked() {
                    action = Some(BookmarksAction::Move(c, false));
                }
                if ui.button("Delete").clicked() {
                    action = Some(BookmarksAction::Delete(c));
                }
            });
        }
        if self.entries.is_empty() {
            ui.weak(
                "No bookmarks: M adds the view on screen, and Open reads a list `rectilis view \
                 --add` wrote.",
            );
            return action;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, e) in self.entries.iter().enumerate() {
                    let text = row_text(i, e, open);
                    if ui.selectable_label(self.current == Some(i), text).clicked() {
                        action = Some(BookmarksAction::Go(i));
                    }
                }
            });
        action
    }
}

/// One row of the list: its number, its name, its note, and its file's name when that is not the
/// layout on screen.
pub fn row_text(i: usize, e: &ViewEntry, open: Option<&Path>) -> String {
    let mut text = format!("{}  {}", i + 1, e.name);
    if let Some(note) = &e.note {
        text.push_str(" - ");
        text.push_str(note);
    }
    let file = Path::new(&e.view.path);
    if open.is_none_or(|o| !same_file(o, file))
        && let Some(name) = file.file_name()
    {
        text.push_str(&format!("   ({})", name.to_string_lossy()));
    }
    text
}
