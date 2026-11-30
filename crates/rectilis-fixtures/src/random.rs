// SPDX-License-Identifier: MIT OR Apache-2.0
//! Seeded random libraries: a DAG of structures with Manhattan geometry and orthogonal references.

use rand::{Rng, RngExt, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rectilis_gds::{Aref, Boundary, Element, Library, Sref, Strans, Structure};
use rectilis_geom::Point;

/// Cap on flattened boundary instances per structure, so deep random DAGs cannot explode. The
/// top's forced reference to its predecessor is the one exception (see [`random_library`]).
const MAX_FLAT_SHAPES: u64 = 20_000;

fn strans(rng: &mut impl Rng) -> Strans {
    Strans {
        reflect_x: rng.random_bool(0.5),
        angle_deg: f64::from(rng.random_range(0..4) * 90),
        ..Strans::default()
    }
}

fn pt(rng: &mut impl Rng, range: i64) -> Point {
    Point::new(
        rng.random_range(-range..=range),
        rng.random_range(-range..=range),
    )
}

fn boundary(rng: &mut impl Rng) -> Element {
    let (x0, y0) = (rng.random_range(-5000..5000), rng.random_range(-5000..5000));
    let (w, h) = (rng.random_range(1..2000), rng.random_range(1..2000));
    let (x1, y1) = (x0 + w, y0 + h);
    let points = if rng.random_bool(0.3) && w > 1 && h > 1 {
        // An L shape: the rectangle with its top-right quarter removed.
        let (mx, my) = (x0 + w / 2, y0 + h / 2);
        [(x0, y0), (x1, y0), (x1, my), (mx, my), (mx, y1), (x0, y1)]
            .map(|(x, y)| Point::new(x, y))
            .to_vec()
    } else {
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
            .map(|(x, y)| Point::new(x, y))
            .to_vec()
    };
    Element::Boundary(Boundary {
        layer: rng.random_range(0..8),
        datatype: rng.random_range(0..3),
        points,
        properties: vec![],
    })
}

/// Rotates `(x, y)` by a multiple of 90 degrees counter-clockwise.
fn rotate(x: i64, y: i64, angle_deg: f64) -> (i64, i64) {
    match angle_deg as i64 {
        90 => (-y, x),
        180 => (-x, -y),
        270 => (y, -x),
        _ => (x, y),
    }
}

fn name(i: usize) -> String {
    format!("S{i:02}")
}

/// Builds a random library from `seed`: 5 to 30 structures, `S00` the lowest in the DAG, each
/// referencing only lower-indexed ones. The top (last) structure always references its immediate
/// predecessor. Same seed, same library.
pub fn random_library(seed: u64) -> Library {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let count = rng.random_range(5..=30usize);
    let mut flat = vec![0u64; count];
    let mut structures = Vec::with_capacity(count);
    for i in 0..count {
        let mut elements = Vec::new();
        for _ in 0..rng.random_range(0..=50) {
            elements.push(boundary(&mut rng));
        }
        flat[i] = elements.len() as u64;
        if i > 0 {
            let is_top = i == count - 1;
            let refs = rng.random_range(usize::from(is_top)..=10);
            for r in 0..refs {
                // The top's first reference is always to its immediate predecessor and is
                // exempt from the cap, so every random top holds at least one level of
                // hierarchy. The predecessor's own count is already capped and later
                // references still respect the cap, so the top flattens to at most
                // 16 * MAX_FLAT_SHAPES shapes (a 4 x 4 array) plus its own boundaries.
                let forced = is_top && r == 0;
                let target = if forced {
                    i - 1
                } else {
                    rng.random_range(0..i)
                };
                let as_array = rng.random_bool(0.3);
                let (cols, rows) = if as_array {
                    (rng.random_range(1..=4u16), rng.random_range(1..=4u16))
                } else {
                    (1, 1)
                };
                let mult = u64::from(cols) * u64::from(rows);
                if !forced && flat[i] + mult * flat[target] > MAX_FLAT_SHAPES {
                    continue;
                }
                flat[i] += mult * flat[target];
                let origin = pt(&mut rng, 20_000);
                let st = strans(&mut rng);
                if as_array {
                    let (dx, dy) = (rng.random_range(1..3000), rng.random_range(1..3000));
                    let (cx, cy) = rotate(i64::from(cols) * dx, 0, st.angle_deg);
                    let (rx, ry) = rotate(0, i64::from(rows) * dy, st.angle_deg);
                    elements.push(Element::Aref(Aref {
                        sname: name(target),
                        strans: st,
                        cols,
                        rows,
                        origin,
                        col_point: Point::new(origin.x + cx, origin.y + cy),
                        row_point: Point::new(origin.x + rx, origin.y + ry),
                        properties: vec![],
                    }));
                } else {
                    elements.push(Element::Sref(Sref {
                        sname: name(target),
                        strans: st,
                        origin,
                        properties: vec![],
                    }));
                }
            }
        }
        structures.push(Structure {
            name: name(i),
            elements,
        });
    }
    Library {
        name: format!("RANDOM_{seed}"),
        user_units_per_dbu: 1e-3,
        meters_per_dbu: 1e-9,
        structures,
    }
}

/// The structure a random library is meant to be read from: the last, highest in the DAG.
pub fn random_top(lib: &Library) -> String {
    lib.structures
        .last()
        .map(|s| s.name.clone())
        .unwrap_or_default()
}
