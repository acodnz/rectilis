// SPDX-License-Identifier: MIT OR Apache-2.0
use std::cell::Cell;
use std::sync::Arc;

use rectilis_geom::{Point, Rect};
use rectilis_index::model::{CellId, Control, LayerKey};
use rectilis_index::query::{
    CellBox, CoverageGrid, Cut, Density, GridLayer, Orient, QueryEvent, ShapeBatch, TextHit,
};
use rectilis_viewer::scene::{
    BlockSlot, CoverageBlock, MAX_SCENE_SLOTS, MAX_SCENE_TEXTS, SceneBuilder, SceneOutline,
    SceneVertex, SlotTable, TextKind, TileScene, name_fits, scene_digest,
};
use rectilis_viewer::style::FILL_ALPHA;
use rectilis_viewer::tilekey::TileKey;

fn key(layer: u64) -> LayerKey {
    LayerKey { layer, datatype: 0 }
}

fn tile(level: i8, ix: i64, iy: i64) -> TileKey {
    TileKey { level, ix, iy }
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

fn slots(n: u64) -> SlotTable {
    SlotTable::new((0..n).map(key).collect())
}

fn batch(layer: u64, polygons: &[&[(i64, i64)]]) -> QueryEvent {
    let mut starts = vec![0u32];
    let mut points = Vec::new();
    for p in polygons {
        points.extend(p.iter().map(|&(x, y)| Point::new(x, y)));
        starts.push(points.len() as u32);
    }
    QueryEvent::Shapes(ShapeBatch {
        key: key(layer),
        starts,
        points,
    })
}

fn rect_points(x0: i64, y0: i64, x1: i64, y1: i64) -> Vec<(i64, i64)> {
    vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

fn always(_: u64) -> bool {
    true
}

/// Runs `events` through a builder for `k` over `n` layer slots.
fn build(k: TileKey, n: u64, events: &[QueryEvent]) -> TileScene {
    let table = slots(n);
    let mut b = SceneBuilder::new(k, 7, &table, &always);
    for e in events {
        assert_eq!(b.event(e), Control::Continue);
    }
    b.finish()
}

/// Twice the signed area of the triangle `i` of the scene.
fn tri_twice_area(s: &TileScene, i: usize) -> f64 {
    let at = |j: usize| {
        let v: &SceneVertex = &s.vertices[s.indices[i * 3 + j] as usize];
        (f64::from(v.pos[0]), f64::from(v.pos[1]))
    };
    let (a, b, c) = (at(0), at(1), at(2));
    ((b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1)).abs()
}

fn drawn_area(s: &TileScene) -> f64 {
    (0..s.indices.len() / 3)
        .map(|i| tri_twice_area(s, i) / 2.0)
        .sum()
}

fn cell_at(s: &TileScene, slot: BlockSlot, x: usize, y: usize) -> u8 {
    s.coverage
        .iter()
        .find(|b| b.slot == slot && b.bx == (x / 32) as i8 && b.by == (y / 32) as i8)
        .map_or(0, |b| b.cells[(y % 32) * 32 + x % 32])
}

#[test]
fn rectangle_is_two_triangles() {
    let r = rect_points(10, 20, 110, 70);
    let s = build(tile(0, 0, 0), 2, &[batch(1, &[&r])]);
    assert_eq!(s.stats.failed, 0);
    assert_eq!(s.vertices.len(), 4);
    assert_eq!(s.indices.len(), 6);
    assert_eq!(
        (s.stats.rects, s.stats.triangles, s.stats.polygons),
        (1, 2, 1)
    );
    assert!((drawn_area(&s) - 5000.0).abs() < 1e-9);
    for v in &s.vertices {
        assert_eq!(v.slot, 1);
        assert_eq!(v.alpha, FILL_ALPHA);
    }
    // A rectangle written with repeated and collinear points is still a rectangle.
    let fragmented = [
        (10, 20),
        (10, 20),
        (60, 20),
        (110, 20),
        (110, 70),
        (10, 70),
        (10, 45),
    ];
    let s = build(tile(0, 0, 0), 2, &[batch(1, &[&fragmented])]);
    assert_eq!(
        (s.vertices.len(), s.indices.len(), s.stats.rects),
        (4, 6, 1)
    );
}

#[test]
fn triangle_area_equals_clipped_area() {
    // A U shape that leaves the tile on the right and the top; the tile is 256 dbu on a side and
    // polygons are cut to it grown by 1 px.
    let u = [
        (50, 50),
        (400, 50),
        (400, 400),
        (300, 400),
        (300, 150),
        (150, 150),
        (150, 400),
        (50, 400),
    ];
    let s = build(tile(0, 0, 0), 1, &[batch(0, &[&u])]);
    assert_eq!(s.stats.failed, 0);
    // Inside [-1, 257]: the base is x 50..257, y 50..150; the left leg is x 50..150, y 150..257;
    // the right leg starts at x 300, past the tile.
    let expected = (257.0 - 50.0) * 100.0 + 100.0 * (257.0 - 150.0);
    assert!(
        (drawn_area(&s) - expected).abs() < 1e-6,
        "{} vs {expected}",
        drawn_area(&s)
    );
    for v in &s.vertices {
        assert!((-1.0..=257.0).contains(&v.pos[0]) && (-1.0..=257.0).contains(&v.pos[1]));
    }
}

#[test]
fn even_odd_hole_is_empty() {
    // An outer square and an inner one traced as one ring, joined by a bridge: the inner square
    // is a hole under even-odd.
    let ring = [
        (0, 0),
        (200, 0),
        (200, 200),
        (0, 200),
        (0, 100),
        (50, 100),
        (50, 150),
        (150, 150),
        (150, 50),
        (50, 50),
        (50, 100),
        (0, 100),
    ];
    let s = build(tile(0, 0, 0), 1, &[batch(0, &[&ring])]);
    assert_eq!(s.stats.failed, 0);
    assert!((drawn_area(&s) - (40_000.0 - 10_000.0)).abs() < 1e-6);
    // No triangle covers the middle of the hole.
    let hole = (100.0f64, 100.0f64);
    for i in 0..s.indices.len() / 3 {
        let p = |j: usize| {
            let v = s.vertices[s.indices[i * 3 + j] as usize].pos;
            (f64::from(v[0]), f64::from(v[1]))
        };
        let (a, b, c) = (p(0), p(1), p(2));
        let side = |u: (f64, f64), v: (f64, f64)| {
            (v.0 - u.0) * (hole.1 - u.1) - (v.1 - u.1) * (hole.0 - u.0)
        };
        let (d1, d2, d3) = (side(a, b), side(b, c), side(c, a));
        let inside = (d1 > 0.0 && d2 > 0.0 && d3 > 0.0) || (d1 < 0.0 && d2 < 0.0 && d3 < 0.0);
        assert!(!inside, "triangle {i} covers the hole");
    }
    // The same square traced twice in one direction has winding 2: empty under even-odd.
    let twice = [
        (0, 0),
        (100, 0),
        (100, 100),
        (0, 100),
        (0, 0),
        (100, 0),
        (100, 100),
        (0, 100),
    ];
    let s = build(tile(0, 0, 0), 1, &[batch(0, &[&twice])]);
    assert_eq!(s.stats.failed, 0);
    assert!(drawn_area(&s) < 1e-9, "{}", drawn_area(&s));
}

#[test]
fn tiny_polygon_goes_to_coverage() {
    // Half a pixel in area, one pixel across: it is added to the coverage of its pixel.
    let t = [(10, 10), (11, 10), (10, 11)];
    let s = build(tile(0, 0, 0), 2, &[batch(1, &[&t])]);
    assert_eq!(s.stats.failed, 0);
    assert!(s.vertices.is_empty() && s.indices.is_empty());
    assert_eq!(s.stats.polygons, 1);
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 10, 10), 128);
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 11, 10), 0);
    // Exactly two pixels across is still tiny; just over is drawn.
    let two = rect_points(20, 20, 22, 22);
    let over = [(20, 20), (23, 20), (20, 23)];
    let s = build(tile(0, 0, 0), 2, &[batch(1, &[&two]), batch(1, &[&over])]);
    assert_eq!(s.vertices.len(), 3);
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 20, 20), 255);
    // Coverage over one pixel adds up and is capped at one.
    let a = rect_points(5, 5, 6, 6);
    let s = build(tile(0, 0, 0), 2, &[batch(0, &[&a, &a])]);
    assert_eq!(cell_at(&s, BlockSlot::Layer(0), 5, 5), 255);
}

#[test]
fn density_and_grid_coverage_match_render() {
    let d = QueryEvent::Densities(vec![Density {
        key: key(2),
        bbox: rect(0, 0, 64, 64),
        count: 9,
        area: 2048,
    }]);
    let s = build(tile(0, 0, 0), 4, &[d]);
    assert!(s.vertices.is_empty());
    assert_eq!(s.stats.summaries, 1);
    assert_eq!(s.stats.over_cap_summaries, 0);
    for (x, y) in [(0, 0), (63, 63), (31, 32), (40, 10)] {
        assert_eq!(cell_at(&s, BlockSlot::Layer(2), x, y), 128, "({x}, {y})");
    }
    assert_eq!(cell_at(&s, BlockSlot::Layer(2), 64, 0), 0);
    // Four blocks have content; the ring of empty blocks around them (the tile's margin pixel,
    // which the renderer reads and covers) comes with them.
    let with_content = |s: &TileScene| {
        s.coverage
            .iter()
            .filter(|b| b.cells.iter().any(|&c| c != 0))
            .count()
    };
    assert_eq!(with_content(&s), 4);
    assert_eq!(s.coverage.len(), 16);

    // A grid: 4 x 4 cells over (0, 0)-(128, 128), cell values as a share of `top`.
    let mut cells = vec![0u8; 16];
    cells[0] = 255; // (0, 0): full
    cells[5] = 51; // (1, 1): a fifth
    cells[3] = 255; // (3, 0)
    let g = QueryEvent::Coverage(vec![CoverageGrid {
        bbox: rect(0, 0, 128, 128),
        side: 4,
        orient: Orient::default(),
        layers: Arc::from(vec![
            GridLayer {
                key: Some(key(1)),
                cells: cells.into_boxed_slice(),
                top: 255,
                count: 3,
            },
            GridLayer {
                key: None,
                cells: vec![255u8; 16].into_boxed_slice(),
                top: 255,
                count: 1,
            },
        ]),
    }]);
    let s = build(tile(0, 0, 0), 4, &[g]);
    assert!(s.vertices.is_empty());
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 10, 10), 255);
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 40, 40), 51);
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 100, 10), 255);
    assert_eq!(cell_at(&s, BlockSlot::Layer(1), 40, 10), 0);
    // `key: None` is the neutral buffer.
    assert_eq!(cell_at(&s, BlockSlot::Neutral, 70, 70), 255);
    assert_eq!(cell_at(&s, BlockSlot::Neutral, 130, 70), 0);
    // The neutral blocks come before the layers'.
    assert_eq!(s.coverage.first().map(|b| b.slot), Some(BlockSlot::Neutral));

    // A grid flipped in x reads its cells from the far side.
    let mut cells = vec![0u8; 4];
    cells[0] = 200;
    let flipped = QueryEvent::Coverage(vec![CoverageGrid {
        bbox: rect(0, 0, 64, 64),
        side: 2,
        orient: Orient {
            swap: false,
            flip_x: true,
            flip_y: false,
        },
        layers: Arc::from(vec![GridLayer {
            key: Some(key(0)),
            cells: cells.into_boxed_slice(),
            top: 200,
            count: 1,
        }]),
    }]);
    let s = build(tile(0, 0, 0), 1, &[flipped]);
    assert_eq!(cell_at(&s, BlockSlot::Layer(0), 40, 10), 255);
    assert_eq!(cell_at(&s, BlockSlot::Layer(0), 10, 10), 0);
}

#[test]
fn single_cell_box_gets_outline() {
    let b = |count, area| {
        QueryEvent::CellBoxes(vec![CellBox {
            cell: CellId(3),
            bbox: rect(20, 20, 120, 100),
            count,
            area,
            child_area: 0,
            cut: Cut::Detail,
        }])
    };
    let s = build(tile(0, 0, 0), 1, &[b(1, None)]);
    assert_eq!(
        s.outlines,
        vec![SceneOutline {
            rect: [20.5, 20.5, 119.5, 99.5],
            depth_cut: false,
        }]
    );
    assert!(s.vertices.is_empty());
    // The neutral buffer holds the box, never less than a quarter covered.
    assert_eq!(cell_at(&s, BlockSlot::Neutral, 50, 50), 64);
    // Several copies, a node summary, and a box under three pixels get none.
    assert!(build(tile(0, 0, 0), 1, &[b(2, None)]).outlines.is_empty());
    assert!(
        build(tile(0, 0, 0), 1, &[b(1, Some(5))])
            .outlines
            .is_empty()
    );
    let small = QueryEvent::CellBoxes(vec![CellBox {
        cell: CellId(3),
        bbox: rect(20, 20, 22, 90),
        count: 1,
        area: None,
        child_area: 0,
        cut: Cut::Detail,
    }]);
    assert!(build(tile(0, 0, 0), 1, &[small]).outlines.is_empty());
    // A node with no area leaves nothing to show.
    assert!(
        build(tile(0, 0, 0), 1, &[b(4, Some(0))])
            .coverage
            .is_empty()
    );
}

/// The two reasons go to separate coverage buffers, so a pixel both cover shows one laid over
/// the other rather than one colour at the summed coverage (ADR 0003).
#[test]
fn a_depth_cut_has_a_coverage_buffer_of_its_own() {
    let cut = |c| {
        QueryEvent::CellBoxes(vec![CellBox {
            cell: CellId(9),
            bbox: rect(0, 0, 100, 100),
            count: 4,
            area: None,
            child_area: 5000,
            cut: c,
        }])
    };
    let s = build(tile(0, 0, 0), 1, &[cut(Cut::Depth)]);
    assert_eq!(cell_at(&s, BlockSlot::DepthCut, 10, 10), 64);
    assert_eq!(cell_at(&s, BlockSlot::Neutral, 10, 10), 0);
    // A depth cut is flat: the same box as a summary is fully covered (4 x 5,000 over 10,000),
    // and as a depth cut it is the floor of a quarter, stored as 0.25 x 255 rounded.
    let summary = build(tile(0, 0, 0), 1, &[cut(Cut::Detail)]);
    assert_eq!(cell_at(&summary, BlockSlot::Neutral, 10, 10), 255);
    assert_eq!(cell_at(&summary, BlockSlot::DepthCut, 10, 10), 0);
    // Both at once: two buffers, each with its own coverage, the neutral one listed first.
    let both = build(tile(0, 0, 0), 1, &[cut(Cut::Detail), cut(Cut::Depth)]);
    assert_eq!(cell_at(&both, BlockSlot::Neutral, 10, 10), 255);
    assert_eq!(cell_at(&both, BlockSlot::DepthCut, 10, 10), 64);
    let slots: Vec<BlockSlot> = both.coverage.iter().map(|b| b.slot).collect();
    assert_eq!(slots.first(), Some(&BlockSlot::Neutral));
    assert!(slots.contains(&BlockSlot::DepthCut));
    // The other two reasons are summaries, not depth cuts.
    for c in [Cut::Cycle, Cut::Preview] {
        let s = build(tile(0, 0, 0), 1, &[cut(c)]);
        assert_eq!(cell_at(&s, BlockSlot::DepthCut, 10, 10), 0, "{c:?}");
        assert_eq!(cell_at(&s, BlockSlot::Neutral, 10, 10), 255, "{c:?}");
    }
}

/// The outline is the second channel that tells a depth cut from a summary, so it is marked for
/// its colour and it is there however many copies the box stands for.
#[test]
fn a_depth_cut_outline_is_marked_and_an_array_still_gets_one() {
    let cut = |c, count| {
        QueryEvent::CellBoxes(vec![CellBox {
            cell: CellId(3),
            bbox: rect(20, 20, 120, 100),
            count,
            area: None,
            child_area: 0,
            cut: c,
        }])
    };
    let s = build(tile(0, 0, 0), 1, &[cut(Cut::Depth, 1)]);
    assert_eq!(
        s.outlines,
        vec![SceneOutline {
            rect: [20.5, 20.5, 119.5, 99.5],
            depth_cut: true,
        }]
    );
    // Seven copies the depth closed are one closed region and keep the outline.
    let array = build(tile(0, 0, 0), 1, &[cut(Cut::Depth, 7)]);
    assert_eq!(array.outlines.len(), 1);
    assert!(array.outlines[0].depth_cut);
    // The same array summarised by the zoom has none, and a single summarised copy is not marked.
    assert!(
        build(tile(0, 0, 0), 1, &[cut(Cut::Detail, 7)])
            .outlines
            .is_empty()
    );
    let one = build(tile(0, 0, 0), 1, &[cut(Cut::Detail, 1)]);
    assert_eq!(one.outlines.len(), 1);
    assert!(!one.outlines[0].depth_cut);
}

#[test]
fn cell_box_coverage_follows_child_area() {
    let table = slots(1);
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &always);
    let e = QueryEvent::CellBoxes(vec![CellBox {
        cell: CellId(9),
        bbox: rect(0, 0, 100, 100),
        count: 4,
        area: None,
        child_area: 5000,
        cut: Cut::Detail,
    }]);
    assert_eq!(b.event(&e), Control::Continue);
    let s = b.finish();
    // 4 x 5000 over 10,000 is full coverage.
    assert_eq!(cell_at(&s, BlockSlot::Neutral, 10, 10), 255);
}

#[test]
fn far_tile_vertices_are_exact() {
    // A rectangle at tile pixels (16, 32)-(200, 96), written in database units for each tile.
    for (level, ix, iy) in [
        (0i8, 1i64 << 40, -(1i64 << 41)),
        (0, -5_000_000_000, 7),
        (3, 1 << 50, 1 << 49),
        (-3, 1 << 55, -(1 << 54)),
        (-10, 1 << 50, -(1 << 50)),
        (20, 1 << 36, 1 << 35),
        (-8, -3, 4),
    ] {
        // dbu per pixel is 2^level, so make the pixel offsets whole database units.
        let (px0, py0, px1, py1) = (16i64, 32i64, 200i64, 96i64);
        let to_dbu = |origin: i64, px: i64| -> Option<i64> {
            let o = i128::from(origin) * 256;
            let v = if level >= 0 {
                (o + i128::from(px)) << level
            } else {
                let s = -level;
                if (i128::from(px) & ((1i128 << s) - 1)) != 0 || o & ((1i128 << s) - 1) != 0 {
                    return None;
                }
                (o + i128::from(px)) >> s
            };
            i64::try_from(v).ok()
        };
        let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
            to_dbu(ix, px0),
            to_dbu(iy, py0),
            to_dbu(ix, px1),
            to_dbu(iy, py1),
        ) else {
            continue;
        };
        let r = rect_points(x0, y0, x1, y1);
        // Drawn as a rectangle and, with a notch, as a tessellated polygon.
        let s = build(tile(level, ix, iy), 1, &[batch(0, &[&r])]);
        assert_eq!(s.stats.failed, 0);
        let mut got: Vec<[f32; 2]> = s.vertices.iter().map(|v| v.pos).collect();
        got.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(
            got,
            vec![[16.0, 32.0], [16.0, 96.0], [200.0, 32.0], [200.0, 96.0]],
            "level {level} tile ({ix}, {iy})"
        );
    }
}

#[test]
fn fractional_levels_snap_to_an_eighth_of_a_pixel() {
    // Level 1: 2 dbu a pixel. x = 3 dbu is pixel 1.5, and 1/8 px steps are 1/4 dbu, so every
    // whole dbu sits on the snap grid; at level 4 (16 dbu a pixel) 1 dbu is 1/16 px, which rounds.
    let r = rect_points(3, 5, 41, 61);
    let s = build(tile(1, 0, 0), 1, &[batch(0, &[&r])]);
    let mut xs: Vec<f32> = s.vertices.iter().map(|v| v.pos[0]).collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_eq!(xs, vec![1.5, 1.5, 20.5, 20.5]);
    let s = build(
        tile(4, 0, 0),
        1,
        &[batch(0, &[&rect_points(24, 40, 1000, 2000)])],
    );
    for v in &s.vertices {
        let q = v.pos[0] * 8.0;
        assert_eq!(q, q.round());
    }
}

#[test]
fn huge_polygon_is_clipped_to_tile() {
    let big = 1_000_000_000_000_000_000i64;
    let notched = [
        (-big, -big),
        (big, -big),
        (big, big),
        (0, big / 2),
        (-big, big),
    ];
    let s = build(tile(0, 0, 0), 1, &[batch(0, &[&notched])]);
    assert_eq!(s.stats.failed, 0);
    assert!(!s.vertices.is_empty());
    for v in &s.vertices {
        assert!((-1.0..=257.0).contains(&v.pos[0]), "{:?}", v.pos);
        assert!((-1.0..=257.0).contains(&v.pos[1]), "{:?}", v.pos);
    }
    assert!((drawn_area(&s) - 258.0 * 258.0).abs() < 1e-6);
    // A huge rectangle is clipped too, at a fine level where the margin is whole dbu.
    let s = build(
        tile(-10, 5, 5),
        1,
        &[batch(0, &[&rect_points(-big, -big, big, big)])],
    );
    assert_eq!(s.stats.failed, 0);
    assert_eq!(s.vertices.len(), 4);
    for v in &s.vertices {
        assert!(
            v.pos[0].abs() < 2048.0 && v.pos[1].abs() < 2048.0,
            "{:?}",
            v.pos
        );
    }
    // Entirely outside the tile: nothing.
    let s = build(
        tile(0, 0, 0),
        1,
        &[batch(0, &[&rect_points(1000, 1000, 2000, 2000)])],
    );
    assert!(s.vertices.is_empty());
}

#[test]
fn texts_capped_at_256() {
    assert_eq!(MAX_SCENE_TEXTS, 256);
    let hits: Vec<TextHit> = (0..300)
        .map(|i| TextHit {
            key: key(1),
            string: format!("T{i}"),
            at: Point::new(i % 250, 10),
        })
        .collect();
    let s = build(tile(0, 0, 0), 2, &[QueryEvent::Texts(hits)]);
    assert_eq!(s.texts.len(), 256);
    assert_eq!(s.texts_dropped, 44);
    assert_eq!(s.texts[0].string, "T0");
    assert_eq!(s.texts[0].pos, [0.0, 10.0]);
    assert_eq!(s.texts[0].kind, TextKind::Label { slot: 1 });
    // Texts outside the tile are not this tile's, and are not counted as dropped.
    let far = TextHit {
        key: key(0),
        string: "far".into(),
        at: Point::new(5000, 10),
    };
    let s = build(tile(0, 0, 0), 1, &[QueryEvent::Texts(vec![far])]);
    assert!(s.texts.is_empty() && s.texts_dropped == 0);
}

#[test]
fn many_layers_stay_under_slot_cap() {
    assert_eq!(MAX_SCENE_SLOTS, 64);
    let densities: Vec<Density> = (0..300)
        .map(|l| Density {
            key: key(l),
            bbox: rect(10, 10, 50, 50),
            count: 4,
            area: 800,
        })
        .collect();
    let s = build(tile(0, 0, 0), 300, &[QueryEvent::Densities(densities)]);
    assert_eq!(s.stats.failed, 0);
    let mut used: Vec<BlockSlot> = s.coverage.iter().map(|b| b.slot).collect();
    used.sort();
    used.dedup();
    assert!(used.len() <= 65, "{} slots", used.len());
    assert_eq!(used.len(), 64);
    assert_eq!(s.stats.summaries, 300);
    assert_eq!(s.stats.over_cap_summaries, 300 - 64);
    // Each over-cap summary is a rectangle at its strength, in its own slot.
    assert_eq!(s.vertices.len(), 4 * (300 - 64));
    assert_eq!(s.indices.len(), 6 * (300 - 64));
    let v = s.vertices.iter().find(|v| v.slot == 200).expect("slot 200");
    assert!((v.alpha - FILL_ALPHA * 0.5).abs() < 1e-6);
    assert!(s.vertices.iter().all(|v| v.slot >= 64));
    assert!(s.vertices.iter().all(|v| (10.0..=50.0).contains(&v.pos[0])));
}

#[test]
fn scene_charge_refusal_stops_cleanly() {
    let table = slots(2);
    let granted = Cell::new(0u64);
    let charge = |n: u64| {
        if granted.get() + n > 2_000 {
            return false;
        }
        granted.set(granted.get() + n);
        true
    };
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &charge);
    let mut stopped = false;
    for i in 0..200 {
        let r = rect_points(i, i, i + 30, i + 30);
        if b.event(&batch(1, &[&r])) == Control::Stop {
            stopped = true;
            break;
        }
    }
    assert!(stopped, "a budget of 2,000 bytes must be refused");
    // Stopped for good: more events change nothing and also stop.
    assert_eq!(
        b.event(&batch(1, &[&rect_points(0, 0, 9, 9)])),
        Control::Stop
    );
    assert!(b.charged() <= 2_000);
    let s = b.finish();
    assert!(s.over_budget);
    assert_eq!(s.stats.failed, 0);

    // A tessellation is charged at SCENE_BYTES_PER_VERTEX a vertex before it runs.
    let seen = Cell::new(0u64);
    let spy = |n: u64| {
        seen.set(seen.get() + n);
        true
    };
    let zig: Vec<(i64, i64)> = (0..100)
        .map(|i| (i * 2, if i % 2 == 0 { 0 } else { 50 }))
        .chain([(198, 100), (0, 100)])
        .collect();
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &spy);
    assert_eq!(b.event(&batch(0, &[&zig])), Control::Continue);
    assert!(seen.get() >= 102 * rectilis_viewer::scene::SCENE_BYTES_PER_VERTEX);
    assert!(!b.finish().over_budget);

    // A refusal on the very first charge leaves an empty, flagged scene.
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &|_| false);
    let _ = b.event(&batch(0, &[&zig]));
    let s = b.finish();
    assert!(s.over_budget && s.vertices.is_empty());
}

#[test]
fn scene_digest_is_stable() {
    let events = || {
        vec![
            batch(
                0,
                &[&rect_points(10, 10, 90, 60), &[(5, 5), (80, 5), (40, 90)]],
            ),
            QueryEvent::Densities(vec![Density {
                key: key(1),
                bbox: rect(0, 0, 100, 100),
                count: 3,
                area: 4000,
            }]),
            QueryEvent::Texts(vec![TextHit {
                key: key(0),
                string: "A".into(),
                at: Point::new(7, 8),
            }]),
        ]
    };
    let a = build(tile(0, 0, 0), 2, &events());
    let b = build(tile(0, 0, 0), 2, &events());
    assert_eq!(scene_digest(&a), scene_digest(&b));
    assert_eq!(
        scene_digest(&a),
        0x3f1a11e21690c2f6,
        "pinned digest: update it when the scene format or the tessellator changes"
    );
    // Every input moves it.
    let mut e = events();
    e.pop();
    assert_ne!(scene_digest(&a), scene_digest(&build(tile(0, 0, 0), 2, &e)));
    assert_ne!(
        scene_digest(&a),
        scene_digest(&build(tile(0, 1, 0), 2, &events()))
    );
    let table = slots(2);
    let c = SceneBuilder::new(tile(0, 0, 0), 8, &table, &always).finish();
    let d = SceneBuilder::new(tile(0, 0, 0), 7, &table, &always).finish();
    assert_ne!(scene_digest(&c), scene_digest(&d));
}

#[test]
fn bytes_counts_every_buffer_and_a_big_scene_is_representable() {
    let s = build(
        tile(0, 0, 0),
        1,
        &[batch(0, &[&rect_points(10, 10, 90, 60)])],
    );
    let blocks = std::mem::size_of::<CoverageBlock>() as u64;
    assert_eq!(
        s.bytes(),
        4 * 16 + 6 * 4 + s.coverage.len() as u64 * (blocks + 1024)
    );
    assert_eq!(s.bytes(), 88);
    // 100,000 rectangles is 8.4 MiB: over the upload cap of one frame, and still a scene.
    let mut starts = vec![0u32];
    let mut points = Vec::new();
    for i in 0..100_000i64 {
        let (x, y) = (i % 200, (i / 200) % 200);
        points.extend([
            Point::new(x, y),
            Point::new(x + 3, y),
            Point::new(x + 3, y + 3),
            Point::new(x, y + 3),
        ]);
        starts.push(points.len() as u32);
    }
    let big = QueryEvent::Shapes(ShapeBatch {
        key: key(0),
        starts,
        points,
    });
    let s = build(tile(0, 0, 0), 1, &[big]);
    assert_eq!(s.stats.failed, 0);
    assert_eq!(s.vertices.len(), 400_000);
    assert!(s.bytes() > 8 << 20, "{}", s.bytes());
}

#[test]
fn a_tile_with_no_address_is_an_empty_scene() {
    let s = build(tile(100, 0, 0), 1, &[batch(0, &[&rect_points(0, 0, 9, 9)])]);
    assert!(s.vertices.is_empty() && !s.over_budget);
}

#[test]
fn unknown_layers_use_slot_zero() {
    let s = build(
        tile(0, 0, 0),
        2,
        &[batch(99, &[&rect_points(0, 0, 90, 90)])],
    );
    assert!(s.vertices.iter().all(|v| v.slot == 0));
}

#[test]
fn deps_travel_with_the_scene() {
    let table = slots(1);
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &always);
    b.set_deps(Some(vec![(CellId(1), 4), (CellId(2), 9)]));
    let s = b.finish();
    assert_eq!(s.deps, Some(vec![(CellId(1), 4), (CellId(2), 9)]));
    assert!(!s.over_budget);
}

/// A sawtooth of `n` vertices along x from 0 to `n` database units, closed far above.
fn sawtooth(n: usize) -> Vec<Point> {
    let mut pts: Vec<Point> = (0..n as i64 - 2)
        .map(|i| Point::new(i, 100 * (i % 2)))
        .collect();
    pts.push(Point::new(n as i64, 500));
    pts.push(Point::new(0, 500));
    pts
}

/// A layer's summary and a tiny polygon, both inside the tile.
fn small_summaries(layer: u64) -> Vec<QueryEvent> {
    vec![
        QueryEvent::Densities(vec![Density {
            key: key(layer),
            bbox: rect(10, 10, 50, 50),
            count: 4,
            area: 800,
        }]),
        batch(layer, &[&[(100, 100), (101, 100), (100, 101)]]),
    ]
}

#[test]
fn slot_cap_is_per_tile_in_arrival_order() {
    // 70 layers in one tile: the first 64 to arrive have coverage, the other six are rectangles.
    let events: Vec<QueryEvent> = (0..70).flat_map(small_summaries).collect();
    let s = build(tile(0, 0, 0), 70, &events);
    assert_eq!(s.stats.failed, 0);
    let mut used: Vec<BlockSlot> = s.coverage.iter().map(|b| b.slot).collect();
    used.sort();
    used.dedup();
    assert_eq!(used.len(), 64);
    assert_eq!(s.stats.over_cap_summaries, 12);
    // A density and a tiny polygon of each of the six, a rectangle apiece.
    assert_eq!(s.vertices.len(), 4 * 12);
    assert!(s.vertices.iter().all(|v| (64..70).contains(&v.slot)));

    // Arrival order, not the layer's position, decides: layer 69 arriving first has coverage and
    // layer 0 arriving last is a rectangle.
    let events: Vec<QueryEvent> = (0..70).rev().flat_map(small_summaries).collect();
    let s = build(tile(0, 0, 0), 70, &events);
    assert!(s.coverage.iter().any(|b| b.slot == BlockSlot::Layer(69)));
    assert!(!s.coverage.iter().any(|b| b.slot == BlockSlot::Layer(0)));
    assert!(s.vertices.iter().all(|v| v.slot < 6));
    // Which layers have coverage does not depend on anything but the events.
    assert_eq!(
        scene_digest(&s),
        scene_digest(&build(
            tile(0, 0, 0),
            70,
            &(0..70).rev().flat_map(small_summaries).collect::<Vec<_>>()
        ))
    );

    // 70 layers, but each tile sees only a few of them (the layer list is long, a tile's share
    // of it is not): no tile draws a rectangle, whatever the layers' positions.
    for t in 0..70u64 {
        let layers = [t, (t + 1) % 70, (t + 33) % 70];
        let events: Vec<QueryEvent> = layers.into_iter().flat_map(small_summaries).collect();
        let s = build(tile(0, 0, 0), 70, &events);
        assert_eq!(s.stats.over_cap_summaries, 0, "tile {t}");
        assert!(s.vertices.is_empty(), "tile {t}");
        for l in layers {
            assert!(
                s.coverage
                    .iter()
                    .any(|b| b.slot == BlockSlot::Layer(l as u32)),
                "tile {t} layer {l}"
            );
        }
    }
}

#[test]
fn slot_cap_counts_grids_and_ignores_summaries_off_the_tile() {
    // 64 layers whose summaries lie off the tile take no slot, so a layer after them has one.
    let mut events: Vec<QueryEvent> = (0..64)
        .map(|l| {
            QueryEvent::Densities(vec![Density {
                key: key(l),
                bbox: rect(5000, 5000, 5100, 5100),
                count: 1,
                area: 100,
            }])
        })
        .collect();
    events.extend(small_summaries(69));
    let s = build(tile(0, 0, 0), 70, &events);
    assert_eq!(s.stats.over_cap_summaries, 0);
    assert!(s.coverage.iter().any(|b| b.slot == BlockSlot::Layer(69)));
}

/// A grid over `-512..512` x `0..256` (four by four cells of 256 x 64) holding layers `layers`,
/// each covered only in its leftmost column, `-512..-256`: off tile `(0, 0, 0)` and its pixel of
/// margin, while the grid's box meets the tile.
fn grid_covered_off_the_tile(layers: std::ops::Range<u64>) -> QueryEvent {
    QueryEvent::Coverage(vec![CoverageGrid {
        bbox: rect(-512, 0, 512, 256),
        side: 4,
        orient: Orient::default(),
        layers: layers
            .map(|l| GridLayer {
                key: Some(key(l)),
                cells: (0..16).map(|i| if i % 4 == 0 { 200 } else { 0 }).collect(),
                top: 255,
                count: 1,
            })
            .collect::<Vec<_>>()
            .into(),
    }])
}

#[test]
fn a_grid_covered_only_off_the_tile_takes_no_slot() {
    // The grid's box meets the tile, but none of its covered cells does: nothing is drawn and no
    // slot is used.
    let s = build(tile(0, 0, 0), 1, &[grid_covered_off_the_tile(0..1)]);
    assert!(s.coverage.is_empty());
    assert_eq!(s.stats.over_cap_summaries, 0);
    assert!(s.vertices.is_empty());

    // 64 such layers first, then 64 layers really in the tile: all 64 keep their coverage.
    let mut events = vec![grid_covered_off_the_tile(0..64)];
    events.extend((64..128).flat_map(small_summaries));
    let s = build(tile(0, 0, 0), 128, &events);
    assert_eq!(s.stats.over_cap_summaries, 0);
    assert!(s.vertices.is_empty());
    for l in 64..128u32 {
        assert!(
            s.coverage.iter().any(|b| b.slot == BlockSlot::Layer(l)),
            "layer {l}"
        );
    }
    assert!(
        !s.coverage
            .iter()
            .any(|b| matches!(b.slot, BlockSlot::Layer(l) if l < 64))
    );
}

#[test]
fn tessellation_room_is_charged_before_it_is_allocated() {
    let table = slots(1);
    // A zigzag of a thousand kept points needs about 28 KB of scene on top of the polygon.
    let zig: Vec<(i64, i64)> = (0..1000)
        .map(|i| (i / 4, if i % 2 == 0 { 0 } else { 40 + i / 25 }))
        .chain([(250, 200), (0, 200)])
        .collect();
    let granted = Cell::new(0u64);
    let limit = 20_000;
    let charge = |n: u64| {
        if granted.get() + n > limit {
            return false;
        }
        granted.set(granted.get() + n);
        true
    };
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &charge);
    assert_eq!(b.event(&batch(0, &[&zig])), Control::Stop);
    assert!(b.charged() <= limit);
    let s = b.finish();
    assert!(s.over_budget && s.vertices.is_empty() && s.indices.is_empty());
    // Charged is what the buffers will hold: a roomy budget builds, and what it charged covers the
    // scene (the vertices and indices by capacity) with the transient charge on top.
    let spy = Cell::new(0u64);
    let ok = |n: u64| {
        spy.set(spy.get() + n);
        true
    };
    let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &ok);
    assert_eq!(b.event(&batch(0, &[&zig])), Control::Continue);
    let charged = b.charged();
    let s = b.finish();
    assert!(!s.over_budget && s.stats.failed == 0 && !s.vertices.is_empty());
    assert!(charged >= s.bytes(), "{charged} < {}", s.bytes());
}

#[test]
fn only_kept_vertices_are_charged_for_a_polygon_spanning_tiles() {
    // 2 million vertices along 2 million database units: every tile of 256 keeps about 260 of
    // them. At the default budget's share (256 MiB) each builds; charging the 2 million at
    // SCENE_BYTES_PER_VERTEX would come to 384 MB and refuse them all.
    let n = 2_000_000usize;
    let ev = QueryEvent::Shapes(ShapeBatch {
        key: key(0),
        starts: vec![0, n as u32],
        points: sawtooth(n),
    });
    let table = slots(1);
    let limit = 256u64 << 20;
    assert!(n as u64 * rectilis_viewer::scene::SCENE_BYTES_PER_VERTEX > limit);
    for ix in [0i64, 1, 500, 7000] {
        let granted = Cell::new(0u64);
        let charge = |n: u64| {
            if granted.get() + n > limit {
                return false;
            }
            granted.set(granted.get() + n);
            true
        };
        let mut b = SceneBuilder::new(tile(0, ix, 0), 1, &table, &charge);
        assert_eq!(b.event(&ev), Control::Continue, "tile {ix}");
        let charged = b.charged();
        let s = b.finish();
        assert!(!s.over_budget && s.stats.failed == 0, "tile {ix}");
        assert!(!s.vertices.is_empty(), "tile {ix}");
        // The cut copies of the 2 million, and little else.
        let clip = n as u64 * rectilis_viewer::scene::CLIP_BYTES_PER_VERTEX;
        assert!(charged <= clip + (1 << 20), "tile {ix}: {charged}");
    }
}

/// The measurement behind `SCENE_BYTES_PER_VERTEX`: `RECTILIS_COUNT_HEAP=1 cargo test --release
/// --features count-heap -p rectilis-viewer --test scene -- --ignored measure_scene_bytes_per_vertex
/// --nocapture`.
#[cfg(feature = "count-heap")]
mod measure {
    use super::*;

    #[global_allocator]
    static HEAP: rectilis_heap::Heap = rectilis_heap::Heap;

    /// `n` vertices, none collinear with its neighbours and none repeated, on the 1/8 pixel
    /// lattice of the tile at level 3 (one database unit is 1/8 px): parallel staircases a step
    /// apart joined into one snake, so the polygon is simple.
    fn snake(n: usize) -> Vec<Point> {
        let mut pts = Vec::with_capacity(n + 8);
        let mut up = true;
        let mut k = 1i64;
        while pts.len() < n && k < 2040 {
            let len = 2040 - k;
            let stairs =
                (0..len).flat_map(|i| [Point::new(i + 1, i + k), Point::new(i + 2, i + k)]);
            if up {
                pts.extend(stairs);
            } else {
                let v: Vec<Point> = stairs.collect();
                pts.extend(v.into_iter().rev());
            }
            up = !up;
            k += 2;
        }
        pts.truncate(n);
        pts
    }

    #[test]
    #[ignore = "measurement"]
    fn measure_clip_bytes_per_vertex() {
        rectilis_heap::start_from_env();
        assert!(
            rectilis_heap::peak_bytes().is_some(),
            "run with RECTILIS_COUNT_HEAP=1"
        );
        let table = slots(1);
        let mut rows = Vec::new();
        for n in [400_000usize, 800_000, 1_600_000, 2_000_000] {
            let ev = QueryEvent::Shapes(ShapeBatch {
                key: key(0),
                starts: vec![0, n as u32],
                points: sawtooth(n),
            });
            let mut b = SceneBuilder::new(tile(0, 0, 0), 1, &table, &always);
            assert_eq!(b.event(&ev), Control::Continue);
            let s = b.finish();
            assert!(!s.vertices.is_empty());
            let peak = rectilis_heap::peak_bytes().expect("counting");
            println!("n {n}: peak {peak} B, {} vertices kept", s.vertices.len());
            rows.push((n as f64, peak as f64));
        }
        let (n0, p0) = rows[0];
        let (n1, p1) = rows[rows.len() - 1];
        let slope = (p1 - p0) / (n1 - n0);
        println!("slope {slope:.1} B/vertex including the 16 B/vertex input");
        println!("less the input: {:.1}", slope - 16.0);
        for w in rows.windows(2) {
            println!("step: {:.1}", (w[1].1 - w[0].1) / (w[1].0 - w[0].0) - 16.0);
        }
    }

    #[test]
    #[ignore = "measurement"]
    fn measure_scene_bytes_per_vertex() {
        rectilis_heap::start_from_env();
        assert!(
            rectilis_heap::peak_bytes().is_some(),
            "run with RECTILIS_COUNT_HEAP=1"
        );
        let table = slots(1);
        let mut rows = Vec::new();
        for n in [400_000usize, 800_000, 1_600_000, 2_000_000] {
            let pts = snake(n);
            assert_eq!(pts.len(), n);
            let ev = QueryEvent::Shapes(ShapeBatch {
                key: key(0),
                starts: vec![0, n as u32],
                points: pts,
            });
            let mut b = SceneBuilder::new(tile(3, 0, 0), 1, &table, &always);
            assert_eq!(b.event(&ev), Control::Continue);
            let s = b.finish();
            assert_eq!(s.stats.failed, 0);
            let peak = rectilis_heap::peak_bytes().expect("counting");
            println!(
                "n {n}: peak {peak} B, scene {} vertices {} triangles {} B",
                s.vertices.len(),
                s.stats.triangles,
                s.bytes()
            );
            rows.push((n as f64, peak as f64));
            drop(s);
            drop(ev);
        }
        let (n0, p0) = rows[0];
        let (n1, p1) = rows[rows.len() - 1];
        let slope = (p1 - p0) / (n1 - n0);
        println!("slope {slope:.1} B/vertex including the 16 B/vertex input");
        println!("less the input: {:.1}", slope - 16.0);
    }
}

/// How long the fold of a flat file's coarse tile takes: `cargo test --release -p rectilis-viewer
/// --test scene -- --ignored time_density_fold --nocapture`.
#[test]
#[ignore = "timing"]
fn time_density_fold() {
    let table = slots(16);
    let items: Vec<Density> = (0..1_630_000i64)
        .map(|i| {
            let (x, y) = ((i * 7919) % 250_000, (i * 104_729) % 250_000);
            Density {
                key: key((i % 16) as u64),
                bbox: rect(x, y, x + 40, y + 40),
                count: 3,
                area: 900,
            }
        })
        .collect();
    let ev = QueryEvent::Densities(items);
    let started = std::time::Instant::now();
    // Level 10: 1024 dbu a pixel, a tile of 262,144 dbu.
    let mut b = SceneBuilder::new(tile(10, 0, 0), 1, &table, &always);
    assert_eq!(b.event(&ev), Control::Continue);
    let s = b.finish();
    println!(
        "1.63M densities folded in {:?}: {} blocks, {} vertices",
        started.elapsed(),
        s.coverage.len(),
        s.vertices.len()
    );
    assert_eq!(s.stats.failed, 0);
    assert!(s.vertices.is_empty());
}

fn placed_box(cell: u32, bbox: Rect, cut: Cut) -> CellBox {
    CellBox {
        cell: CellId(cell),
        bbox,
        count: 1,
        area: None,
        child_area: bbox.area(),
        cut,
    }
}

/// Runs `boxes` through a builder for `k` that names cell `n` `CELL<n>`.
fn named(k: TileKey, boxes: Vec<CellBox>) -> TileScene {
    let table = slots(1);
    let names = |c: CellId| Some(format!("CELL{}", c.0));
    let mut b = SceneBuilder::new(k, 7, &table, &always);
    b.set_names(&names);
    assert_eq!(b.event(&QueryEvent::CellBoxes(boxes)), Control::Continue);
    b.finish()
}

fn names_of(s: &TileScene) -> Vec<(&str, [f32; 2])> {
    s.texts
        .iter()
        .filter(|t| matches!(t.kind, TextKind::CellName { .. }))
        .map(|t| (t.string.as_str(), t.pos))
        .collect()
}

/// A depth-cut box that could hold its cell's name shows it at its bottom left corner; one too
/// small for it, a box of any other reason, and a box whose corner is another tile's do not.
#[test]
fn a_depth_cut_box_large_enough_shows_its_cells_name() {
    // `CELL1` is five characters, each given the least any takes: 18.5 pixels wide and 20 high at
    // one pixel to the point, with the insets.
    assert!(name_fits("CELL1", [18.5, 20.0], 1.0));
    assert!(!name_fits("CELL1", [18.4, 20.0], 1.0) && !name_fits("CELL1", [18.5, 19.9], 1.0));
    assert!(
        !name_fits("CELL1", [18.5, 20.0], 2.0),
        "twice the pixels to the point"
    );
    assert!(
        name_fits("\u{e9}\u{e9}", [6.0, 20.0], 1.0),
        "a character outside ASCII may take no room"
    );
    let s = named(
        tile(0, 0, 0),
        vec![
            placed_box(1, rect(10, 10, 110, 60), Cut::Depth),
            placed_box(2, rect(150, 150, 250, 165), Cut::Depth),
            placed_box(3, rect(200, 10, 218, 100), Cut::Depth),
            placed_box(4, rect(10, 100, 110, 150), Cut::Detail),
            placed_box(5, rect(-100, 200, 50, 250), Cut::Depth),
        ],
    );
    assert_eq!(names_of(&s), vec![("CELL1", [13.0, 13.0])]);
    let TextKind::CellName { room } = s.texts[0].kind else {
        unreachable!()
    };
    assert_eq!(room, [100.0, 50.0]);
    // The box that starts left of the tile is named in the tile that holds its corner.
    let left = named(
        tile(0, -1, 0),
        vec![placed_box(5, rect(-100, 200, 50, 250), Cut::Depth)],
    );
    assert_eq!(names_of(&left), vec![("CELL5", [159.0, 203.0])]);
    // Without a source of names a depth cut is drawn unnamed.
    let s = build(
        tile(0, 0, 0),
        1,
        &[QueryEvent::CellBoxes(vec![placed_box(
            1,
            rect(10, 10, 110, 60),
            Cut::Depth,
        )])],
    );
    assert!(s.texts.is_empty());
}

/// Names count against the texts a scene keeps, as labels do.
#[test]
fn cell_names_are_capped_with_the_texts() {
    let boxes: Vec<CellBox> = (0..300)
        .map(|i| {
            let (x, y) = (i64::from(i % 3) * 80, i64::from(i / 3) * 2);
            placed_box(i, rect(x, y, x + 79, y + 400), Cut::Depth)
        })
        .collect();
    let s = named(tile(0, 0, 0), boxes);
    let kept = names_of(&s).len();
    assert_eq!(kept + s.texts_dropped as usize, 300, "{kept} kept");
    assert_eq!(kept, MAX_SCENE_TEXTS);
}

/// A scene takes in as far past its tile as its widest outline reaches: the outline of a polygon
/// just outside the tile, or of an edge just outside it, still lands on the tile's pixels, and
/// the edges recorded are the polygon's own, not the cut's. With a narrow outline the same
/// polygon is past its reach and is left out.
#[test]
fn a_wide_outline_reaching_into_the_tile_is_recorded() {
    let scene = |width: u32| {
        let table = slots(2).with_frames(vec![0, width]);
        assert_eq!(table.reach(), 2 * rectilis_index::style::frame_reach(width));
        let mut b = SceneBuilder::new(tile(0, 0, 0), 7, &table, &always);
        // Wholly left of the tile, its right edge 4 pixels short of it; and one crossing the
        // tile's top, its top edge 5 pixels above it.
        let events = [batch(
            1,
            &[
                &rect_points(-100, 20, -4, 60),
                &rect_points(50, 200, 90, 261),
            ],
        )];
        for e in &events {
            assert_eq!(b.event(e), Control::Continue);
        }
        b.finish()
    };
    let wide = scene(16);
    let has = |s: &TileScene, a: [f32; 2], b: [f32; 2]| {
        s.frames
            .iter()
            .any(|e| (e.a, e.b) == (a, b) || (e.a, e.b) == (b, a))
    };
    assert!(has(&wide, [-4.0, 20.0], [-4.0, 60.0]), "{:?}", wide.frames);
    assert!(
        has(&wide, [50.0, 261.0], [90.0, 261.0]),
        "{:?}",
        wide.frames
    );
    let narrow = scene(1);
    assert!(
        !has(&narrow, [-4.0, 20.0], [-4.0, 60.0]),
        "{:?}",
        narrow.frames
    );
    assert!(
        !has(&narrow, [50.0, 261.0], [90.0, 261.0]),
        "{:?}",
        narrow.frames
    );
}
