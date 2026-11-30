// SPDX-License-Identifier: MIT OR Apache-2.0
//! The status bar: where the pointer is, the scale, what the document is doing, the tiles still
//! loading and the first error. The text is built here from plain values, so it can be checked
//! without a window.
use eframe::egui;
use rectilis_geom::Point;
use rectilis_index::units;

use crate::budget::ViewerBudget;
use crate::document::{BuildStatus, DocState, explain_error};
use crate::scheduler::TileScheduler;

/// What the status bar says, one field per part.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusLine {
    /// The file's name.
    pub file: Option<String>,
    /// The position under the pointer, in dbu and µm, while it is over the canvas.
    pub pointer: Option<String>,
    /// The ruler being drawn, else the last one kept: dx, dy and the length in dbu and µm.
    pub ruler: Option<String>,
    /// The width or the gap the last measure (`W`) found on each layer, or why it found none.
    pub measured: Option<String>,
    /// A mode the canvas is in, such as the ruler, and what to do in it.
    pub mode: Option<String>,
    /// The scale of the view, as a distance per pixel.
    pub scale: String,
    /// The depth shown against the top's own (see [`crate::ui::cells::levels_text`]), while a
    /// layout is open.
    pub levels: Option<String>,
    /// What the document is doing: opening, previewing, building or ready.
    pub document: String,
    /// How many visible tiles have no exact scene yet.
    pub loading: Option<String>,
    /// The first error: a lost GPU, the device's first message, a failed tile, a file that could
    /// not be opened.
    pub error: Option<String>,
    /// Lasting notices about the file or the memory budget. Task 17 adds the budget notices
    /// ("budget too small for this file", "window is large for --memory-budget", "scene never
    /// fits") here.
    pub notices: Vec<String>,
}

impl StatusLine {
    /// Lays the line out in `ui`, left to right; the error and notices come last. It is one line
    /// whatever it holds (what does not fit is cut off), so the canvas does not change size as
    /// the pointer moves.
    pub fn show(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some(file) = &self.file {
                ui.label(file);
                ui.separator();
            }
            ui.label(&self.document);
            ui.separator();
            ui.label(&self.scale);
            if let Some(l) = &self.levels {
                ui.separator();
                ui.label(l);
            }
            if let Some(p) = &self.pointer {
                ui.separator();
                ui.label(p);
            }
            if let Some(m) = &self.mode {
                ui.separator();
                ui.colored_label(ui.visuals().warn_fg_color, m);
            }
            if let Some(r) = &self.ruler {
                ui.separator();
                ui.label(r);
            }
            if let Some(m) = &self.measured {
                ui.separator();
                ui.label(m);
            }
            if let Some(l) = &self.loading {
                ui.separator();
                ui.label(l);
            }
            for n in &self.notices {
                ui.separator();
                ui.label(n);
            }
            if let Some(e) = &self.error {
                ui.separator();
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
        });
    }
}

/// `n` with a comma between each group of three digits: `2,830`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A budget a notice suggests: `bytes` rounded up to a whole MiB, as the number the flag takes
/// and in GiB.
fn budget_text(bytes: u64) -> String {
    let mib = bytes.div_ceil(1 << 20).saturating_mul(1 << 20);
    format!("{mib} ({:.1} GiB)", mib as f64 / f64::from(1u32 << 30))
}

/// The status notice when one tile query and its scene cannot fit the queries share even alone
/// ([`TileScheduler::memory_short`](crate::scheduler::TileScheduler::memory_short) is `share`):
/// the queries share is an eighth of `--memory-budget`.
pub fn budget_notice(share: u64) -> String {
    format!(
        "budget too small for this file: needs about --memory-budget {}",
        budget_text(share.saturating_mul(8))
    )
}

/// The status notice when the window's target and frame buffers leave the scenes less than their
/// part of the GPU share: `share` is the GPU share that would hold them, an eighth of
/// `--memory-budget`.
pub fn window_notice(share: u64) -> String {
    format!(
        "window is large for --memory-budget; raise it to about {}",
        budget_text(share.saturating_mul(8))
    )
}

/// The lasting status notice when `n` scenes can never be put on the GPU, even alone.
pub fn never_fits_notice(n: usize) -> String {
    let tiles = if n == 1 {
        "1 tile".to_string()
    } else {
        format!("{} tiles", grouped(n as u64))
    };
    format!(
        "{tiles} cannot fit the GPU memory --memory-budget allows, even alone, and stay blank; \
         raise --memory-budget"
    )
}

/// The GPU share at which a window whose renderer holds `gpu_bytes` in all, `scene_bytes` of it
/// scenes, is within its share with the scenes given their whole part: at least what it holds,
/// and enough that the target and frame buffers leave the scenes the quarter they are promised.
pub fn gpu_share_wanted(gpu_bytes: u64, scene_bytes: u64) -> u64 {
    let fixed = gpu_bytes.saturating_sub(scene_bytes);
    gpu_bytes.max(fixed.saturating_mul(4).div_ceil(3))
}

/// The status text of the tile scheduler's last failure: a query's own error said in terms of
/// `--memory-budget` (the tile queries have the queries share of `budget`), else its message.
pub fn tile_failure_text(scheduler: &TileScheduler, budget: &ViewerBudget) -> Option<String> {
    match scheduler.last_error() {
        Some(e) => Some(explain_error(&e, budget.queries, budget.total)),
        None => scheduler.last_failure(),
    }
}

/// The pointer's position: `x 1234 dbu = 1.234 µm   y -5 dbu = -0.005 µm`, the micrometres to
/// three decimals.
pub fn pointer_text(p: Point, metres_per_dbu: f64) -> String {
    let um = |v: i64| units::um_text(v as f64, metres_per_dbu);
    format!("x {} dbu = {}   y {} dbu = {}", p.x, um(p.x), p.y, um(p.y))
}

/// The scale: dbu per physical pixel, and micrometres per pixel when the units are known.
pub fn scale_text(dbu_per_px: f64, metres_per_dbu: Option<f64>) -> String {
    let dbu = significant(dbu_per_px);
    match metres_per_dbu {
        Some(m) if m.is_finite() && m > 0.0 => {
            format!(
                "{dbu} dbu/px = {} µm/px",
                significant(units::um(dbu_per_px, m))
            )
        }
        _ => format!("{dbu} dbu/px"),
    }
}

/// Four significant digits, without trailing zeros.
fn significant(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return format!("{v}");
    }
    let magnitude = v.abs().log10().floor() as i32;
    let decimals = (3 - magnitude).clamp(0, 12) as usize;
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// What the document is doing: `Opening`, `Indexing: Tiles 45 %`, `Preview: 812 of 2,830
/// cells`, `waiting for another process`, `Indexed`, or that the build failed.
pub fn document_text(state: &DocState) -> String {
    match state {
        DocState::Opening => "Opening".to_string(),
        DocState::Preview(s) => building_text(s),
        DocState::Ready => "Indexed".to_string(),
        DocState::Failed { preview: true, .. } => {
            "The index could not be built; showing the preview".to_string()
        }
        DocState::Failed { preview: false, .. } => "The index could not be built".to_string(),
    }
}

fn building_text(s: &BuildStatus) -> String {
    let mut parts = Vec::new();
    if s.waiting_for_lock {
        parts.push("waiting for another process".to_string());
    } else if let Some(phase) = s.phase {
        if s.total > 0 {
            let pct = (u128::from(s.done.min(s.total)) * 100 / u128::from(s.total)) as u64;
            parts.push(format!("Indexing: {phase:?} {pct} %"));
        } else {
            parts.push(format!("Indexing: {phase:?}"));
        }
    } else {
        parts.push("Indexing".to_string());
    }
    if let Some(p) = &s.prepass
        && p.total > 0
    {
        parts.push(format!(
            "Preview: {} of {} cells",
            grouped(u64::from(p.decoded)),
            grouped(u64::from(p.total))
        ));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rectilis_index::build::Phase;
    use rectilis_index::skeleton::PrepassProgress;

    #[test]
    fn numbers_are_grouped() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(812), "812");
        assert_eq!(grouped(2830), "2,830");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(grouped(u64::MAX), "18,446,744,073,709,551,615");
    }

    #[test]
    fn the_build_is_described() {
        let s = BuildStatus {
            phase: Some(Phase::Tiles),
            done: 45,
            total: 100,
            waiting_for_lock: false,
            prepass: Some(PrepassProgress {
                decoded: 812,
                skipped: 0,
                total: 2830,
                bytes: 0,
            }),
        };
        assert_eq!(
            document_text(&DocState::Preview(s.clone())),
            "Indexing: Tiles 45 % · Preview: 812 of 2,830 cells"
        );
        let waiting = BuildStatus {
            waiting_for_lock: true,
            prepass: None,
            ..s
        };
        assert_eq!(
            document_text(&DocState::Preview(waiting)),
            "waiting for another process"
        );
        assert_eq!(document_text(&DocState::Ready), "Indexed");
    }

    #[test]
    fn positions_and_scales_read_well() {
        assert_eq!(
            pointer_text(Point::new(1234, -5), 1e-9),
            "x 1234 dbu = 1.234 µm   y -5 dbu = -0.005 µm"
        );
        assert_eq!(scale_text(12.5, Some(1e-9)), "12.5 dbu/px = 0.0125 µm/px");
        assert_eq!(scale_text(1.0 / 1024.0, None), "0.0009766 dbu/px");
        assert_eq!(
            scale_text(72_057_594_037_927_936.0, None),
            "72057594037927936 dbu/px"
        );
    }
}
