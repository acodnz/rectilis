// SPDX-License-Identifier: MIT OR Apache-2.0
//! Flattening a structure hierarchy into polygons and texts in top-cell coordinates.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rectilis_geom::{Point, Polygon, Transform};

use crate::path::{outline_f64, round_points};
use crate::{Element, GdsError, Library, Strans, Structure};

/// Limits and settings for [`flatten`].
///
/// Each limit bounds one kind of work, so a small or malformed file cannot make [`flatten`]
/// run or allocate without end:
///
/// - `max_depth` bounds recursion: how many references deep the walk may go.
/// - `max_instances` bounds time: how many SREF and AREF placements are visited.
/// - `max_shapes` bounds the number of output polygons and texts.
/// - `max_points` bounds output memory: the vertices of all output polygons together.
/// - `round_segments` (clamped to 1024) bounds the vertices one round path end adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlattenOptions {
    /// The deepest reference nesting allowed below the top structure (the top is depth 0).
    pub max_depth: u32,
    /// Segments per full circle for round path ends; each end uses half of them. Values above
    /// [`crate::MAX_ROUND_SEGMENTS`] (1024) are clamped to it.
    pub round_segments: u32,
    /// The most polygons and texts (together) the flattened layout may hold.
    pub max_shapes: u64,
    /// The most SREF and AREF instance visits allowed, counting instances an array skips
    /// because they provably emit nothing.
    pub max_instances: u64,
    /// The most polygon vertices (summed over every output polygon) the flattened layout may
    /// hold. Texts are not charged here; they count against `max_shapes`.
    pub max_points: u64,
}

impl Default for FlattenOptions {
    fn default() -> Self {
        Self {
            max_depth: 64,
            round_segments: 64,
            max_shapes: 50_000_000,
            max_instances: 200_000_000,
            max_points: 200_000_000,
        }
    }
}

/// A text label in top-cell coordinates. Its own STRANS does not affect `origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatText {
    /// The LAYER the label is on.
    pub layer: u16,
    /// The TEXTTYPE, the label's equivalent of a datatype.
    pub texttype: u16,
    /// The text itself.
    pub string: String,
    /// Where the label sits, in top-cell coordinates.
    pub origin: Point,
}

/// Every shape of a flattened hierarchy, keyed by `(layer, datatype)` (boxes use the boxtype).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlatLayout {
    /// The polygons of each `(layer, datatype)`, in top-cell
    /// coordinates. A box contributes under its boxtype.
    pub shapes: BTreeMap<(u16, u16), Vec<Polygon>>,
    /// Every text label, in top-cell coordinates.
    pub texts: Vec<FlatText>,
}

/// Flattens structure `top` and everything it references.
///
/// This is an oracle and small-file tool: it builds the whole flat layout in memory, which is
/// what the reference comparison and the tests need. It is not the path the M2 on-disk index
/// uses, and it is not meant for full-chip files. [`FlattenOptions`] says what each limit
/// bounds.
///
/// Boundaries and boxes with fewer than three distinct points, and paths with fewer than two
/// distinct points or zero width, are skipped. NODE elements are ignored.
///
/// Known limits of this implementation:
///
/// - When several structures share a name, every reference (and `top`) resolves to the first
///   definition in the file; the others are ignored. The index refuses such a file.
/// - Recursion uses the native stack, one frame per level, so a very large `max_depth` on a
///   deep reference chain can overflow the stack instead of returning
///   [`GdsError::DepthExceeded`]. The default of 64 is safe.
/// - A path with a negative (absolute) width is outlined at `width.abs()` in its own structure
///   and then transformed like any other shape, so it still scales with the magnification of
///   the references above it. Whether other readers do the same is unverified.
/// - Output winding is not normalised: polygons keep the vertex order they were written with,
///   and path outlines are clockwise in their own structure. A mirrored placement reverses
///   either.
///
/// Errors: [`GdsError::UnknownStructure`] for a missing top or child, [`GdsError::CycleDetected`]
/// naming the first structure entered twice on one reference chain,
/// [`GdsError::DepthExceeded`] when nesting goes deeper than `opts.max_depth`, and
/// [`GdsError::TooManyShapes`] when the output would hold more than `opts.max_shapes`
/// polygons and texts, and [`GdsError::TooManyInstances`] when the walk would visit more than
/// `opts.max_instances` SREF and AREF instances, and [`GdsError::TooManyPoints`] when the
/// output polygons would hold more than `opts.max_points` vertices.
pub fn flatten(lib: &Library, top: &str, opts: &FlattenOptions) -> Result<FlatLayout, GdsError> {
    let mut by_name: HashMap<&str, &Structure> = HashMap::new();
    for s in &lib.structures {
        by_name.entry(s.name.as_str()).or_insert(s);
    }
    let root = *by_name
        .get(top)
        .ok_or_else(|| GdsError::UnknownStructure(top.to_string()))?;
    let mut f = Flattener {
        by_name,
        opts,
        visiting: HashSet::new(),
        out: FlatLayout::default(),
        shapes: 0,
        instances: 0,
        points: 0,
    };
    f.visiting.insert(top);
    f.walk(root, &Transform::IDENTITY, 0)?;
    Ok(f.out)
}

/// Names of structures that no structure references through SREF or AREF, sorted ascending.
pub fn top_structures(lib: &Library) -> Vec<String> {
    let referenced: HashSet<&str> = lib
        .structures
        .iter()
        .flat_map(|s| &s.elements)
        .filter_map(|e| match e {
            Element::Sref(r) => Some(r.sname.as_str()),
            Element::Aref(a) => Some(a.sname.as_str()),
            _ => None,
        })
        .collect();
    lib.structures
        .iter()
        .map(|s| s.name.as_str())
        .filter(|n| !referenced.contains(n))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(String::from)
        .collect()
}

/// The transform of an instance in its parent: reflect about x, magnify, rotate CCW, then
/// translate by `(dx, dy)`.
fn local_transform(st: &Strans, dx: f64, dy: f64) -> Transform {
    Transform {
        mirror_x: st.reflect_x,
        rotation_deg: st.angle_deg,
        magnification: st.mag,
        dx,
        dy,
    }
}

/// The global transform of an instance: `local.then(parent)`, after which an absolute
/// magnification (`abs_mag`) replaces the composed magnification with `st.mag`, and an absolute
/// angle (`abs_angle`) replaces the composed rotation with `st.angle_deg`. The composed
/// displacement and mirror flag are kept, so the instance is still placed where the parent puts
/// it; only its own size or orientation ignores the parent's.
fn instance_transform(st: &Strans, dx: f64, dy: f64, parent: &Transform) -> Transform {
    let mut t = local_transform(st, dx, dy).then(parent);
    if st.abs_mag {
        t.magnification = st.mag;
    }
    if st.abs_angle {
        t.rotation_deg = normalise_deg(st.angle_deg);
    }
    t
}

/// An angle in `[0, 360)`; `rem_euclid` alone can return exactly 360.0 for tiny negatives.
fn normalise_deg(deg: f64) -> f64 {
    let r = deg.rem_euclid(360.0);
    if r >= 360.0 { 0.0 } else { r }
}

fn distinct_count(points: &[Point]) -> usize {
    points.iter().collect::<BTreeSet<_>>().len()
}

struct Flattener<'a> {
    by_name: HashMap<&'a str, &'a Structure>,
    opts: &'a FlattenOptions,
    /// Structures on the current reference chain.
    visiting: HashSet<&'a str>,
    out: FlatLayout,
    /// Polygons and texts emitted so far.
    shapes: u64,
    /// Instance visits so far, including those an array skipped.
    instances: u64,
    /// Polygon vertices emitted so far.
    points: u64,
}

impl<'a> Flattener<'a> {
    fn walk(&mut self, s: &'a Structure, t: &Transform, depth: u32) -> Result<(), GdsError> {
        for e in &s.elements {
            match e {
                Element::Boundary(b) => self.polygon(b.layer, b.datatype, &b.points, t)?,
                Element::Box(b) => self.polygon(b.layer, b.boxtype, &b.points, t)?,
                Element::Path(p) => match outline_f64(p, self.opts.round_segments) {
                    Ok(pts) => {
                        self.charge_polygon(pts.len())?;
                        let points = round_points(pts.into_iter().map(|(x, y)| t.apply_f64(x, y)));
                        self.push(p.layer, p.datatype, Polygon { points });
                    }
                    Err(GdsError::DegeneratePath(_)) => {}
                    Err(other) => return Err(other),
                },
                Element::Text(x) => {
                    self.count_shape()?;
                    self.out.texts.push(FlatText {
                        layer: x.layer,
                        texttype: x.texttype,
                        string: x.string.clone(),
                        origin: t.apply(x.origin),
                    });
                }
                Element::Node(_) => {}
                Element::Sref(r) => {
                    let gt = instance_transform(&r.strans, r.origin.x as f64, r.origin.y as f64, t);
                    let child = self.enter(&r.sname, depth)?;
                    self.count_instances(1)?;
                    self.walk(child, &gt, depth + 1)?;
                    self.leave(child);
                }
                Element::Aref(a) => {
                    // Checks run once per array, even an empty one, so a missing child is
                    // still reported. Instances are walked lazily: a malformed array header
                    // must not make us allocate cols * rows transforms up front.
                    let child = self.enter(&a.sname, depth)?;
                    let (ox, oy) = (a.origin.x as f64, a.origin.y as f64);
                    let (cols, rows) = (f64::from(a.cols), f64::from(a.rows));
                    let col_step = (
                        (a.col_point.x as f64 - ox) / cols,
                        (a.col_point.y as f64 - oy) / cols,
                    );
                    let row_step = (
                        (a.row_point.x as f64 - ox) / rows,
                        (a.row_point.y as f64 - oy) / rows,
                    );
                    let total = u64::from(a.cols) * u64::from(a.rows);
                    let mut visited = 0u64;
                    'array: for c in 0..a.cols {
                        for r in 0..a.rows {
                            let (shapes_before, instances_before) = (self.shapes, self.instances);
                            self.count_instances(1)?;
                            visited += 1;
                            let (c, r) = (f64::from(c), f64::from(r));
                            let dx = ox + c * col_step.0 + r * row_step.0;
                            let dy = oy + c * col_step.1 + r * row_step.1;
                            let gt = instance_transform(&a.strans, dx, dy, t);
                            self.walk(child, &gt, depth + 1)?;
                            // How many shapes an instance emits, and every error the walk
                            // can raise, do not depend on the instance transform, and all
                            // instances of one array sit at the same depth. So when the
                            // first instance emitted nothing, the rest emit nothing too:
                            // skip them, but still charge the instance limit for them.
                            if visited == 1 && self.shapes == shapes_before {
                                let per_instance = self.instances - instances_before;
                                self.count_instances((total - 1).saturating_mul(per_instance))?;
                                break 'array;
                            }
                        }
                    }
                    self.leave(child);
                }
            }
        }
        Ok(())
    }

    /// Looks up `name` and puts it on the current reference chain, checking existence, cycles
    /// and depth. Pair with [`Self::leave`].
    fn enter(&mut self, name: &str, depth: u32) -> Result<&'a Structure, GdsError> {
        let child = *self
            .by_name
            .get(name)
            .ok_or_else(|| GdsError::UnknownStructure(name.to_string()))?;
        let key = child.name.as_str();
        if self.visiting.contains(key) {
            return Err(GdsError::CycleDetected(key.to_string()));
        }
        if depth + 1 > self.opts.max_depth {
            return Err(GdsError::DepthExceeded {
                limit: self.opts.max_depth,
            });
        }
        self.visiting.insert(key);
        Ok(child)
    }

    fn leave(&mut self, child: &'a Structure) {
        self.visiting.remove(child.name.as_str());
    }

    fn polygon(
        &mut self,
        layer: u16,
        datatype: u16,
        points: &[Point],
        t: &Transform,
    ) -> Result<(), GdsError> {
        if distinct_count(points) < 3 {
            return Ok(());
        }
        let mut pts = points;
        if pts.len() > 1 && pts.first() == pts.last() {
            pts = &pts[..pts.len() - 1];
        }
        self.charge_polygon(pts.len())?;
        let poly = Polygon {
            points: pts.to_vec(),
        };
        self.push(layer, datatype, poly.transformed(t));
        Ok(())
    }

    /// Counts `n` instance visits, failing if that passes the limit. Saturating, so absurd
    /// nested arrays cannot overflow.
    fn count_instances(&mut self, n: u64) -> Result<(), GdsError> {
        let total = self.instances.saturating_add(n);
        if total > self.opts.max_instances {
            return Err(GdsError::TooManyInstances {
                limit: self.opts.max_instances,
            });
        }
        self.instances = total;
        Ok(())
    }

    /// Counts one more output shape, failing before it is stored if that passes the limit.
    fn count_shape(&mut self) -> Result<(), GdsError> {
        if self.shapes >= self.opts.max_shapes {
            return Err(GdsError::TooManyShapes {
                limit: self.opts.max_shapes,
            });
        }
        self.shapes += 1;
        Ok(())
    }

    /// Charges one output polygon of `vertices` vertices against the shape and point limits,
    /// before anything for it is allocated. A path outline may lose a few vertices to rounding
    /// afterwards; it is charged for the vertices it had before.
    fn charge_polygon(&mut self, vertices: usize) -> Result<(), GdsError> {
        self.count_shape()?;
        let total = self.points.saturating_add(vertices as u64);
        if total > self.opts.max_points {
            return Err(GdsError::TooManyPoints {
                limit: self.opts.max_points,
            });
        }
        self.points = total;
        Ok(())
    }

    /// Stores a polygon already charged with [`Self::charge_polygon`].
    fn push(&mut self, layer: u16, datatype: u16, poly: Polygon) {
        self.out
            .shapes
            .entry((layer, datatype))
            .or_default()
            .push(poly);
    }
}
