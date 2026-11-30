// SPDX-License-Identifier: MIT OR Apache-2.0
//! Large synthetic OASIS layouts built from a real GDSII design, streamed through
//! [`OasisStreamWriter`] so that memory is one flattened seed design plus one CBLOCK however big
//! the output is.
//!
//! Both modes make fragmented, shifted copies of the seed's top cell: a seeded random shift of up
//! to 1,000 database units, and every polygon edge split into two to four collinear segments (a
//! rectangle becomes a polygon first). Copies sit on a grid whose pitch leaves a gap wider than
//! the largest shift, so they never overlap. The output is strict OASIS and carries a file
//! property saying it is synthetic (spec §8). Every cell carries an `S_BOUNDING_BOX` (§15.3)
//! computed as the index computes the cell's box, so a reader can trust it for a preview and a
//! test can compare the two.
//!
//! *Flat*: the top is flattened once and each copy's polygons go into one cell `TOP`.
//! *Hierarchical*: every other structure of the seed is written once, unchanged, and each copy is
//! a cell `COPY_<n>` holding the top's own elements (fragmented and shifted, with its placements
//! of the shared cells moved by the same shift); `TOP` places every copy. A copy therefore keeps
//! the seed's instances, so N copies hold N times the seed's instance count.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::rc::Rc;

use rand::{RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rectilis_gds::{
    FlatLayout, FlatText, FlattenOptions, Library, Structure, flatten, parse_library,
    top_structures,
};
use rectilis_geom::{PathSpec, Point, Polygon, Rect, Transform, outline_path, round_points};
use rectilis_oasis::{
    Element, NameRef, OasisStreamWriter, Outline, Placement, PropValue, Property, Rectangle,
    Repetition, SBoundingBox, StreamWriteOptions, Text, cell_from_gds, outline_of, s_bounding_box,
};

/// The largest random shift of a copy, per axis, in database units.
const MAX_SHIFT: i64 = 1_000;
/// Clear space between neighbouring copies on the grid, beyond the seed's own extent.
const GRID_GAP: i64 = 4_096;
/// Segments per full circle for a circle outline, as the index builder uses.
const CIRCLE_SEGMENTS: u32 = 64;
/// Fill squares: side, pitch and layer.
const FILL_SIDE: u64 = 100;
const FILL_PITCH: i64 = 400;
const FILL_LAYER: u64 = 99;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Which shape a generated large file has.
pub enum LargeMode {
    /// The seed's other cells once, a cell `COPY_<n>` per copy of its top, placed by a `TOP` cell
    /// written last.
    Hierarchical,
    /// One cell `TOP` holding every copy's elements.
    Flat,
}

#[derive(Clone, Copy, Debug)]
/// What to generate: how big, in which shape, from which seed.
pub struct LargeOptions {
    /// Stop adding copies once this many bytes have been written; the file ends a little over.
    pub target_bytes: u64,
    /// Hierarchical or flat.
    pub mode: LargeMode,
    /// The seed, so that two runs write the same file.
    pub seed: u64,
    /// Add a 100 x 100 fill square at 400 pitch over each copy, as one repeated rectangle.
    pub fill: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// What was generated.
pub struct LargeReport {
    /// How many bytes were written.
    pub bytes: u64,
    /// How many cells the file holds.
    pub cells: u64,
    /// How many copies of the seed's top it holds.
    pub copies: u64,
}

/// The flattened seed: polygons per layer and its extent.
struct Seed {
    layers: Vec<((u16, u16), Vec<Polygon>)>,
    texts: Vec<FlatText>,
    min: Point,
    width: i64,
    height: i64,
}

/// Counts the bytes handed to the inner writer.
struct Counting<W> {
    inner: W,
    n: Rc<Cell<u64>>,
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let k = self.inner.write(buf)?;
        self.n.set(self.n.get() + k as u64);
        Ok(k)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The box of everything seen so far; `None` while there is nothing.
#[derive(Clone, Copy, Default)]
struct Extent(Option<Rect>);

impl Extent {
    fn add(&mut self, r: Option<Rect>) {
        if let Some(r) = r {
            self.0 = Some(self.0.map_or(r, |b| b.union(&r)));
        }
    }

    /// The property for a cell with this extent: its box, or `Empty` when it has none.
    fn property(&self) -> Property {
        s_bounding_box(&self.0.map_or(SBoundingBox::Empty, SBoundingBox::Known))
    }
}

/// The box of `base` repeated by `rep`, as the index takes it: a grid's extreme offsets are the
/// four corners of the count, an explicit list is tried offset by offset.
fn repeated(base: Rect, rep: Option<&Repetition>) -> Option<Rect> {
    let Some(rep) = rep else {
        return Some(base);
    };
    let mut lo = (0i128, 0i128);
    let mut hi = (0i128, 0i128);
    let mut take = |ox: i128, oy: i128| {
        lo = (lo.0.min(ox), lo.1.min(oy));
        hi = (hi.0.max(ox), hi.1.max(oy));
    };
    let mut grid = |cols: u64, rows: u64, col_step: Point, row_step: Point| {
        let c = i128::from(cols.saturating_sub(1));
        let r = i128::from(rows.saturating_sub(1));
        let (cx, cy) = (c * i128::from(col_step.x), c * i128::from(col_step.y));
        let (rx, ry) = (r * i128::from(row_step.x), r * i128::from(row_step.y));
        take(cx, cy);
        take(rx, ry);
        take(cx + rx, cy + ry);
    };
    match rep {
        Repetition::Grid {
            cols,
            rows,
            col_step,
            row_step,
        } => grid(*cols, *rows, *col_step, *row_step),
        Repetition::Line { count, step } => grid(*count, 1, *step, Point::new(0, 0)),
        Repetition::Explicit { offsets } => {
            for o in offsets {
                take(i128::from(o.x), i128::from(o.y));
            }
        }
    }
    let edge = |base: i64, offset: i128| i64::try_from(i128::from(base).checked_add(offset)?).ok();
    Some(Rect {
        min: Point::new(edge(base.min.x, lo.0)?, edge(base.min.y, lo.1)?),
        max: Point::new(edge(base.max.x, hi.0)?, edge(base.max.y, hi.1)?),
    })
}

/// The box of a polygon's points once a closing point is dropped; `None` for fewer than three
/// distinct points, which the index counts as degenerate and leaves out.
fn polygon_box(points: &[Point]) -> Option<Rect> {
    let points = match points {
        [first, .., last] if first == last => &points[..points.len() - 1],
        _ => points,
    };
    let mut seen: Vec<Point> = Vec::with_capacity(3);
    for p in points {
        if !seen.contains(p) {
            seen.push(*p);
            if seen.len() == 3 {
                break;
            }
        }
    }
    if seen.len() < 3 {
        return None;
    }
    Rect::bounding(points.iter().copied())
}

/// What `e` adds to the box of the cell holding it, as the index scan sees it. `child` gives the
/// box of a placed cell; a cell with no box, or none known, sits at its placement point.
fn element_box(e: &Element, child: &dyn Fn(&str) -> Option<Rect>) -> Option<Rect> {
    match e {
        Element::Polygon(p) => repeated(polygon_box(&p.points)?, p.repetition.as_ref()),
        Element::Path(p) => {
            let spec = PathSpec {
                points: &p.points,
                half_width: p.half_width as f64,
                bgn_ext: p.start_extension as f64,
                end_ext: p.end_extension as f64,
                round_segments: None,
            };
            let outline = round_points(outline_path(&spec).ok()?.into_iter());
            repeated(polygon_box(&outline)?, p.repetition.as_ref())
        }
        Element::Rectangle(_)
        | Element::Trapezoid(_)
        | Element::CTrapezoid(_)
        | Element::Circle(_) => {
            let rep = match e {
                Element::Rectangle(s) => &s.repetition,
                Element::Trapezoid(s) => &s.repetition,
                Element::CTrapezoid(s) => &s.repetition,
                Element::Circle(s) => &s.repetition,
                _ => return None,
            };
            let base = match outline_of(e, CIRCLE_SEGMENTS).ok()?? {
                Outline::Rect(r) => r,
                Outline::Polygon(points) => polygon_box(&points)?,
                Outline::Path { .. } => return None,
            };
            repeated(base, rep.as_ref())
        }
        Element::Text(t) => repeated(
            Rect {
                min: t.at,
                max: t.at,
            },
            t.repetition.as_ref(),
        ),
        Element::Placement(p) => {
            let NameRef::Name(name) = &p.cell else {
                return None;
            };
            let base = match child(name) {
                Some(b) => Transform {
                    mirror_x: p.flip,
                    rotation_deg: p.angle_deg,
                    magnification: p.magnification,
                    dx: p.at.x as f64,
                    dy: p.at.y as f64,
                }
                .apply_rect(&b)?,
                None => Rect {
                    min: p.at,
                    max: p.at,
                },
            };
            repeated(base, p.repetition.as_ref())
        }
        Element::XGeometry(_) => None,
    }
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn read_library(path: &Path) -> io::Result<(Library, String, f64)> {
    let bytes = fs::read(path)?;
    let lib = parse_library(&bytes).map_err(|e| invalid(format!("seed: {e}")))?;
    drop(bytes);
    let top = top_structures(&lib)
        .into_iter()
        .next()
        .ok_or_else(|| invalid("seed has no top structure"))?;
    // Grid steps per micron, as `rectilis rewrite` takes it, whatever the GDSII user unit is.
    let unit = 1e-6 / lib.meters_per_dbu;
    let nearest = unit.round();
    let unit = if nearest >= 1.0 && (unit - nearest).abs() <= nearest * 1e-9 {
        nearest
    } else {
        unit
    };
    if !unit.is_finite() || unit <= 0.0 {
        return Err(invalid("seed has no usable database unit"));
    }
    Ok((lib, top, unit))
}

/// Flattens `top` of `lib`, which is then dropped; for flat mode.
fn flat_seed(lib: Library, top: &str) -> io::Result<Seed> {
    let opts = FlattenOptions {
        max_shapes: u64::MAX,
        max_instances: u64::MAX,
        max_points: u64::MAX,
        ..FlattenOptions::default()
    };
    let FlatLayout { shapes, texts } =
        flatten(&lib, top, &opts).map_err(|e| invalid(format!("seed: {e}")))?;
    drop(lib);
    let mut bbox: Option<(Point, Point)> = None;
    let mut layers = Vec::new();
    for (key, polys) in shapes {
        let polys: Vec<_> = polys.into_iter().filter(|p| p.points.len() >= 3).collect();
        for q in polys.iter().flat_map(|p| &p.points) {
            let (lo, hi) = bbox.get_or_insert((*q, *q));
            *lo = Point::new(lo.x.min(q.x), lo.y.min(q.y));
            *hi = Point::new(hi.x.max(q.x), hi.y.max(q.y));
        }
        if !polys.is_empty() {
            layers.push((key, polys));
        }
    }
    let (min, max) = bbox.ok_or_else(|| invalid("seed has no shapes"))?;
    Ok(Seed {
        layers,
        texts,
        min,
        width: max.x - min.x,
        height: max.y - min.y,
    })
}

/// The extent of structure `s` from its boundaries, boxes, paths (centreline) and the extents of
/// what it places, without flattening. `None` for a structure with no geometry, or one met again
/// while it is being measured (a cycle).
fn extent(
    lib: &HashMap<&str, &Structure>,
    s: &Structure,
    memo: &mut HashMap<String, Option<Rect>>,
    open: &mut HashSet<String>,
) -> Option<Rect> {
    if let Some(r) = memo.get(&s.name) {
        return *r;
    }
    if !open.insert(s.name.clone()) {
        return None;
    }
    let mut pts: Vec<Point> = Vec::new();
    let mut child = |name: &str, t: &Transform, pts: &mut Vec<Point>| {
        let Some(c) = lib.get(name).and_then(|c| extent(lib, c, memo, open)) else {
            return;
        };
        for corner in [
            c.min,
            c.max,
            Point::new(c.min.x, c.max.y),
            Point::new(c.max.x, c.min.y),
        ] {
            pts.push(t.apply(corner));
        }
    };
    for e in &s.elements {
        match e {
            rectilis_gds::Element::Boundary(b) => pts.extend(&b.points),
            rectilis_gds::Element::Box(b) => pts.extend(&b.points),
            rectilis_gds::Element::Path(p) => pts.extend(&p.points),
            rectilis_gds::Element::Sref(r) => {
                let t = placement_transform(&r.strans, r.origin);
                child(&r.sname, &t, &mut pts);
            }
            rectilis_gds::Element::Aref(a) => {
                let (cols, rows) = (f64::from(a.cols.max(1)), f64::from(a.rows.max(1)));
                let (cv, rv) = (
                    (
                        (a.col_point.x - a.origin.x) as f64 / cols,
                        (a.col_point.y - a.origin.y) as f64 / cols,
                    ),
                    (
                        (a.row_point.x - a.origin.x) as f64 / rows,
                        (a.row_point.y - a.origin.y) as f64 / rows,
                    ),
                );
                for (i, j) in [
                    (0.0, 0.0),
                    (cols - 1.0, 0.0),
                    (0.0, rows - 1.0),
                    (cols - 1.0, rows - 1.0),
                ] {
                    let at = Point::new(
                        a.origin.x + (cv.0 * i + rv.0 * j).round() as i64,
                        a.origin.y + (cv.1 * i + rv.1 * j).round() as i64,
                    );
                    let t = placement_transform(&a.strans, at);
                    child(&a.sname, &t, &mut pts);
                }
            }
            _ => {}
        }
    }
    open.remove(&s.name);
    let r = Rect::bounding(pts);
    memo.insert(s.name.clone(), r);
    r
}

fn placement_transform(st: &rectilis_gds::Strans, at: Point) -> Transform {
    Transform {
        mirror_x: st.reflect_x,
        rotation_deg: st.angle_deg,
        magnification: st.mag,
        dx: at.x as f64,
        dy: at.y as f64,
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// `from`, then up to 3 points strictly inside the edge to `to`, on its own line and on the
/// integer lattice, in order. An edge too short for that is left whole.
fn split_edge(rng: &mut ChaCha8Rng, from: Point, to: Point, out: &mut Vec<Point>) {
    out.push(from);
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let g = gcd(dx.unsigned_abs(), dy.unsigned_abs());
    let k = rng.random_range(2..=4u64).min(g);
    if k < 2 {
        return;
    }
    let (step_x, step_y) = (dx / g as i64, dy / g as i64);
    // k near-equal parts, each cut moved by less than half a part, so the cuts stay distinct,
    // in order and strictly inside the edge.
    let part = g / k;
    let jitter = (part - 1) / 2;
    for i in 1..k {
        let c = (i * part + rng.random_range(0..=2 * jitter)) as i64 - jitter as i64;
        out.push(Point::new(from.x + step_x * c, from.y + step_y * c));
    }
}

fn fragment(rng: &mut ChaCha8Rng, poly: &[Point], shift: Point) -> Vec<Point> {
    let mut out = Vec::with_capacity(poly.len() * 3);
    for (i, &a) in poly.iter().enumerate() {
        split_edge(rng, a, poly[(i + 1) % poly.len()], &mut out);
    }
    for p in &mut out {
        *p = Point::new(p.x + shift.x, p.y + shift.y);
    }
    out
}

fn grid_origin(seed: &Seed, cols: u64, n: u64) -> Point {
    Point::new(
        (n % cols) as i64 * (seed.width + GRID_GAP),
        (n / cols) as i64 * (seed.height + GRID_GAP),
    )
}

/// Writes the elements of copy `n`, moved by its random shift and by `origin`.
fn write_copy<W: Write>(
    w: &mut OasisStreamWriter<W>,
    seed: &Seed,
    opts: &LargeOptions,
    n: u64,
    origin: Point,
    extent: &mut Extent,
) -> io::Result<()> {
    let mut rng = copy_rng(opts, n);
    let no_cells = |_: &str| None;
    let shift = moved(random_shift(&mut rng), origin);
    for ((layer, datatype), polys) in &seed.layers {
        for poly in polys {
            let e = Element::Polygon(rectilis_oasis::Polygon {
                layer: u64::from(*layer),
                datatype: u64::from(*datatype),
                points: fragment(&mut rng, &poly.points, shift),
                repetition: None,
                properties: vec![],
            });
            extent.add(element_box(&e, &no_cells));
            w.element(&e)?;
        }
    }
    for t in &seed.texts {
        let e = Element::Text(Text {
            string: NameRef::Name(t.string.clone()),
            layer: u64::from(t.layer),
            texttype: u64::from(t.texttype),
            at: Point::new(t.origin.x + shift.x, t.origin.y + shift.y),
            repetition: None,
            properties: vec![],
        });
        extent.add(element_box(&e, &no_cells));
        w.element(&e)?;
    }
    if opts.fill {
        let e = Element::Rectangle(Rectangle {
            layer: FILL_LAYER,
            datatype: 0,
            at: Point::new(seed.min.x + shift.x, seed.min.y + shift.y),
            width: FILL_SIDE,
            height: FILL_SIDE,
            repetition: Some(Repetition::Grid {
                // At least two squares: a repetition of one is not valid (§7.6).
                cols: ((seed.width / FILL_PITCH + 1) as u64).max(2),
                rows: (seed.height / FILL_PITCH + 1) as u64,
                col_step: Point::new(FILL_PITCH, 0),
                row_step: Point::new(0, FILL_PITCH),
            }),
            properties: vec![],
        });
        extent.add(element_box(&e, &no_cells));
        w.element(&e)?;
    }
    Ok(())
}

fn moved(p: Point, by: Point) -> Point {
    Point::new(p.x + by.x, p.y + by.y)
}

/// A variant of one element of the seed top: moved by `shift`, and a polygon or a plain
/// rectangle fragmented. Repetitions are relative, so they need no change.
fn variant(rng: &mut ChaCha8Rng, e: &Element, shift: Point) -> Element {
    let mut e = e.clone();
    match &mut e {
        Element::Polygon(p) => p.points = fragment(rng, &p.points, shift),
        Element::Rectangle(r) if r.repetition.is_none() => {
            let (x, y) = (r.at.x, r.at.y);
            let (w, h) = (r.width as i64, r.height as i64);
            let corners = [
                Point::new(x, y),
                Point::new(x + w, y),
                Point::new(x + w, y + h),
                Point::new(x, y + h),
            ];
            return Element::Polygon(rectilis_oasis::Polygon {
                layer: r.layer,
                datatype: r.datatype,
                points: fragment(rng, &corners, shift),
                repetition: None,
                properties: std::mem::take(&mut r.properties),
            });
        }
        Element::Rectangle(r) => r.at = moved(r.at, shift),
        Element::Path(p) => p.points.iter_mut().for_each(|q| *q = moved(*q, shift)),
        Element::Placement(p) => p.at = moved(p.at, shift),
        Element::Text(t) => t.at = moved(t.at, shift),
        Element::Trapezoid(t) => t.at = moved(t.at, shift),
        Element::CTrapezoid(t) => t.at = moved(t.at, shift),
        Element::Circle(c) => c.centre = moved(c.centre, shift),
        Element::XGeometry(x) => x.at = moved(x.at, shift),
    }
    e
}

fn copy_rng(opts: &LargeOptions, n: u64) -> ChaCha8Rng {
    ChaCha8Rng::seed_from_u64(opts.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ n)
}

fn random_shift(rng: &mut ChaCha8Rng) -> Point {
    Point::new(
        rng.random_range(-MAX_SHIFT..=MAX_SHIFT),
        rng.random_range(-MAX_SHIFT..=MAX_SHIFT),
    )
}

fn start<W: Write>(out: W, unit: f64, seed_name: &str) -> io::Result<OasisStreamWriter<W>> {
    let mut w = OasisStreamWriter::new(out, "1.0", unit, StreamWriteOptions::default())?;
    w.file_property(&Property {
        name: NameRef::Name("RECTILIS_SYNTHETIC".to_string()),
        values: vec![PropValue::AString(format!(
            "generated by gen-large from {seed_name}; not a real design"
        ))],
        standard: false,
    })?;
    // Every cell has a box (§15.3: 2 is all cells).
    w.file_property(&Property {
        name: NameRef::Name("S_BOUNDING_BOXES_AVAILABLE".to_string()),
        values: vec![PropValue::UInt(2)],
        standard: true,
    })?;
    Ok(w)
}

/// Bytes one copy takes as a cell of its own, to size the grid before the real run.
fn bytes_per_copy(seed: &Seed, unit: f64, opts: &LargeOptions) -> io::Result<u64> {
    let n = Rc::new(Cell::new(0));
    let sink = Counting {
        inner: io::sink(),
        n: n.clone(),
    };
    let mut w = start(sink, unit, "")?;
    w.begin_cell("TOP", &[])?;
    write_copy(
        &mut w,
        seed,
        opts,
        0,
        Point::new(0, 0),
        &mut Extent::default(),
    )?;
    w.end_cell()?;
    w.finish()?;
    Ok(n.get().max(1))
}

/// Generates `out` from the first top structure of the GDSII file `seed_design`; see the module
/// documentation. Memory is the seed (flattened in flat mode) plus one CBLOCK.
pub fn generate_large(
    seed_design: &Path,
    out: &Path,
    opts: &LargeOptions,
) -> io::Result<LargeReport> {
    let (lib, top, unit) = read_library(seed_design)?;
    let seed_name = seed_design
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let written = Rc::new(Cell::new(0));
    let file = Counting {
        inner: BufWriter::with_capacity(1 << 20, File::create(out)?),
        n: written.clone(),
    };
    let mut w = start(file, unit, &seed_name)?;
    let (cells, copies) = match opts.mode {
        LargeMode::Hierarchical => write_hierarchical(&mut w, &written, lib, &top, opts)?,
        LargeMode::Flat => {
            let seed = flat_seed(lib, &top)?;
            let copies = write_flat(&mut w, &written, &seed, unit, opts)?;
            (1, copies)
        }
    };
    let mut file = w.finish()?;
    file.flush()?;
    drop(file);
    Ok(LargeReport {
        bytes: fs::metadata(out)?.len(),
        cells,
        copies,
    })
}

/// The box of each cell of `cells`, from its own elements and the boxes of the cells it places.
/// A cell met again while it is being measured (a cycle) counts as having no box there.
fn shared_boxes(cells: &[rectilis_oasis::Cell]) -> HashMap<String, Option<Rect>> {
    let index: HashMap<&str, usize> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let mut done: HashMap<String, Option<Rect>> = HashMap::with_capacity(cells.len());
    let mut open: HashSet<usize> = HashSet::new();
    for start in 0..cells.len() {
        // Depth-first without recursion: a cell is measured once all it places are done or open.
        let mut stack = vec![start];
        while let Some(&i) = stack.last() {
            let cell = &cells[i];
            if done.contains_key(cell.name.as_str()) {
                stack.pop();
                continue;
            }
            open.insert(i);
            let pending: Vec<usize> = cell
                .elements
                .iter()
                .filter_map(|e| match e {
                    Element::Placement(Placement {
                        cell: NameRef::Name(n),
                        ..
                    }) => index.get(n.as_str()).copied(),
                    _ => None,
                })
                .filter(|j| !done.contains_key(cells[*j].name.as_str()) && !open.contains(j))
                .collect();
            if !pending.is_empty() {
                stack.extend(pending);
                continue;
            }
            let mut extent = Extent::default();
            let child = |name: &str| done.get(name).copied().flatten();
            for e in &cell.elements {
                extent.add(element_box(e, &child));
            }
            done.insert(cell.name.clone(), extent.0);
            open.remove(&i);
            stack.pop();
        }
    }
    done
}

fn write_hierarchical<W: Write>(
    w: &mut OasisStreamWriter<W>,
    written: &Cell<u64>,
    lib: Library,
    top: &str,
    opts: &LargeOptions,
) -> io::Result<(u64, u64)> {
    if let Some(s) = lib
        .structures
        .iter()
        .find(|s| s.name == "TOP" || s.name.starts_with("COPY_"))
    {
        return Err(invalid(format!(
            "seed structure {:?} clashes with the generated TOP and COPY_<n> names",
            s.name
        )));
    }
    let by_name: HashMap<&str, &Structure> = lib
        .structures
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let root = by_name[top];
    let (width, height) = extent(&by_name, root, &mut HashMap::new(), &mut HashSet::new())
        .map(|r| (r.width() as i64, r.height() as i64))
        .ok_or_else(|| invalid("seed has no shapes"))?;
    let top_elements = cell_from_gds(root, 64)
        .map_err(|e| invalid(format!("seed: {e}")))?
        .elements;
    let mut cells = Vec::new();
    for s in lib.structures.iter().filter(|s| s.name != top) {
        cells.push(cell_from_gds(s, 64).map_err(|e| invalid(format!("seed: {e}")))?);
    }
    drop(lib);
    let shared = cells.len() as u64;
    let boxes = shared_boxes(&cells);
    let child = |name: &str| boxes.get(name).copied().flatten();
    for mut cell in cells {
        let extent = boxes.get(cell.name.as_str()).copied().flatten();
        cell.name_properties.push(Extent(extent).property());
        w.write_cell(&cell)?;
    }
    let mut copies = 0u64;
    let mut copy_boxes: Vec<Option<Rect>> = Vec::new();
    while copies == 0 || written.get() < opts.target_bytes {
        let name = format!("COPY_{copies}");
        w.begin_cell(&name, &[])?;
        let mut rng = copy_rng(opts, copies);
        let shift = random_shift(&mut rng);
        let mut extent = Extent::default();
        for e in &top_elements {
            let e = variant(&mut rng, e, shift);
            extent.add(element_box(&e, &child));
            w.element(&e)?;
        }
        w.end_cell()?;
        w.cell_name_properties(&name, &[extent.property()])?;
        copy_boxes.push(extent.0);
        copies += 1;
    }
    let cols = ((copies as f64).sqrt().ceil() as u64).max(1);
    let mut extent = Extent::default();
    w.begin_cell("TOP", &[])?;
    for n in 0..copies {
        let name = format!("COPY_{n}");
        let e = Element::Placement(Placement {
            cell: NameRef::Name(name.clone()),
            at: Point::new(
                (n % cols) as i64 * (width + GRID_GAP),
                (n / cols) as i64 * (height + GRID_GAP),
            ),
            flip: false,
            magnification: 1.0,
            angle_deg: 0.0,
            repetition: None,
            properties: vec![],
        });
        extent.add(element_box(&e, &|c: &str| {
            c.strip_prefix("COPY_")
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| copy_boxes.get(i).copied().flatten())
        }));
        w.element(&e)?;
    }
    w.end_cell()?;
    w.cell_name_properties("TOP", &[extent.property()])?;
    Ok((shared + copies + 1, copies))
}

fn write_flat<W: Write>(
    w: &mut OasisStreamWriter<W>,
    written: &Cell<u64>,
    seed: &Seed,
    unit: f64,
    opts: &LargeOptions,
) -> io::Result<u64> {
    // The copies' grid is fixed before any is written, so the count is estimated from a dry run
    // of one copy into a counting sink.
    let expected = opts
        .target_bytes
        .div_ceil(bytes_per_copy(seed, unit, opts)?);
    let cols = ((expected as f64).sqrt().ceil() as u64).max(1);
    let mut copies = 0u64;
    let mut extent = Extent::default();
    w.begin_cell("TOP", &[])?;
    while copies == 0 || written.get() < opts.target_bytes {
        write_copy(
            w,
            seed,
            opts,
            copies,
            grid_origin(seed, cols, copies),
            &mut extent,
        )?;
        copies += 1;
    }
    w.end_cell()?;
    w.cell_name_properties("TOP", &[extent.property()])?;
    Ok(copies)
}
