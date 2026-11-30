// SPDX-License-Identifier: MIT OR Apache-2.0
//! The findings of a check drawn over a rendered picture (`render --annotate`), and the
//! difference of two layouts drawn by side (`render --view` of a view showing both).
//!
//! Each ring of a finding's piece, holes too, is outlined one pixel wide in
//! [`FINDING`](rectilis_index::style::FINDING), on the pixels just inside the piece
//! ([`edge_pixels`]), and a piece too small to see is boxed as well ([`mark_box`]): the rules the
//! viewer outlines by, so the two agree pixel for pixel. Drawn last, over the finished picture, so
//! it changes no pixel the layout drew unless a finding lies on it.
use rectilis_geom::{Point, Rect, Region};
use rectilis_index::findings::Finding;
use rectilis_index::style::{FINDING, alpha_byte, edge_pixels, mark_box, pixel_span};

/// How many findings there were, and how many had a part in the window.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Annotated {
    pub findings: u64,
    pub drawn: u64,
    pub outside: u64,
}

/// A `width` x `height` RGB picture of `window`, drawn on.
pub struct Picture<'a> {
    pub rgb: &'a mut [u8],
    pub width: u32,
    pub height: u32,
    pub window: Rect,
    /// The colour the outline being drawn is in.
    colour: [u8; 3],
}

impl<'a> Picture<'a> {
    pub fn new(rgb: &'a mut [u8], width: u32, height: u32, window: Rect) -> Picture<'a> {
        Picture {
            rgb,
            width,
            height,
            window,
            colour: FINDING,
        }
    }
}

/// `px` taken `alpha` of the way towards `to`, as the GPU's blend takes a pixel under a colour of
/// that alpha: by the byte the alpha is carried in ([`alpha_byte`]), as the viewer hands it over.
pub fn blend(px: &mut [u8], to: [u8; 3], alpha: f32) {
    let alpha = f32::from(alpha_byte(alpha)) / 255.0;
    for (p, t) in px.iter_mut().zip(to) {
        *p = (f32::from(*p) * (1.0 - alpha) + f32::from(t) * alpha).round() as u8;
    }
}

impl Picture<'_> {
    /// Outlines every finding with a part in the window, in [`FINDING`].
    pub fn annotate(&mut self, findings: &[Finding]) -> Annotated {
        self.annotate_in(findings, FINDING)
    }

    /// Outlines every finding with a part in the window, in `colour`.
    pub fn annotate_in<'f>(
        &mut self,
        findings: impl IntoIterator<Item = &'f Finding>,
        colour: [u8; 3],
    ) -> Annotated {
        let mut out = Annotated::default();
        for f in findings {
            out.findings += 1;
            match f.bbox() {
                Some(b) if self.overlaps(b) => {
                    out.drawn += 1;
                    self.finding(f, b, colour);
                }
                _ => out.outside += 1,
            }
        }
        out
    }

    /// Whether `b` has a part in the window. The window is the area between its edges, so a box
    /// that only touches one has none, and would draw nothing.
    fn overlaps(&self, b: Rect) -> bool {
        let w = self.window;
        b.min.x < w.max.x && w.min.x < b.max.x && b.min.y < w.max.y && w.min.y < b.max.y
    }

    /// Lines across the whole picture, `colour` at `alpha`: a column of pixels at each of `xs` and
    /// a row at each of `ys`, in database units, the pixel the line falls in. A pixel where two
    /// lines cross is blended once.
    pub fn lines(&mut self, xs: &[i64], ys: &[i64], colour: [u8; 3], alpha: f32) {
        let (w, h) = (self.width as usize, self.height as usize);
        let cols: Vec<usize> = xs
            .iter()
            .map(|&x| self.x(x).floor())
            .filter(|c| *c >= 0.0 && *c < w as f64)
            .map(|c| c as usize)
            .collect();
        let rows: Vec<usize> = ys
            .iter()
            .map(|&y| self.y(y).floor())
            .filter(|r| *r >= 0.0 && *r < h as f64)
            .map(|r| r as usize)
            .collect();
        let mut on = vec![false; w * h];
        for &c in &cols {
            for r in 0..h {
                on[r * w + c] = true;
            }
        }
        for &r in &rows {
            on[r * w..(r + 1) * w].fill(true);
        }
        for (i, px) in self.rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            if on[i] {
                blend(px, colour, alpha);
            }
        }
    }

    /// Every pixel taken `strength` of the way towards `to`.
    pub fn dim(&mut self, to: [u8; 3], strength: f32) {
        for px in self.rgb.as_chunks_mut::<3>().0 {
            blend(px, to, strength);
        }
    }

    /// Fills `region` in `colour` at `alpha`: every pixel whose centre lies inside one of its
    /// rectangles, and the nearest pixel on an axis where a rectangle covers no centre, so a part
    /// narrower than a pixel is still coloured.
    pub fn fill(&mut self, region: &Region, colour: [u8; 3], alpha: f32) {
        let (w, h) = (i64::from(self.width), i64::from(self.height));
        for r in region.rects() {
            let (c0, c1) = pixel_span(self.x(r.min.x), self.x(r.max.x));
            let (r0, r1) = pixel_span(self.y(r.max.y), self.y(r.min.y));
            for y in r0.max(0)..r1.min(h) {
                for x in c0.max(0)..c1.min(w) {
                    let at = (y as usize * self.width as usize + x as usize) * 3;
                    blend(&mut self.rgb[at..at + 3], colour, alpha);
                }
            }
        }
    }

    fn finding(&mut self, f: &Finding, b: Rect, colour: [u8; 3]) {
        self.colour = colour;
        for ring in &f.piece {
            let pts = &ring.points;
            for (i, &from) in pts.iter().enumerate() {
                self.edge(from, pts[(i + 1) % pts.len()]);
            }
        }
        let min = [self.x(b.min.x), self.y(b.max.y)];
        let max = [self.x(b.max.x), self.y(b.min.y)];
        if let Some([l, t, r, bt]) = mark_box(min, max) {
            self.row(t, l, r);
            self.row(bt, l, r);
            self.column(l, t, bt);
            self.column(r, t, bt);
        }
    }

    /// The edge `a` to `b` on the pixels on its left. An edge that is neither horizontal nor
    /// vertical (not one a check writes, but a file is text) is stepped along its longer axis.
    fn edge(&mut self, a: Point, b: Point) {
        let (ax, ay, bx, by) = (self.x(a.x), self.y(a.y), self.x(b.x), self.y(b.y));
        if let Some([x0, y0, x1, y1]) = edge_pixels([ax, ay], [bx, by]) {
            for y in y0.max(0)..y1.min(i64::from(self.height)) {
                self.row(y, x0, x1 - 1);
            }
        } else if let Some((t0, t1)) = self.crossing(ax, ay, bx, by) {
            // Only the part over the picture is stepped, so an edge millions of pixels long
            // costs what the picture's diagonal does.
            let (dx, dy) = (bx - ax, by - ay);
            let steps = (dx.abs().max(dy.abs()) * (t1 - t0)).ceil().max(1.0);
            for i in 0..=steps as i64 {
                let t = t0 + (t1 - t0) * i as f64 / steps;
                self.put((ax + dx * t).floor() as i64, (ay + dy * t).floor() as i64);
            }
        }
    }

    /// The part of the segment from `(ax, ay)` to `(bx, by)` over the picture, as the range of
    /// `t` from 0 at the start to 1 at the end, or `None` when it misses the picture.
    fn crossing(&self, ax: f64, ay: f64, bx: f64, by: f64) -> Option<(f64, f64)> {
        let (w, h) = (f64::from(self.width), f64::from(self.height));
        let (dx, dy) = (bx - ax, by - ay);
        let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
        // Each side of the picture as `p * t <= q`.
        for (p, q) in [(-dx, ax), (dx, w - ax), (-dy, ay), (dy, h - ay)] {
            if p == 0.0 {
                if q < 0.0 {
                    return None;
                }
            } else if p < 0.0 {
                t0 = t0.max(q / p);
            } else {
                t1 = t1.min(q / p);
            }
        }
        (t0 <= t1).then_some((t0, t1))
    }

    /// Column `x` from row `top` to row `bottom`, both included, as far as the picture goes.
    fn column(&mut self, x: i64, top: i64, bottom: i64) {
        for y in top.max(0)..=bottom.min(i64::from(self.height) - 1) {
            self.put(x, y);
        }
    }

    /// Row `y` from column `left` to column `right`, both included, as far as the picture goes.
    fn row(&mut self, y: i64, left: i64, right: i64) {
        for x in left.max(0)..=right.min(i64::from(self.width) - 1) {
            self.put(x, y);
        }
    }

    fn put(&mut self, x: i64, y: i64) {
        if x < 0 || y < 0 || x >= i64::from(self.width) || y >= i64::from(self.height) {
            return;
        }
        let at = (y as usize * self.width as usize + x as usize) * 3;
        self.rgb[at..at + 3].copy_from_slice(&self.colour);
    }

    /// The picture's x of a database x, as the rasteriser maps it.
    fn x(&self, x: i64) -> f64 {
        (x as f64 - self.window.min.x as f64) * f64::from(self.width) / self.window.width() as f64
    }

    /// The picture's y of a database y: down from the top of the window.
    fn y(&self, y: i64) -> f64 {
        f64::from(self.height)
            - (y as f64 - self.window.min.y as f64) * f64::from(self.height)
                / self.window.height() as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rectilis_geom::{Polygon, merge};

    /// A square ring counter-clockwise, as a finding's outline runs.
    fn ring(x0: i64, y0: i64, x1: i64, y1: i64) -> Polygon {
        let p = Point::new;
        Polygon {
            points: vec![p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)],
        }
    }

    /// The pixels of a 256 x 256 picture of 0 to 1280 each way that are not `bg`.
    fn touched(rgb: &[u8], bg: [u8; 3]) -> Vec<(i64, i64)> {
        rgb.as_chunks::<3>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, p)| **p != bg)
            .map(|(i, _)| ((i % 256) as i64, (i / 256) as i64))
            .collect()
    }

    fn square(
        cols: std::ops::RangeInclusive<i64>,
        rows: std::ops::RangeInclusive<i64>,
    ) -> Vec<(i64, i64)> {
        let mut out: Vec<(i64, i64)> = rows
            .flat_map(|y| cols.clone().map(move |x| (x, y)))
            .collect();
        out.sort_by_key(|&(x, y)| (y, x));
        out
    }

    fn sorted(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
        v.sort_by_key(|&(x, y)| (y, x));
        v.dedup();
        v
    }

    const WINDOW: Rect = Rect {
        min: Point { x: 0, y: 0 },
        max: Point { x: 1280, y: 1280 },
    };

    /// Five units a pixel, so the square from 13 to 37 is pixels 2.6 to 7.4 across and 248.6 to
    /// 253.4 down, and the one from 63 to 64 is 12.6 to 12.8 and 243.2 to 243.4, which holds no
    /// pixel's centre: no edge on a pixel's edge or centre. The one from 100 to 150 has every edge
    /// on a pixel's edge, 20 to 30 across and 226 to 236 down, where a line snapped to pixel
    /// centres would be drawn a pixel outside it on two sides. The viewer's test of its overlay
    /// (`tests/gpu.rs`) draws the same three at the same scale and holds them to the same pixels.
    #[test]
    fn a_fill_covers_the_centres_it_holds_and_the_nearest_pixel_of_a_part_holding_none() {
        let mut rgb = vec![0; 256 * 256 * 3];
        let mut picture = Picture::new(&mut rgb, 256, 256, WINDOW);
        for r in [
            ring(13, 13, 37, 37),
            ring(63, 63, 64, 64),
            ring(100, 100, 150, 150),
        ] {
            picture.fill(&merge(&[r]).unwrap(), [0, 0x72, 0xb2], 0.75);
        }
        let mut want = square(3..=6, 249..=252);
        want.push((12, 243));
        want.extend(square(20..=29, 226..=235));
        assert_eq!(touched(&rgb, [0, 0, 0]), sorted(want));
    }

    /// Each edge on the pixels just inside the piece, and a piece under four pixels boxed at nine.
    #[test]
    fn an_outline_is_inside_the_piece_and_a_small_piece_is_boxed() {
        let mut rgb = vec![0; 256 * 256 * 3];
        let mut picture = Picture::new(&mut rgb, 256, 256, WINDOW);
        let findings: Vec<Finding> = [
            ring(13, 13, 37, 37),
            ring(63, 63, 64, 64),
            ring(100, 100, 150, 150),
        ]
        .into_iter()
        .map(|r| Finding::new("S", vec![r]))
        .collect();
        picture.annotate(&findings);
        let frame = |cols: std::ops::RangeInclusive<i64>, rows: std::ops::RangeInclusive<i64>| {
            let (l, r, t, b) = (*cols.start(), *cols.end(), *rows.start(), *rows.end());
            square(cols, rows)
                .into_iter()
                .filter(move |&(x, y)| x == l || x == r || y == t || y == b)
        };
        let want: Vec<_> = frame(2..=7, 248..=253)
            .chain([(12, 243)])
            .chain(frame(8..=16, 239..=247))
            .chain(frame(20..=29, 226..=235))
            .collect();
        assert_eq!(touched(&rgb, [0, 0, 0]), sorted(want));
    }
}
