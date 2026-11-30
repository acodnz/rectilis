// SPDX-License-Identifier: MIT OR Apache-2.0
//! The window's commands, in one table: the menu bar lists them with their keys, and the help
//! window lists them again with the mouse gestures, so what the menus say and what the help says
//! cannot drift apart. The keys themselves are read where the canvas reads its input; a test
//! presses each command's key and checks it does what the menu item does.

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers};

/// The menus of the menu bar, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    /// Opening, reloading and closing a file.
    File,
    /// What is drawn and how far in.
    View,
    /// The ruler, the panels and the findings.
    Tools,
    /// The keys and mouse window.
    Help,
}

impl Menu {
    /// Every menu, in the order the bar shows them.
    pub const ALL: [Menu; 4] = [Menu::File, Menu::View, Menu::Tools, Menu::Help];

    /// What the menu is called in the bar.
    pub fn title(self) -> &'static str {
        match self {
            Menu::File => "File",
            Menu::View => "View",
            Menu::Tools => "Tools",
            Menu::Help => "Help",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Everything the window can be asked to do. One table, so the menus, the help window
/// and the keys cannot drift apart.
pub enum Command {
    /// Choose a file to open.
    Open,
    /// Read the open file again.
    Reload,
    /// Close the open file.
    Close,
    /// Save the view beside the layout, as a view document.
    SaveView,
    /// Copy the view, as a view document, to the clipboard.
    CopyView,
    /// Show the findings panel, with the keyboard in its path field.
    OpenFindings,
    /// Put the keyboard in the file field, to open a second layout to compare the first against.
    OpenAgainst,
    /// Show the Bookmarks panel, with the keyboard in its path field, to open a list of views.
    OpenBookmarks,
    /// Save the bookmarks as a list of views: to the panel's path, else beside the layout.
    SaveBookmarks,
    /// Fit the top cell in the window.
    Fit,
    /// Zoom in one step.
    ZoomIn,
    /// Zoom out one step.
    ZoomOut,
    /// Draw the top cell's own shapes only.
    DepthTop,
    /// Go one level deeper.
    DepthDeeper,
    /// Come one level back.
    DepthShallower,
    /// Draw every level.
    DepthAll,
    /// Put the keyboard in the Go to field.
    GoTo,
    /// Look into the placement inspected: it is drawn in full and the rest dimmed.
    LookInto,
    /// Look out one level: the placement above the one looked into, or the whole top.
    LookOut,
    /// Hide the cell of the shape or placement inspected, and everything below it.
    HideCell,
    /// Show every cell hidden again.
    ShowCells,
    /// Go back to the view before.
    Back,
    /// Go forward again, after going back.
    Forward,
    /// Show or hide a grid, which rulers snap to.
    Grid,
    /// Show or hide the cells panel.
    CellsPanel,
    /// Show the other of two layouts open, at the same place.
    OtherLayout,
    /// Show two layouts open both at once, each side of their difference in its own colour, or
    /// one at a time.
    BothLayouts,
    /// Start measuring.
    Ruler,
    /// Remove every ruler.
    ClearRulers,
    /// Measure the width or the gap at the pointer on each layer shown.
    MeasureHere,
    /// Choose the next finding in the findings panel.
    NextFinding,
    /// Choose the finding before it.
    PreviousFinding,
    /// Add the view on screen to the bookmarks.
    AddBookmark,
    /// Go to the next bookmark.
    NextBookmark,
    /// Go to the bookmark before it.
    PreviousBookmark,
    /// Show or hide the Bookmarks panel.
    BookmarksPanel,
    /// Show the keys and mouse window.
    Shortcuts,
}

/// How a command's key is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keys {
    /// A key with Cmd (Ctrl elsewhere), written `⌘=` on macOS and `Ctrl+=` elsewhere.
    Shortcut(KeyboardShortcut),
    /// A plain key, written as it is typed.
    Plain(&'static str),
}

impl Command {
    /// Every command, in the order the menus and the help window list them.
    pub const ALL: [Command; 37] = [
        Command::Open,
        Command::Reload,
        Command::Close,
        Command::SaveView,
        Command::CopyView,
        Command::OpenFindings,
        Command::OpenAgainst,
        Command::OpenBookmarks,
        Command::SaveBookmarks,
        Command::Fit,
        Command::ZoomIn,
        Command::ZoomOut,
        Command::DepthTop,
        Command::DepthDeeper,
        Command::DepthShallower,
        Command::DepthAll,
        Command::GoTo,
        Command::LookInto,
        Command::LookOut,
        Command::HideCell,
        Command::ShowCells,
        Command::Back,
        Command::Forward,
        Command::Grid,
        Command::CellsPanel,
        Command::OtherLayout,
        Command::BothLayouts,
        Command::Ruler,
        Command::ClearRulers,
        Command::MeasureHere,
        Command::NextFinding,
        Command::PreviousFinding,
        Command::AddBookmark,
        Command::NextBookmark,
        Command::PreviousBookmark,
        Command::BookmarksPanel,
        Command::Shortcuts,
    ];

    /// Which menu it sits in.
    pub fn menu(self) -> Menu {
        match self {
            Command::Open
            | Command::Reload
            | Command::Close
            | Command::SaveView
            | Command::CopyView
            | Command::OpenFindings
            | Command::OpenAgainst
            | Command::OpenBookmarks
            | Command::SaveBookmarks => Menu::File,
            Command::Fit
            | Command::ZoomIn
            | Command::ZoomOut
            | Command::DepthTop
            | Command::DepthDeeper
            | Command::DepthShallower
            | Command::DepthAll
            | Command::GoTo
            | Command::LookInto
            | Command::LookOut
            | Command::HideCell
            | Command::ShowCells
            | Command::Back
            | Command::Forward
            | Command::Grid
            | Command::CellsPanel
            | Command::OtherLayout
            | Command::BothLayouts => Menu::View,
            Command::Ruler
            | Command::ClearRulers
            | Command::MeasureHere
            | Command::NextFinding
            | Command::PreviousFinding
            | Command::AddBookmark
            | Command::NextBookmark
            | Command::PreviousBookmark
            | Command::BookmarksPanel => Menu::Tools,
            Command::Shortcuts => Menu::Help,
        }
    }

    /// What the menu item and the help window call it.
    pub fn label(self) -> &'static str {
        match self {
            Command::Open => "Open…",
            Command::Reload => "Reload",
            Command::Close => "Close",
            Command::SaveView => "Save view",
            Command::CopyView => "Copy view",
            Command::OpenFindings => "Open findings…",
            Command::OpenAgainst => "Compare against…",
            Command::OpenBookmarks => "Open bookmarks…",
            Command::SaveBookmarks => "Save bookmarks",
            Command::Fit => "Fit the top cell",
            Command::ZoomIn => "Zoom in",
            Command::ZoomOut => "Zoom out",
            Command::DepthTop => "Depth: top only",
            Command::DepthDeeper => "Depth: one level deeper",
            Command::DepthShallower => "Depth: one level shallower",
            Command::DepthAll => "Depth: every level",
            Command::GoTo => "Go to…",
            Command::LookInto => "Look into the placement",
            Command::LookOut => "Look out one level",
            Command::HideCell => "Hide the cell",
            Command::ShowCells => "Show every cell",
            Command::Back => "Back",
            Command::Forward => "Forward",
            Command::Grid => "Grid",
            Command::CellsPanel => "Cells panel",
            Command::OtherLayout => "Show the other layout",
            Command::BothLayouts => "Both layouts at once",
            Command::Ruler => "Ruler",
            Command::ClearRulers => "Clear rulers",
            Command::MeasureHere => "Width or gap here",
            Command::NextFinding => "Next finding",
            Command::PreviousFinding => "Previous finding",
            Command::AddBookmark => "Add bookmark",
            Command::NextBookmark => "Next bookmark",
            Command::PreviousBookmark => "Previous bookmark",
            Command::BookmarksPanel => "Bookmarks panel",
            Command::Shortcuts => "Keys and mouse…",
        }
    }

    /// The key that runs it, or `None` for a command the menu alone offers.
    pub fn keys(self) -> Option<Keys> {
        let cmd = |key| Keys::Shortcut(KeyboardShortcut::new(Modifiers::COMMAND, key));
        Some(match self {
            Command::Open => cmd(Key::O),
            Command::Reload
            | Command::Close
            | Command::SaveView
            | Command::CopyView
            | Command::OpenFindings
            | Command::OpenAgainst
            | Command::OpenBookmarks
            | Command::SaveBookmarks
            | Command::BookmarksPanel
            | Command::ShowCells
            | Command::CellsPanel => return None,
            Command::LookInto => Keys::Plain("E"),
            Command::LookOut => Keys::Plain("U"),
            Command::HideCell => Keys::Plain("H"),
            Command::Back => cmd(Key::OpenBracket),
            Command::Forward => cmd(Key::CloseBracket),
            Command::Grid => Keys::Plain("#"),
            Command::Fit => Keys::Plain("F"),
            Command::ZoomIn => cmd(Key::Equals),
            Command::ZoomOut => cmd(Key::Minus),
            Command::DepthTop => Keys::Plain("0"),
            Command::DepthDeeper => Keys::Plain("="),
            Command::DepthShallower => Keys::Plain("-"),
            Command::DepthAll => Keys::Plain("*"),
            Command::GoTo => Keys::Plain("G"),
            Command::OtherLayout => Keys::Plain("B"),
            Command::BothLayouts => Keys::Plain("D"),
            Command::Ruler => Keys::Plain("R"),
            Command::ClearRulers => Keys::Plain("Esc"),
            Command::MeasureHere => Keys::Plain("W"),
            Command::NextFinding => Keys::Plain("N"),
            Command::PreviousFinding => Keys::Plain("P"),
            Command::AddBookmark => Keys::Plain("M"),
            Command::NextBookmark => Keys::Plain("]"),
            Command::PreviousBookmark => Keys::Plain("["),
            Command::Shortcuts => Keys::Plain("?"),
        })
    }

    /// The key written for the menu and the help window.
    pub fn keys_text(self, ctx: &egui::Context) -> Option<String> {
        self.keys().map(|k| match k {
            Keys::Shortcut(s) => {
                // `⌘=` on macOS, `Ctrl+=` elsewhere: the key's symbol, not its name ("Equals").
                let command = if ctx.os() == egui::os::OperatingSystem::Mac {
                    "⌘"
                } else {
                    "Ctrl+"
                };
                debug_assert_eq!(s.modifiers, Modifiers::COMMAND);
                format!("{command}{}", s.logical_key.symbol_or_name())
            }
            Keys::Plain(s) => s.to_string(),
        })
    }
}

/// The mouse gestures and the keys no menu item has, for the help window.
pub const GESTURES: [(&str, &str); 9] = [
    ("Drag", "Pan"),
    (
        "Click",
        "Inspect the shape or placement under the pointer; Esc lets it go",
    ),
    ("Scroll or pinch", "Zoom about the pointer"),
    (
        "Right-drag, or Option-drag",
        "Zoom box: down-right zooms in to it, up-left zooms out by as much",
    ),
    ("Arrow keys", "Pan a quarter of the window"),
    ("Home", "Fit the top cell"),
    ("1 – 9", "Depth: that many levels"),
    (
        "Drag, with the ruler on",
        "Measure, snapped to vertices and edges",
    ),
    ("Shift, while measuring", "Measure without snapping"),
];
