// SPDX-License-Identifier: MIT OR Apache-2.0
//! The view onto the layout: where it is centred, how many dbu a physical pixel spans, and how big
//! the window is. The centre is fixed point (1/65,536 dbu) in `i128`, so a view near 2^62 dbu keeps
//! its position to a fraction of a pixel at any zoom; `f64` only ever holds offsets from it.

use rectilis_geom::{Point, Rect};

/// The finest scale: 2^-10 dbu per pixel.
pub const SCALE_MIN: f64 = 1.0 / 1024.0;
/// The coarsest scale: 2^56 dbu per pixel.
pub const SCALE_MAX: f64 = 72_057_594_037_927_936.0;

const FIX: i128 = 1 << 16;
const FIXF: f64 = 65_536.0;
/// The centre stays within the `i64` range of the world.
const CENTRE_LIMIT: i128 = (1i128 << 63) * FIX;

/// What a zoom box does: zoom in or out, and by how much.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxZoom {
    /// The box was dragged up and to the left.
    pub out: bool,
    /// Above 1. Zooming in, the box fills the window one way and fits inside it the other; zooming
    /// out is the same factor the other way, so a box undoes the zoom of the same box drawn
    /// forwards.
    pub factor: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// Where the view is: the centre in world coordinates, the scale, and the canvas size.
pub struct Camera {
    centre: (i128, i128),
    scale: f64,
    size: [u32; 2],
}

fn clamp_scale(scale: f64) -> f64 {
    if scale.is_nan() {
        1.0
    } else {
        scale.clamp(SCALE_MIN, SCALE_MAX)
    }
}

fn clamp_centre(c: i128) -> i128 {
    c.clamp(-CENTRE_LIMIT, CENTRE_LIMIT)
}

/// `v` rounded to a whole number; a NaN gives 0 and an infinity saturates.
fn fixed(v: f64) -> i128 {
    v.round() as i128
}

fn to_coord(fixed_point: i128) -> i64 {
    (fixed_point >> 16).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

impl Camera {
    /// A camera centred on `centre` (dbu × 65,536) with `scale` dbu per physical pixel, clamped to
    /// `[SCALE_MIN, SCALE_MAX]`.
    pub fn new(centre: (i128, i128), scale: f64, size: [u32; 2]) -> Camera {
        Camera {
            centre: (clamp_centre(centre.0), clamp_centre(centre.1)),
            scale: clamp_scale(scale),
            size,
        }
    }

    /// The centre, in dbu × 65,536.
    pub fn centre(&self) -> (i128, i128) {
        self.centre
    }

    /// Physical pixels.
    pub fn size(&self) -> [u32; 2] {
        self.size
    }

    /// dbu per physical pixel.
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Tells the camera the canvas has been resized.
    pub fn set_size(&mut self, size: [u32; 2]) {
        self.size = size;
    }

    fn half(&self) -> [f64; 2] {
        [f64::from(self.size[0]) / 2.0, f64::from(self.size[1]) / 2.0]
    }

    /// Centres on `rect` at the largest scale that shows all of it, `margin_px` clear on each side.
    /// The rectangle's edges are inclusive, so it spans `width + 1` dbu.
    pub fn fit(&mut self, rect: Rect, margin_px: f64) {
        let margin = if margin_px.is_finite() {
            margin_px.max(0.0)
        } else {
            0.0
        };
        let avail = |n: u32| (f64::from(n) - 2.0 * margin).max(1.0);
        let sx = (rect.width() as f64 + 1.0) / avail(self.size[0]);
        let sy = (rect.height() as f64 + 1.0) / avail(self.size[1]);
        self.scale = clamp_scale(sx.max(sy));
        let mid = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi) + 1) * (FIX / 2);
        self.centre = (
            clamp_centre(mid(rect.min.x, rect.max.x)),
            clamp_centre(mid(rect.min.y, rect.max.y)),
        );
    }

    /// Moves the content with the pointer by `delta` physical pixels (screen y is down, world y is
    /// up). A component that is not finite is ignored.
    pub fn pan_px(&mut self, delta: [f32; 2]) {
        let [dx, dy] = delta.map(f64::from);
        if dx.is_finite() {
            self.centre.0 =
                clamp_centre(self.centre.0.saturating_sub(fixed(dx * self.scale * FIXF)));
        }
        if dy.is_finite() {
            self.centre.1 =
                clamp_centre(self.centre.1.saturating_add(fixed(dy * self.scale * FIXF)));
        }
    }

    /// Divides the scale by `factor` (above 1 zooms in) and keeps the world point under `px` where
    /// it is. A factor that is not positive and finite is ignored.
    pub fn zoom_about(&mut self, px: [f32; 2], factor: f64) {
        if !(factor.is_finite() && factor > 0.0) {
            return;
        }
        let new = clamp_scale(self.scale / factor);
        let half = self.half();
        let [fx, fy] = [f64::from(px[0]) - half[0], f64::from(px[1]) - half[1]];
        let d = self.scale - new;
        if fx.is_finite() {
            self.centre.0 = clamp_centre(self.centre.0.saturating_add(fixed(fx * d * FIXF)));
        }
        if fy.is_finite() {
            self.centre.1 = clamp_centre(self.centre.1.saturating_sub(fixed(fy * d * FIXF)));
        }
        self.scale = new;
    }

    /// What a zoom box dragged from `from` to `to` (physical pixels) does, or `None` when it is
    /// under `min_px` both ways (a click) or not finite. Dragged up and to the left it zooms out;
    /// any other way it zooms in.
    pub fn box_zoom(&self, from: [f32; 2], to: [f32; 2], min_px: f32) -> Option<BoxZoom> {
        let [w, h] = [(to[0] - from[0]).abs(), (to[1] - from[1]).abs()];
        if !(w.is_finite() && h.is_finite()) || w.max(h) < min_px.max(1.0) {
            return None;
        }
        let [sw, sh] = self.size.map(f64::from);
        let factor = (sw / f64::from(w)).min(sh / f64::from(h));
        (factor.is_finite() && factor > 0.0).then_some(BoxZoom {
            out: to[0] < from[0] && to[1] < from[1],
            factor,
        })
    }

    /// Zooms by the box from `from` to `to` (see [`Camera::box_zoom`]). Zooming in, the box's
    /// middle comes to the window's; zooming out, the window's middle goes to the box's.
    pub fn zoom_box(&mut self, from: [f32; 2], to: [f32; 2], min_px: f32) {
        let Some(z) = self.box_zoom(from, to, min_px) else {
            return;
        };
        let half = self.half().map(|v| v as f32);
        let mid = [(from[0] + to[0]) / 2.0, (from[1] + to[1]) / 2.0];
        let towards = [mid[0] - half[0], mid[1] - half[1]];
        if z.out {
            self.zoom_about(half, 1.0 / z.factor);
            self.pan_px(towards);
        } else {
            self.pan_px([-towards[0], -towards[1]]);
            self.zoom_about(half, z.factor);
        }
    }

    /// The dbu under the pixel `px`, floored and saturated to `i64`.
    pub fn screen_to_world(&self, px: [f32; 2]) -> Point {
        let half = self.half();
        let fx = f64::from(px[0]) - half[0];
        let fy = f64::from(px[1]) - half[1];
        let x = self.centre.0.saturating_add(fixed(fx * self.scale * FIXF));
        let y = self.centre.1.saturating_sub(fixed(fy * self.scale * FIXF));
        Point::new(to_coord(x), to_coord(y))
    }

    /// Where a world point falls on the screen, in physical pixels.
    pub fn world_to_screen(&self, p: Point) -> [f64; 2] {
        let half = self.half();
        let dx = i128::from(p.x) * FIX - self.centre.0;
        let dy = i128::from(p.y) * FIX - self.centre.1;
        [
            dx as f64 / FIXF / self.scale + half[0],
            half[1] - dy as f64 / FIXF / self.scale,
        ]
    }

    /// The box that [`Camera::fit`] with `margin_px` turns back into this camera at this size:
    /// what the window shows, less the margin on each side. A view is recorded as this, so a
    /// view saved and reopened in a window of the same size frames the same place.
    pub fn framed(&self, margin_px: f64) -> Rect {
        let [w, h] = self.size.map(|n| n as f32);
        let m = (margin_px.max(0.0) as f32).min(w / 2.0).min(h / 2.0);
        let r = Rect::from_points(
            self.screen_to_world([m, m]),
            self.screen_to_world([w - m, h - m]),
        );
        // `fit` reads a box's edges as inclusive, so it spans one unit more than its corners; a
        // box is never narrower than one unit, which is what a view document can hold.
        let less_one = |lo: i64, hi: i64| hi.saturating_sub(1).max(lo.saturating_add(1));
        Rect::from_points(
            r.min,
            Point::new(less_one(r.min.x, r.max.x), less_one(r.min.y, r.max.y)),
        )
    }

    /// The world rectangle the window shows, from its corners.
    pub fn visible(&self) -> Rect {
        let [w, h] = self.size.map(|n| n as f32);
        Rect::from_points(
            self.screen_to_world([0.0, 0.0]),
            self.screen_to_world([w, h]),
        )
    }
}
