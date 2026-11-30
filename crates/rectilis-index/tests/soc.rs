// SPDX-License-Identifier: MIT OR Apache-2.0
//! A view looking into a placement deep in the generated system on chip (`FIXTURES.md`,
//! `soc/soc-1g.oas`: 14 levels, arrays, bit cells mirrored and turned), at a level of detail: the
//! cell looked into draws exactly what a query of that one copy on its own draws, with hidden cells
//! too, and hiding a leaf keeps the level of detail.
//!
//! The file is not committed. A run without it fails, naming it, unless `RECTILIS_SKIP_SOC=1`
//! says to skip; the index is built once into the usual place (`RECTILIS_INDEX_DIR`).
use std::path::PathBuf;

use rectilis_geom::{Point, Rect, Transform};
use rectilis_index::build::IndexOptions;
use rectilis_index::model::{CellId, Control, Rep};
use rectilis_index::pick::{PathStep, RepCopy, copy_offset};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{
    HiddenCells, Query, QueryContext, QueryEvent, QueryOptions, QueryStats, Side,
};
use rectilis_index::{Index, open_or_build};

fn soc() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .expect("HOME, to find the fixture under");
    let p = home.join(".cache/cae/fixtures/soc/soc-1g.oas");
    if p.exists() {
        return Some(p);
    }
    assert!(
        std::env::var("RECTILIS_SKIP_SOC").as_deref() == Ok("1"),
        "{} is not there: write it with gen-soc (FIXTURES.md), or set RECTILIS_SKIP_SOC=1 to \
         skip these tests",
        p.display()
    );
    eprintln!("skipped: {} is not there", p.display());
    None
}

/// Everything a query sends, in an order of its own, so two answers that hold the same things
/// compare equal however they were sent.
fn answer(
    idx: &Index,
    q: &Query,
    opts: &QueryOptions,
    ctx: QueryContext<'_>,
) -> (Vec<String>, QueryStats) {
    let mut out = Vec::new();
    let stats = idx
        .query_with(q, opts, ctx, &mut |e: QueryEvent| {
            match e {
                QueryEvent::Shapes(b) => {
                    for w in b.starts.windows(2) {
                        out.push(format!(
                            "shape {:?} {:?}",
                            b.key,
                            &b.points[w[0] as usize..w[1] as usize]
                        ));
                    }
                }
                QueryEvent::CellBoxes(v) => out.extend(v.iter().map(|b| format!("box {b:?}"))),
                QueryEvent::Densities(v) => out.extend(v.iter().map(|d| format!("density {d:?}"))),
                QueryEvent::Coverage(v) => out.extend(v.iter().map(|g| format!("grid {g:?}"))),
                QueryEvent::Repeated(r) => out.push(format!("repeated {r:?}")),
                QueryEvent::Texts(v) => out.extend(v.iter().map(|t| format!("text {t:?}"))),
                QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
            }
            Control::Continue
        })
        .unwrap();
    out.sort();
    (out, stats)
}

/// A chain from `top` down to a placement of `target`, as `Index::context_path` finds a view's: at
/// each level a placement of a cell that is `target` or places it, a copy of a repetition past
/// the first (the middle one), and, among the placements of `target` itself, a mirrored or turned
/// one when there is one.
fn chain_to(idx: &Index, top: CellId, target: CellId) -> Vec<PathStep> {
    let above = HiddenCells::new(idx, &[target]).unwrap();
    let mut out = Vec::new();
    let mut at = top;
    let mut transform = Transform::IDENTITY;
    while at != target {
        let mut options = Vec::new();
        idx.instances(at, &mut |inst| {
            if above.reaches(inst.child) {
                options.push(inst);
            }
            Control::Continue
        })
        .unwrap();
        // Rather a repetition, and at the target a turned or mirrored placement.
        let score = |i: &rectilis_index::model::Instance| {
            let turned = i.placement.mirror_x || i.placement.angle_deg != 0.0;
            (i.child == target && turned, i.rep.is_some())
        };
        let inst = options
            .iter()
            .max_by_key(|i| score(i))
            .expect("a way down")
            .clone();
        let copy = match &inst.rep {
            None => RepCopy::Single,
            Some(Rep::Grid { cols, rows, .. }) => RepCopy::Grid {
                col: cols / 2,
                row: rows / 2,
            },
            Some(Rep::Explicit(o)) => RepCopy::Listed(o[o.len() / 2]),
        };
        let off: Point = copy_offset(inst.rep.as_ref(), copy).unwrap();
        transform = inst.placement.transform(off).then(&transform);
        out.push(PathStep {
            parent: at,
            cell: inst.child,
            placement: inst.placement,
            copy,
            transform,
        });
        at = inst.child;
    }
    out
}

/// `steps` as the `context` of a view document, for a run of `rectilis render --view` to time.
fn context_json(idx: &Index, steps: &[PathStep]) -> String {
    let one = |s: &PathStep| {
        let p = &s.placement;
        let name = idx.cell(s.cell).unwrap().name;
        let mut out = format!(r#"{{"cell": "{name}", "at": [{}, {}]"#, p.at.x, p.at.y);
        if p.mirror_x {
            out.push_str(r#", "mirror_x": true"#);
        }
        if p.angle_deg != 0.0 {
            out.push_str(&format!(r#", "angle": {}"#, p.angle_deg));
        }
        match s.copy {
            RepCopy::Single => {}
            RepCopy::Grid { col, row } => out.push_str(&format!(r#", "copy": [{col}, {row}]"#)),
            RepCopy::Listed(o) => out.push_str(&format!(r#", "offset": [{}, {}]"#, o.x, o.y)),
        }
        out + "}"
    };
    steps.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// The cell looked into at the end of `path`, drawn by the full pass of a view and by a query of
/// that copy on its own, each at a level of detail with about 1,000 pixels across the copy, and
/// with `hidden` left out: the same answer.
fn inside_is_the_copy(
    idx: &Index,
    top: CellId,
    path: &[PathStep],
    hidden: Option<&HiddenCells>,
) -> (QueryStats, Vec<String>) {
    let last = path.last().unwrap();
    let bbox = idx.cell(last.cell).unwrap().bbox.unwrap();
    let window: Rect = last.transform.apply_rect(&bbox).unwrap();
    let min_feature = (window.max_side() / 1_000).max(1);
    let opts = QueryOptions::with_lod();
    let view = Query {
        region: Some(window),
        min_feature,
        texts: false,
        ..Query::flat(top)
    };
    let alone = Query {
        transform: last.transform,
        ..Query::flat(last.cell)
    };
    let alone = Query {
        region: view.region,
        min_feature,
        texts: false,
        ..alone
    };
    let cache = QueryCache::new(64 << 20);
    let inside = QueryContext {
        cache: Some(&cache),
        hidden,
        context: Some((path, Side::Inside)),
        ..QueryContext::default()
    };
    let (a, stats) = answer(idx, &view, &opts, inside);
    let plain = QueryContext {
        cache: Some(&cache),
        hidden,
        ..QueryContext::default()
    };
    let (b, _) = answer(idx, &alone, &opts, plain);
    assert!(!a.is_empty(), "the copy looked into draws something");
    assert_eq!(a.len(), b.len(), "{} things against {}", a.len(), b.len());
    assert!(a == b, "the cell looked into is not the copy on its own");
    (stats, a)
}

#[test]
fn soc_a_copy_deep_in_arrays_looked_into_draws_as_itself_at_a_level_of_detail() {
    let Some(src) = soc() else { return };
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.cell_by_name("TOP").expect("the soc's top");
    let bit = idx.cell_by_name("BIT").expect("the bit cell");
    let path = chain_to(&idx, top, bit);
    assert!(path.len() >= 3, "{path:?}");
    eprintln!(
        "the chain, as a view's context: [{}]",
        context_json(&idx, &path)
    );
    // A copy of an array other than the first, and the bit cell mirrored or turned.
    assert!(
        path.iter().any(|s| match s.copy {
            RepCopy::Grid { col, row } => (col, row) != (0, 0),
            RepCopy::Listed(o) => o.x != 0 || o.y != 0,
            RepCopy::Single => false,
        }),
        "{path:?}"
    );
    let end = &path[path.len() - 1].placement;
    assert!(end.mirror_x || end.angle_deg != 0.0, "{path:?}");
    // Every level from the third down, the last a single bit cell.
    for n in 3..=path.len() {
        inside_is_the_copy(&idx, top, &path[..n], None);
    }
}

#[test]
fn soc_hiding_a_leaf_keeps_the_level_of_detail_inside_a_copy() {
    let Some(src) = soc() else { return };
    let (idx, _) = open_or_build(&src, None, &IndexOptions::default(), &mut |_| {}).unwrap();
    let top = idx.cell_by_name("TOP").expect("the soc's top");
    // CT under an SRAM bank, in every bit cell; FILL_1 in a logic block, two levels above it.
    for (name, under) in [("CT", "SRAM_BANK"), ("FILL_1", "FILL_1")] {
        let target = idx.cell_by_name(under).expect("the cell to look into");
        let mut path = chain_to(&idx, top, target);
        if under == name {
            path.truncate(path.len().saturating_sub(2).max(3));
        }
        eprintln!("{name}: [{}]", context_json(&idx, &path));
        let (plain, drawn) = inside_is_the_copy(&idx, top, &path, None);
        let hidden = HiddenCells::of_names(&idx, &[name.to_string()]).unwrap();
        let (stats, left) = inside_is_the_copy(&idx, top, &path, Some(&hidden));
        assert!(left != drawn, "hiding {name} took nothing out of {path:?}");
        assert!(
            stats.instances_visited <= 2 * plain.instances_visited + 1_000,
            "{name}: {stats:?} against {plain:?}"
        );
    }
}
