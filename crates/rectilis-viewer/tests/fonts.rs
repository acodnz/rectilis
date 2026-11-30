// SPDX-License-Identifier: MIT OR Apache-2.0
//! The viewer's fonts draw every glyph egui's own widgets ask for.

use eframe::egui::{Context, FontFamily, FontId, RawInput};

/// egui's colour picker labels its copy button with U+1F4CB (clipboard), which none of egui's
/// bundled fonts carry, so without the viewer's own font the button is a box.
#[test]
fn colour_picker_copy_glyph_is_drawable() {
    let ctx = Context::default();
    rectilis_viewer::ui::install_fonts(&ctx);
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        let id = FontId::new(14.0, family.clone());
        assert!(
            ctx.fonts_mut(|f| f.has_glyph(&id, '\u{1F4CB}')),
            "no clipboard glyph in {family:?}"
        );
    }
}

/// Without the viewer's font the glyph is missing, which is what the test above guards against.
#[test]
fn bundled_fonts_lack_the_copy_glyph() {
    let ctx = Context::default();
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    let id = FontId::proportional(14.0);
    assert!(!ctx.fonts_mut(|f| f.has_glyph(&id, '\u{1F4CB}')));
}

/// What `name_fits` gives a character of a name is no more than the labels' font takes for it,
/// alone or beside another, and its line is no taller than the font's: so a name it refuses could
/// not have fitted.
#[test]
fn a_name_is_given_no_more_room_than_the_font_takes() {
    use eframe::egui::Color32;
    use rectilis_viewer::scene::{NAME_LINE_PX, NAME_MIN_CHAR_PX};
    use rectilis_viewer::ui::measure::LABEL_FONT_PT;

    let ctx = Context::default();
    rectilis_viewer::ui::install_fonts(&ctx);
    ctx.run_ui(RawInput::default(), |_| {})
        .textures_delta
        .clear();
    let id = FontId::proportional(LABEL_FONT_PT);
    let size = |s: String| {
        let v = ctx.fonts_mut(|f| f.layout_no_wrap(s, id.clone(), Color32::WHITE).size());
        (f64::from(v.x), f64::from(v.y))
    };
    for a in ' '..='~' {
        let (w, h) = size(a.to_string());
        assert!(w >= NAME_MIN_CHAR_PX, "{a:?} is {w} wide");
        assert!(h >= NAME_LINE_PX, "{a:?} is {h} high");
        for b in ' '..='~' {
            let (w, _) = size(format!("{a}{b}"));
            assert!(w >= 2.0 * NAME_MIN_CHAR_PX, "{a:?}{b:?} is {w} wide");
        }
    }
}
