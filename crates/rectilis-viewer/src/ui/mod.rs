// SPDX-License-Identifier: MIT OR Apache-2.0
//! The parts of the window: the canvas the layout is drawn on, the status bar, and the panels
//! later tasks fill in.

pub mod bookmarks;
pub mod canvas;
pub mod cells;
pub mod commands;
pub mod findings;
pub mod goto;
pub mod inspect;
pub mod layers;
pub mod measure;
pub mod search;
pub mod status;

use std::sync::Arc;

use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};

/// The viewer's own glyph font: what egui's widgets draw and its bundled fonts lack (today the
/// colour picker's clipboard, U+1F4CB). Under 1 KiB, written by `scripts/make-glyph-font.py`.
const GLYPHS: &[u8] = include_bytes!("../../fonts/rectilis-glyphs.ttf");

/// egui's default fonts with the viewer's glyph font last in each family, so it only fills gaps.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "rectilis-glyphs".to_string(),
        Arc::new(FontData::from_static(GLYPHS)),
    );
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("rectilis-glyphs".to_string());
    }
    ctx.set_fonts(fonts);
}
