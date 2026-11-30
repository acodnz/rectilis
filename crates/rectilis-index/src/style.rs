// SPDX-License-Identifier: MIT OR Apache-2.0
//! How layers are coloured and blended by default. `rectilis render` and the viewer both draw from
//! these values, so a viewer tile and a rendered picture agree; the golden images (Task 14) hold
//! the two to each other. Coverage is defined here, too, so `rectilis render` and the viewer draw a
//! summary the same strength; the goldens check it, they no longer define it.

use rectilis_geom::{Point, Rect};

use crate::query::{CellBox, Cut, Density};

pub mod layer_file;
mod look;

pub use look::{
    BUILTIN_STIPPLES, CustomLine, CustomStipple, LayerLook, LayerStyle, LayerStyles, LayerTable,
    LineStyle, LineStyleId, MAX_FRAME_WIDTH, MAX_LINE_LENGTH, MAX_STIPPLE_SIDE, Node, PlacedLook,
    Stipple, StippleId, StyleChange, Tab, UserStyles, builtin_line, builtin_stipple,
};

/// The colour a picture is drawn on when nothing names another: by `rectilis render` without
/// `--background`, and by the viewer.
pub const BACKGROUND: [u8; 3] = [0, 0, 0];

/// A colour as text, `#rrggbb` in lower case: the form a view document and a layer properties
/// file both write.
pub fn colour_text([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// `#rrggbb` in either case, as [`colour_text`] writes it; anything else is refused, naming the
/// text.
pub fn parse_colour(text: &str) -> Result<[u8; 3], String> {
    let hex = text
        .strip_prefix('#')
        .filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("colour `{text}` is not `#rrggbb`"))?;
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|e| e.to_string());
    Ok([byte(0)?, byte(2)?, byte(4)?])
}

/// Fill strength of a polygon, and of a summary at full coverage.
pub const FILL_ALPHA: f32 = 0.6;

/// The least strength a `CellBox` is drawn at, so a sparse array still shows.
pub const MIN_CELLBOX_ALPHA: f32 = 0.15;

/// The colour of a `CellBox`, which carries no layer.
pub const NEUTRAL: [u8; 3] = [0x90, 0x90, 0x90];

/// The colour of a `CellBox` the user's own depth closed (ADR 0003). Cooler than `NEUTRAL` and
/// also lighter: hue alone is not a channel every reader has, so the two are told apart in
/// greyscale as well, which `a_depth_cut_differs_from_neutral_in_lightness_as_well_as_hue`
/// measures. Unsaturated, so it does not read as one of the layer colours.
pub const DEPTH_CUT: [u8; 3] = [0xbc, 0xcc, 0xe0];

/// The strength a depth cut is drawn at, as a coverage. It is flat, not the box's own coverage:
/// what a key press closed is a choice and not a density, and shading it like a summary is what
/// made the two indistinguishable (ADR 0003). It is the floor a sparse array already gets, light
/// enough that the shapes the top cell draws itself stay readable beneath it, with the outline
/// carrying the edge.
pub const DEPTH_CUT_COVERAGE: f32 = MIN_CELLBOX_ALPHA / FILL_ALPHA;

/// The colour a finding of a check is outlined in, by `rectilis render --annotate` and by the
/// viewer's findings panel. Pure red at full strength: no layer colour is, since a layer is drawn
/// at `FILL_ALPHA`, and none of the viewer's other marks is either.
pub const FINDING: [u8; 3] = [0xff, 0x00, 0x00];

/// The colour of what only the first of two layouts covers - what the second removed - when both
/// are shown at once. Orange against the blue of [`SECOND_ONLY`]: the pair a reader who cannot
/// tell red from green still tells apart, and orange is the lighter by a third, so a picture
/// printed in grey keeps them apart as well. Neither is [`FINDING`]'s red.
pub const FIRST_ONLY: [u8; 3] = [0xe6, 0x9f, 0x00];

/// The colour of what only the second of two layouts covers - what it added. See [`FIRST_ONLY`].
pub const SECOND_ONLY: [u8; 3] = [0x00, 0x72, 0xb2];

/// How far the layout is taken towards the background when two are shown at once, so what the
/// two share is there to read the change against and does not compete with it.
pub const SHARED_DIM: f32 = 0.7;

/// A grid of points `step` database units apart through `origin`: drawn by a client that shows
/// it, and what a point is snapped to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    /// The distance between grid lines, in database units; never 0.
    pub step: u64,
    /// A point on the grid.
    pub origin: Point,
}

impl Grid {
    /// The grid point nearest `p`, a half step rounded away from the origin's side below.
    pub fn snap(&self, p: Point) -> Point {
        let near = |v: i64, o: i64| {
            let step = i128::from(self.step);
            let d = i128::from(v) - i128::from(o);
            let k = (2 * d + step).div_euclid(2 * step);
            (i128::from(o) + k * step).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
        };
        Point::new(near(p.x, self.origin.x), near(p.y, self.origin.y))
    }

    /// The grid's lines across `lo..=hi` on one axis whose origin is `origin`, in order; `None`
    /// when there are more than `most`, which is a grid too fine to draw.
    pub fn lines(&self, origin: i64, lo: i64, hi: i64, most: usize) -> Option<Vec<i64>> {
        let step = i128::from(self.step);
        let first = (i128::from(lo) - i128::from(origin)).div_euclid(step)
            + i128::from((i128::from(lo) - i128::from(origin)).rem_euclid(step) != 0);
        let last = (i128::from(hi) - i128::from(origin)).div_euclid(step);
        if last < first {
            return Some(Vec::new());
        }
        if last - first >= most as i128 {
            return None;
        }
        Some(
            (first..=last)
                .map(|k| (i128::from(origin) + k * step) as i64)
                .collect(),
        )
    }
}

/// How far what surrounds the cell looked into is taken towards the background (a view's
/// `context`), so the cell stands out in full colour against the rest of the layout. Laid over the
/// finished picture of the rest, before the cell is drawn: `rectilis render` takes every pixel this
/// far, and the viewer draws the rest's tiles with every colour taken this far, which comes to the
/// same picture, since each layer is laid over the one below at a fixed strength.
pub const CONTEXT_DIM: f32 = 0.7;

/// The colour a grid's lines are drawn in.
pub const GRID: [u8; 3] = [0x80, 0x80, 0x80];

/// The strength a grid's lines are drawn at, over the layout.
pub const GRID_ALPHA: f32 = 0.35;

/// Grid lines closer than this many pixels are not drawn: a grid that fine is a grey wash, and
/// would cost a line a pixel.
pub const GRID_MIN_PX: f64 = 8.0;

/// The grid's lines across `window` at `px_per_dbu` pixels a database unit, in database units:
/// the vertical lines' x and the horizontal lines' y. `None` when the lines would be under
/// [`GRID_MIN_PX`] apart, which is a grid not drawn. `rectilis render` and the viewer both draw
/// these lines.
pub fn grid_lines(grid: &Grid, window: Rect, px_per_dbu: f64) -> Option<(Vec<i64>, Vec<i64>)> {
    let apart = grid.step as f64 * px_per_dbu;
    if apart.is_nan() || apart < GRID_MIN_PX {
        return None;
    }
    // Lines at least `GRID_MIN_PX` apart over a window of at most 32,768 pixels a side.
    let most = 1 << 13;
    let xs = grid.lines(grid.origin.x, window.min.x, window.max.x, most)?;
    let ys = grid.lines(grid.origin.y, window.min.y, window.max.y, most)?;
    Some((xs, ys))
}

/// The strength a part of the difference is filled at when two are shown at once; its outline is
/// drawn at full strength in the same colour.
pub const SIDE_FILL_ALPHA: f32 = 0.75;

/// The pixels a filled part of the difference covers on one axis, from `a` to `b` in pixels from
/// the picture's edge, as a half-open range: those whose centres lie between the two, or, when no
/// centre does, the one pixel nearest the middle, so a part narrower than a pixel is still
/// coloured. `rectilis render` and the viewer both fill by it.
pub fn pixel_span(a: f64, b: f64) -> (i64, i64) {
    let (lo, hi) = (a.min(b), a.max(b));
    let (first, end) = ((lo - 0.5).ceil() as i64, (hi - 0.5).ceil() as i64);
    if end > first {
        (first, end)
    } else {
        let mid = ((lo + hi) / 2.0).floor() as i64;
        (mid, mid + 1)
    }
}

/// `alpha` as the byte a colour carries it in, which is the strength both surfaces blend by: the
/// viewer hands the GPU a colour of four bytes, so `rectilis render` blends by the same byte
/// rather than by `alpha` itself.
pub fn alpha_byte(alpha: f32) -> u8 {
    (alpha.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A finding's piece whose box is under this many pixels on its longer side is boxed as well, so
/// a violation the picture is too coarse to show is still found by eye.
pub const MARK_PX: f64 = 4.0;

/// The side of that box, in pixels: odd, so it is centred on a pixel.
pub const MARK_SIDE: i64 = 9;

/// The pixels an edge of a finding's outline from `a` to `b` is drawn on, in pixels from the
/// picture's top left with y down, as the half-open columns and rows `[x0, y0, x1, y1]`: one row
/// or column, the one just inside the piece. A ring runs with the piece on its left as the layout
/// lies (counter-clockwise, a hole clockwise), so an edge going up the picture is a right side
/// and one going right is a bottom side. `None` for an edge neither horizontal nor vertical.
/// `rectilis render` and the viewer both outline by it, so two pieces that touch keep their own
/// outlines on their own sides.
pub fn edge_pixels(a: [f64; 2], b: [f64; 2]) -> Option<[i64; 4]> {
    let along = |p: f64, q: f64| (p.min(q).floor() as i64, p.max(q).ceil() as i64);
    if a[0] == b[0] {
        let col = if b[1] < a[1] {
            a[0].ceil() - 1.0
        } else {
            a[0].floor()
        } as i64;
        let (top, bottom) = along(a[1], b[1]);
        Some([col, top, col + 1, bottom])
    } else if a[1] == b[1] {
        let row = if b[0] > a[0] {
            a[1].ceil() - 1.0
        } else {
            a[1].floor()
        } as i64;
        let (left, right) = along(a[0], b[0]);
        Some([left, row, right, row + 1])
    } else {
        None
    }
}

/// The box a finding's piece is marked with when the picture is too coarse to show it, from the
/// corners of its box in pixels (`min` top left, `max` bottom right): `[left, top, right,
/// bottom]`, each side a row or column of pixels drawn from end to end inclusive, [`MARK_SIDE`]
/// across and centred on the piece. `None` when the piece spans [`MARK_PX`] or more.
pub fn mark_box(min: [f64; 2], max: [f64; 2]) -> Option<[i64; 4]> {
    if (max[0] - min[0]).max(max[1] - min[1]) >= MARK_PX {
        return None;
    }
    let (cx, cy) = (
        ((min[0] + max[0]) / 2.0).floor() as i64,
        ((min[1] + max[1]) / 2.0).floor() as i64,
    );
    let half = MARK_SIDE / 2;
    Some([cx - half, cy - half, cx + half, cy + half])
}

/// Added to a bound of an outline before it is rounded to a pixel ([`frame_pixels`]). A bound is a
/// whole number of sixteenths of a pixel when the edge is on the eighth-of-a-pixel grid the viewer
/// draws on, so with this it is never exactly halfway and a rounding error of either surface
/// cannot move it.
pub const FRAME_BIAS: f64 = 1.0 / 32.0;

/// The pixels the outline of a layer `width` pixels wide covers along the edge from `a` to `b`, in
/// pixels from the picture's top left: `[x0, y0, x1, y1]`, half-open. The band is `width` across,
/// centred on the edge, and runs on by half the width past each end, so two edges meet at a square
/// corner; each of its bounds is rounded to the nearest pixel edge (after [`FRAME_BIAS`]), so it
/// covers whole pixels and a multisampled and an area-sampled picture draw the same ones. `None`
/// for an edge neither horizontal nor vertical, or of no length. `rectilis render` and the
/// viewer's outline shader both draw by it.
pub fn frame_pixels(a: [f64; 2], b: [f64; 2], width: u32) -> Option<[i64; 4]> {
    let half = f64::from(width.max(1)) / 2.0;
    let snap = |v: f64| (v + 0.5 + FRAME_BIAS).floor() as i64;
    let (lo, hi) = (
        [a[0].min(b[0]), a[1].min(b[1])],
        [a[0].max(b[0]), a[1].max(b[1])],
    );
    if a == b || (a[0] != b[0] && a[1] != b[1]) {
        return None;
    }
    Some([
        snap(lo[0] - half),
        snap(lo[1] - half),
        snap(hi[0] + half),
        snap(hi[1] + half),
    ])
}

/// How many steps a pixel is cut into when an outline's ends are placed ([`frame_end`]): an
/// eighth of a pixel, as the viewer's scenes place a fill's corners.
pub const FRAME_STEP: f64 = 8.0;

/// `v`, a coordinate in pixels of the picture from its top left, placed on the nearest
/// [`FRAME_STEP`]th of a pixel (halves up). An outline's ends are placed so before
/// [`frame_pixels`] rounds its band: a bound is then a whole number of sixteenths and
/// [`FRAME_BIAS`] keeps it off a halfway point. `rectilis render` places them in its picture's
/// pixels, and the viewer's outline shader in its target's, by this formula.
pub fn frame_end(v: f64) -> f64 {
    (v * FRAME_STEP + 0.5).floor() / FRAME_STEP
}

/// Whether the edge from `p` to `q` of a polygon cut to `clip` lies along `clip`'s border: the
/// cut made it, and it is not one of the polygon's own.
pub fn along_cut(p: Point, q: Point, clip: &Rect) -> bool {
    (p.x == q.x && (p.x == clip.min.x || p.x == clip.max.x))
        || (p.y == q.y && (p.y == clip.min.y || p.y == clip.max.y))
}

/// The edges of `cut`, a polygon cut to `clip`, that its outline draws, in order: every edge but
/// one of no length and one the cut made ([`along_cut`]). `rectilis render` cuts a polygon to a
/// little more than its picture and the viewer to a little more than its tile; both outline what
/// this gives, so the border of what each cut to is never drawn.
pub fn outline_edges<'a>(
    cut: &'a [Point],
    clip: &'a Rect,
) -> impl Iterator<Item = (Point, Point)> + 'a {
    let n = cut.len();
    (0..n)
        .map(move |i| (cut[i], cut[(i + 1) % n]))
        .filter(move |&(p, q)| p != q && !along_cut(p, q, clip))
}

/// How far an outline `width` pixels wide reaches past the edge it is drawn on, in whole pixels,
/// its rounding included: what a part of a picture must take in beyond what it shows, so that the
/// outline of a polygon outside it, or cut at its border, still lands whole. Never less than one.
pub fn frame_reach(width: u32) -> u32 {
    width.clamp(1, MAX_FRAME_WIDTH).div_ceil(2) + 1
}

/// A polygon whose box is shorter than this many pixels of the picture on its longer side is
/// drawn without its outline, by `rectilis render` and the viewer alike. Under it an outline of a
/// pixel on each side leaves at most two pixels of fill, so the shape reads as its outline's
/// colour, and an array of such copies as a sheet of it; the outline adds nothing a reader can
/// use, and drawing the edges of every copy is most of the cost of drawing a dense array.
pub const OUTLINE_MIN_PX: f64 = 4.0;

/// How far under [`OUTLINE_MIN_PX`] a box still counts as reaching it: a box of exactly that size,
/// as a layout at a zoom of a power of two gives, stays on one side of the rule whatever rounding
/// either surface's arithmetic (the viewer's is `f32`) does.
pub const OUTLINE_MIN_SLACK: f64 = 1.0 / 1024.0;

/// Whether a polygon whose box is `longer` pixels of the picture on its longer side is outlined
/// ([`OUTLINE_MIN_PX`]). The box is the whole polygon's, before any cut to a part of the picture.
pub fn outline_shown(longer: f64) -> bool {
    longer >= OUTLINE_MIN_PX - OUTLINE_MIN_SLACK
}

/// The band an outline `width` pixels wide covers along an edge from `a` to `b` that is neither
/// horizontal nor vertical: the edge run on by half the width past each end, as an axis-aligned
/// edge's band is ([`frame_pixels`]), so the two meet at a square corner. The band is `width`
/// across, centred on the line through the returned ends, and stops square at each. `None` for
/// an edge of no length.
pub fn slanted_band(a: [f64; 2], b: [f64; 2], width: u32) -> Option<([f64; 2], [f64; 2])> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len = d[0].hypot(d[1]);
    if len == 0.0 {
        return None;
    }
    let half = f64::from(width.max(1)) / 2.0;
    let t = [d[0] / len * half, d[1] / len * half];
    Some(([a[0] - t[0], a[1] - t[1]], [b[0] + t[0], b[1] + t[1]]))
}

/// The direction a line style is laid along an edge from `a` to `b`: the unit vector along it
/// that points right, or down for a vertical edge. It does not depend on which way the edge runs,
/// so the two halves of an edge cut apart, or the edges of two shapes on one line, keep one phase.
pub fn dash_axis(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let d = [b[0] - a[0], b[1] - a[1]];
    let len = d[0].hypot(d[1]);
    if len == 0.0 {
        return [1.0, 0.0];
    }
    let u = [d[0] / len, d[1] / len];
    if u[0] < 0.0 || (u[0] == 0.0 && u[1] < 0.0) {
        [-u[0], -u[1]]
    } else {
        u
    }
}

/// Whether a line style draws the pixel of an outline whose centre is `centre` (pixels from the
/// picture's top left), the edge being laid along `axis` ([`dash_axis`]): the pixel is step
/// `floor(centre . axis)` of the pattern, counted from the picture's top left as a stipple is,
/// and drawn when that step's bit is set. Along a horizontal edge the step is the column, along a
/// vertical one the row. `rectilis render` and the viewer's outline shader both draw by it.
pub fn dash_drawn(line: LineStyle, centre: [f64; 2], axis: [f64; 2]) -> bool {
    let step = (centre[0] * axis[0] + centre[1] * axis[1]).floor() as i64;
    line_bit(line, step)
}

/// Whether step `step` (any whole number) of `line` is drawn.
pub fn line_bit(line: LineStyle, step: i64) -> bool {
    let at = step.rem_euclid(i64::from(line.length())) as u32;
    line.bits() >> at & 1 == 1
}

/// The runs of a slanted band from `from` to `to` (its ends, as [`slanted_band`] gives them) that
/// `line` draws, as parts of the way from `from` (0) to `to` (1). The pixels of one step of the
/// pattern are a strip square to the band's axis, so each run is a piece of the band cut square at
/// both ends. A solid line is the one run `(0, 1)`.
pub fn dash_runs(line: LineStyle, from: [f64; 2], to: [f64; 2]) -> Vec<(f64, f64)> {
    if line.is_solid() {
        return vec![(0.0, 1.0)];
    }
    let axis = dash_axis(from, to);
    let s = |p: [f64; 2]| p[0] * axis[0] + p[1] * axis[1];
    let (s0, s1) = (s(from), s(to));
    let (lo, hi) = (s0.min(s1), s0.max(s1));
    if hi <= lo {
        return Vec::new();
    }
    // Back from a projection to a part of the way from `from`.
    let part = |v: f64| (v - s0) / (s1 - s0);
    let mut runs: Vec<(f64, f64)> = Vec::new();
    let mut step = lo.floor() as i64;
    while (step as f64) < hi {
        if line_bit(line, step) {
            let (a, b) = ((step as f64).max(lo), ((step + 1) as f64).min(hi));
            let (pa, pb) = (part(a), part(b));
            let (pa, pb) = (pa.min(pb), pa.max(pb));
            match runs.last_mut() {
                Some(last) if (last.1 - pa).abs() < 1e-12 => last.1 = pb,
                Some(last) if (last.0 - pb).abs() < 1e-12 => last.0 = pa,
                _ => runs.push((pa, pb)),
            }
        }
        step += 1;
    }
    runs
}

/// The pixels of an axis-aligned outline band (`px`, as [`frame_pixels`] gives it, half-open)
/// that `line` draws, as runs of whole pixels along the band: the band itself for a solid line.
pub fn dash_pixels(line: LineStyle, px: [i64; 4], horizontal: bool) -> Vec<[i64; 4]> {
    if line.is_solid() {
        return vec![px];
    }
    let [x0, y0, x1, y1] = px;
    let (lo, hi) = if horizontal { (x0, x1) } else { (y0, y1) };
    let mut out: Vec<[i64; 4]> = Vec::new();
    let mut run: Option<i64> = None;
    for step in lo..=hi {
        let on = step < hi && line_bit(line, step);
        match (on, run) {
            (true, None) => run = Some(step),
            (false, Some(start)) => {
                out.push(if horizontal {
                    [start, y0, step, y1]
                } else {
                    [x0, start, x1, step]
                });
                run = None;
            }
            _ => {}
        }
    }
    out
}

/// Layer colours, picked by the layer's position in the index's layer list.
pub const DEFAULT_PALETTE: [[u8; 3]; 16] = [
    [0xe6, 0x19, 0x4b],
    [0x3c, 0xb4, 0x4b],
    [0x43, 0x63, 0xd8],
    [0xf5, 0x82, 0x31],
    [0x91, 0x1e, 0xb4],
    [0x42, 0xd4, 0xf4],
    [0xf0, 0x32, 0xe6],
    [0xbf, 0xef, 0x45],
    [0xfa, 0xbe, 0xd4],
    [0x46, 0x99, 0x90],
    [0xdc, 0xbe, 0xff],
    [0x9a, 0x63, 0x24],
    [0xff, 0xfa, 0xc8],
    [0x80, 0x00, 0x00],
    [0xaa, 0xff, 0xc3],
    [0x80, 0x80, 0x00],
];

/// The default colour of the layer at `slot`; the palette repeats past its end.
pub fn default_colour(slot: usize) -> [u8; 3] {
    DEFAULT_PALETTE[slot % DEFAULT_PALETTE.len()]
}

/// The coverage of a `Density`: the area its shapes take over the area of its box, at most one.
pub fn density_coverage(d: &Density) -> f32 {
    let box_area = d.bbox.area().max(1);
    (u128::from(d.area) as f64 / box_area as f64).min(1.0) as f32
}

/// The colour a `CellBox` is drawn in: `DEPTH_CUT` for a placement the depth closed, `NEUTRAL`
/// for every other reason. A zoom opens the rest and no key press will open them, so they are one
/// thing to the reader and the depth cut is the other (ADR 0003).
pub fn cell_box_colour(b: &CellBox) -> [u8; 3] {
    match b.cut {
        Cut::Depth => DEPTH_CUT,
        Cut::Cycle | Cut::Detail | Cut::Preview => NEUTRAL,
    }
}

/// The coverage a `CellBox` is drawn at, or `None` for a node with nothing under it
/// (`area == Some(0)`), which is not drawn. A depth cut is flat at `DEPTH_CUT_COVERAGE`. Otherwise
/// the covered area is the node's own `area`, or the number of copies times the area of one; the
/// result is never below `MIN_CELLBOX_ALPHA / FILL_ALPHA`, so a sparse array still shows.
pub fn cell_box_coverage(b: &CellBox) -> Option<f32> {
    if b.area == Some(0) {
        return None;
    }
    if b.cut == Cut::Depth {
        return Some(DEPTH_CUT_COVERAGE);
    }
    let box_area = b.bbox.area().max(1);
    let covered = match b.area {
        Some(a) => u128::from(a),
        None => u128::from(b.count).saturating_mul(b.child_area),
    };
    let coverage = (covered as f64 / box_area as f64).min(1.0) as f32;
    Some(coverage.max(MIN_CELLBOX_ALPHA / FILL_ALPHA))
}

/// Whether a `CellBox` gets a one-pixel outline, in its own `cell_box_colour`: a depth cut
/// always, and otherwise a single copy (not a node summary); either way only once it spans at
/// least three pixels each way, below which there is no inside left to outline.
///
/// A depth cut keeps its outline however many copies it stands for, where a summary does not. The
/// outline is the second channel that tells the two apart, so it cannot be the thing that depends
/// on the copy count.
pub fn cell_box_outlined(b: &CellBox, width_px: f64, height_px: f64) -> bool {
    let shape = b.cut == Cut::Depth || (b.area.is_none() && b.count == 1);
    shape && width_px >= 3.0 && height_px >= 3.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CellId, LayerKey};

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
        Rect {
            min: Point::new(x0, y0),
            max: Point::new(x1, y1),
        }
    }
    fn copies(count: u64, child_area: u128, bbox: Rect) -> CellBox {
        CellBox {
            cell: CellId(1),
            bbox,
            count,
            area: None,
            child_area,
            cut: crate::query::Cut::Detail,
        }
    }
    fn cut(c: crate::query::Cut, count: u64, child_area: u128, bbox: Rect) -> CellBox {
        CellBox {
            cut: c,
            ..copies(count, child_area, bbox)
        }
    }
    fn node(area: u64, bbox: Rect) -> CellBox {
        CellBox {
            cell: CellId(1),
            bbox,
            count: 3,
            area: Some(area),
            child_area: 0,
            cut: crate::query::Cut::Detail,
        }
    }
    fn density(bbox: Rect, area: u64) -> Density {
        Density {
            key: LayerKey {
                layer: 1,
                datatype: 0,
            },
            bbox,
            count: 1,
            area,
        }
    }

    /// An outline covers whole pixels, its width across and run on by half the width, and the
    /// same pixels whichever way the edge runs.
    #[test]
    fn an_outline_covers_whole_pixels_centred_on_its_edge() {
        // A vertical edge on a pixel boundary, one wide: one column, chosen the same way every time.
        assert_eq!(
            frame_pixels([10.0, 2.0], [10.0, 8.0], 1),
            Some([10, 2, 11, 9])
        );
        assert_eq!(
            frame_pixels([10.0, 8.0], [10.0, 2.0], 1),
            Some([10, 2, 11, 9])
        );
        // Through pixel centres it takes the column it runs through.
        assert_eq!(
            frame_pixels([10.5, 2.0], [10.5, 8.0], 1),
            Some([10, 2, 11, 9])
        );
        // Three wide, horizontal, off the grid by an eighth.
        assert_eq!(
            frame_pixels([1.0, 5.125], [9.0, 5.125], 3),
            Some([0, 4, 11, 7])
        );
        assert_eq!(frame_pixels([0.0, 0.0], [1.0, 1.0], 1), None);
        assert_eq!(frame_pixels([3.0, 3.0], [3.0, 3.0], 1), None);
    }

    /// An outline's ends are placed on the nearest eighth of a pixel, halves up.
    #[test]
    fn an_outlines_ends_are_placed_on_eighths() {
        assert_eq!(frame_end(10.0), 10.0);
        assert_eq!(frame_end(10.06), 10.0);
        assert_eq!(frame_end(10.0625), 10.125, "a half step goes up");
        assert_eq!(frame_end(-0.0625), 0.0);
        assert_eq!(frame_end(3.3), 3.25);
    }

    /// The edges an outline draws of a polygon cut to a box: every one but those along the box's
    /// border, which the cut made, and those of no length.
    #[test]
    fn the_edges_a_cut_made_are_not_outlined() {
        let clip = rect(0, 0, 10, 10);
        let cut = [
            Point::new(0, 2),
            Point::new(5, 2),
            Point::new(5, 2),
            Point::new(5, 10),
            Point::new(0, 10),
        ];
        let edges: Vec<(Point, Point)> = outline_edges(&cut, &clip).collect();
        assert_eq!(
            edges,
            [
                (Point::new(0, 2), Point::new(5, 2)),
                (Point::new(5, 2), Point::new(5, 10)),
            ]
        );
        assert!(along_cut(Point::new(10, 0), Point::new(10, 7), &clip));
        assert!(!along_cut(Point::new(9, 0), Point::new(9, 7), &clip));
    }

    /// A slanted edge's band runs on by half the width past each end, as an axis-aligned one's
    /// does, so their caps are one rule.
    #[test]
    fn a_slanted_band_runs_on_by_half_its_width() {
        let (a, b) = slanted_band([0.0, 0.0], [3.0, 4.0], 2).unwrap();
        let close =
            |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).abs() < 1e-12 && (p[1] - q[1]).abs() < 1e-12;
        assert!(close(a, [-0.6, -0.8]), "{a:?}");
        assert!(close(b, [3.6, 4.8]), "{b:?}");
        assert_eq!(slanted_band([1.0, 1.0], [1.0, 1.0], 2), None);
        // The axis-aligned rule runs on by the same half width.
        assert_eq!(frame_pixels([2.0, 5.0], [8.0, 5.0], 2), Some([1, 4, 9, 6]));
    }

    /// A box of four pixels or more on its longer side is outlined, a smaller one not; one a hair
    /// under four, as `f32` rounding leaves an exact four, is still four.
    #[test]
    fn a_polygon_under_four_pixels_has_no_outline() {
        assert!(outline_shown(4.0));
        assert!(outline_shown(4.0 - 1e-6));
        assert!(outline_shown(250.0));
        assert!(!outline_shown(3.9));
        assert!(!outline_shown(2.0));
        assert!(!outline_shown(0.0));
    }

    /// How far an outline reaches past its edge, rounding included, and never less than one
    /// pixel; past the widest outline drawn it reaches no further.
    #[test]
    fn an_outline_reaches_half_its_width_and_a_pixel() {
        assert_eq!(frame_reach(1), 2);
        assert_eq!(frame_reach(2), 2);
        assert_eq!(frame_reach(3), 3);
        assert_eq!(frame_reach(16), 9);
        assert_eq!(frame_reach(400), frame_reach(MAX_FRAME_WIDTH));
        // Every pixel `frame_pixels` covers for an edge at `x` lies within the reach of it.
        for width in 1..=MAX_FRAME_WIDTH {
            for eighth in 0..8 {
                let x = 20.0 + f64::from(eighth) / 8.0;
                let [x0, _, x1, _] = frame_pixels([x, 0.0], [x, 5.0], width).unwrap();
                let reach = i64::from(frame_reach(width));
                assert!(x0 > x.floor() as i64 - reach, "{width} at {x}");
                assert!(x1 <= x.floor() as i64 + reach, "{width} at {x}");
            }
        }
    }

    /// A line style is laid from the picture's top left along the edge's axis, whichever way
    /// the edge runs: along a row by column, along a column by row.
    #[test]
    fn a_line_style_draws_the_steps_its_pattern_sets() {
        let dash = LineStyle::from_text("**..").unwrap();
        assert_eq!(dash_axis([5.0, 1.0], [1.0, 1.0]), [1.0, 0.0]);
        assert_eq!(dash_axis([1.0, 5.0], [1.0, 1.0]), [0.0, 1.0]);
        let drawn: Vec<bool> = (0..8)
            .map(|x| dash_drawn(dash, [f64::from(x) + 0.5, 3.5], [1.0, 0.0]))
            .collect();
        assert_eq!(drawn, [true, true, false, false, true, true, false, false]);
        assert!(line_bit(dash, -4) && !line_bit(dash, -1));
        // A band of whole pixels is cut into the runs the pattern draws.
        assert_eq!(
            dash_pixels(dash, [1, 4, 9, 6], true),
            vec![[1, 4, 2, 6], [4, 4, 6, 6], [8, 4, 9, 6]]
        );
        assert_eq!(
            dash_pixels(dash, [3, 0, 5, 7], false),
            vec![[3, 0, 5, 2], [3, 4, 5, 6]]
        );
        assert_eq!(
            dash_pixels(LineStyle::solid(), [1, 4, 9, 6], true),
            vec![[1, 4, 9, 6]]
        );
        // A slanted band: the runs are where the pixel steps along its axis are set, the same
        // either way it runs.
        let (from, to) = ([0.5, 2.0], [7.5, 2.0]);
        let close =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-12 && (a.1 - b.1).abs() < 1e-12;
        let runs = dash_runs(dash, from, to);
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!(
            close(runs[0], (0.0, 1.5 / 7.0)) && close(runs[1], (0.5, 5.5 / 7.0)),
            "{runs:?}"
        );
        let back = dash_runs(dash, to, from);
        assert_eq!(back.len(), 2, "{back:?}");
        assert!(
            close(back[0], (5.5 / 7.0, 1.0)) && close(back[1], (1.5 / 7.0, 0.5)),
            "{back:?}"
        );
        assert_eq!(dash_runs(LineStyle::solid(), from, to), vec![(0.0, 1.0)]);
    }

    #[test]
    fn density_coverage_is_area_over_box_clamped() {
        assert_eq!(density_coverage(&density(rect(0, 0, 10, 10), 25)), 0.25);
        assert_eq!(density_coverage(&density(rect(0, 0, 10, 10), 400)), 1.0);
    }
    #[test]
    fn cell_box_coverage_multiplies_copies() {
        assert_eq!(
            cell_box_coverage(&copies(2, 30, rect(0, 0, 10, 10))),
            Some(0.6)
        );
    }
    #[test]
    fn cell_box_coverage_uses_a_node_area() {
        assert_eq!(cell_box_coverage(&node(50, rect(0, 0, 10, 10))), Some(0.5));
    }
    #[test]
    fn cell_box_coverage_floors_an_empty_copy() {
        assert_eq!(
            cell_box_coverage(&copies(1, 0, rect(0, 0, 100, 100))),
            Some(MIN_CELLBOX_ALPHA / FILL_ALPHA)
        );
    }
    #[test]
    fn cell_box_coverage_skips_an_empty_node() {
        assert_eq!(cell_box_coverage(&node(0, rect(0, 0, 10, 10))), None);
    }
    /// The relative luminance of an sRGB colour (WCAG 2.1), so a claim about lightness is
    /// measured rather than asserted in a comment.
    fn luminance(c: [u8; 3]) -> f64 {
        let lin = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    }

    #[test]
    fn a_depth_cut_is_the_only_reason_with_its_own_colour() {
        use crate::query::Cut;
        let b = rect(0, 0, 10, 10);
        let depth = cell_box_colour(&cut(Cut::Depth, 1, 50, b));
        assert_eq!(depth, DEPTH_CUT);
        for c in [Cut::Cycle, Cut::Detail, Cut::Preview] {
            let other = cell_box_colour(&cut(c, 1, 50, b));
            assert_eq!(other, NEUTRAL, "{c:?}");
            // The two constants being equal would satisfy both lines above and leave the screen
            // exactly as it was, so the difference is what is asserted.
            assert_ne!(depth, other, "a depth cut is not drawn as {c:?} is");
        }
        assert_eq!(cell_box_colour(&node(50, b)), NEUTRAL);
    }

    /// Hue alone is not a channel every reader has. The two colours must also differ in
    /// lightness, so the distinction survives a greyscale print and the commoner forms of colour
    /// blindness; a merely hue-shifted grey of the same luminance fails this.
    #[test]
    fn a_depth_cut_differs_from_neutral_in_lightness_as_well_as_hue() {
        let (a, b) = (luminance(DEPTH_CUT), luminance(NEUTRAL));
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        let contrast = (hi + 0.05) / (lo + 0.05);
        assert!(
            contrast >= 1.5,
            "contrast {contrast:.3} is too little to read"
        );
    }

    /// The two sides of a difference are told apart in grey as well as in hue, by more than a
    /// depth cut is told from a summary, and neither is the findings' red.
    #[test]
    fn the_two_sides_of_a_difference_differ_in_lightness_as_well_as_hue() {
        let (a, b) = (luminance(FIRST_ONLY), luminance(SECOND_ONLY));
        let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            contrast >= 2.0,
            "contrast {contrast:.3} is too little to read"
        );
        assert!(FIRST_ONLY != FINDING && SECOND_ONLY != FINDING);
    }

    /// A span covers the pixels whose centres it holds, and one pixel when it holds none.
    #[test]
    fn a_span_covers_the_pixel_centres_it_holds_and_never_none() {
        assert_eq!(pixel_span(0.0, 10.0), (0, 10));
        assert_eq!(pixel_span(10.0, 0.0), (0, 10));
        assert_eq!(pixel_span(0.6, 2.4), (1, 2));
        assert_eq!(pixel_span(3.1, 3.2), (3, 4));
        assert_eq!(pixel_span(-5.0, -4.9), (-5, -4));
    }

    /// A depth cut is what the user closed with a key press, not a density, so it is drawn flat.
    /// Shading it by coverage is what made it indistinguishable from a summary (ADR 0003).
    #[test]
    fn a_depth_cut_is_drawn_flat_whatever_it_covers() {
        use crate::query::Cut;
        let full = rect(0, 0, 10, 10);
        // The same boxes as a summary come out at 0.6 and at 1.0; as a depth cut, neither.
        assert_eq!(cell_box_coverage(&cut(Cut::Detail, 2, 30, full)), Some(0.6));
        assert_eq!(cell_box_coverage(&cut(Cut::Detail, 4, 60, full)), Some(1.0));
        assert_eq!(
            cell_box_coverage(&cut(Cut::Depth, 2, 30, full)),
            Some(DEPTH_CUT_COVERAGE)
        );
        assert_eq!(
            cell_box_coverage(&cut(Cut::Depth, 4, 60, full)),
            Some(DEPTH_CUT_COVERAGE)
        );
    }

    /// An array closed by the depth is one closed region and gets the one outline round its hull,
    /// where an array summarised by the zoom does not: the outline is the second channel, so it
    /// cannot depend on the copy count the way a summary's does.
    #[test]
    fn a_depth_cut_is_outlined_however_many_copies_it_stands_for() {
        use crate::query::Cut;
        let b = rect(0, 0, 10, 10);
        assert!(cell_box_outlined(&cut(Cut::Depth, 7, 1, b), 3.0, 3.0));
        assert!(!cell_box_outlined(&cut(Cut::Detail, 7, 1, b), 3.0, 3.0));
        // Still nothing to outline below three pixels either way.
        assert!(!cell_box_outlined(&cut(Cut::Depth, 7, 1, b), 2.9, 3.0));
        assert!(!cell_box_outlined(&cut(Cut::Depth, 7, 1, b), 3.0, 2.9));
    }

    #[test]
    fn only_a_single_copy_of_three_pixels_is_outlined() {
        let b = copies(1, 1, rect(0, 0, 1, 1));
        assert!(cell_box_outlined(&b, 3.0, 3.0));
        assert!(!cell_box_outlined(&b, 2.9, 3.0));
        assert!(!cell_box_outlined(
            &copies(2, 1, rect(0, 0, 1, 1)),
            3.0,
            3.0
        ));
        assert!(!cell_box_outlined(&node(5, rect(0, 0, 1, 1)), 3.0, 3.0));
    }
}
