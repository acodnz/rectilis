// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};
use rectilis_viewer::tilekey::{
    LEVEL_MAX, LEVEL_MIN, TILE_PX, TileKey, children, level_for_scale, min_feature, parent,
    tile_rect, tiles_covering,
};

fn key(level: i8, ix: i64, iy: i64) -> TileKey {
    TileKey { level, ix, iy }
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

#[test]
fn level_follows_the_floor_of_log2() {
    assert_eq!(TILE_PX, 256);
    assert_eq!(level_for_scale(1.0), 0);
    assert_eq!(level_for_scale(0.999), -1);
    assert_eq!(level_for_scale(2.0), 1);
    assert_eq!(level_for_scale(3.999), 1);
    assert_eq!(level_for_scale(4.0), 2);
    assert_eq!(level_for_scale(0.25), -2);
    assert_eq!(level_for_scale(1e-30), LEVEL_MIN);
    assert_eq!(level_for_scale(1e30), LEVEL_MAX);
    assert_eq!(level_for_scale(0.0), LEVEL_MIN);
    assert_eq!(level_for_scale(f64::NAN), 0);
    assert_eq!(level_for_scale(f64::INFINITY), LEVEL_MAX);
}

#[test]
fn min_feature_is_a_dbu_at_least() {
    assert_eq!(min_feature(-10), 1);
    assert_eq!(min_feature(0), 1);
    assert_eq!(min_feature(1), 2);
    assert_eq!(min_feature(10), 1024);
    assert_eq!(min_feature(56), 1 << 56);
}

#[test]
fn tile_rect_edges_are_inclusive() {
    // Level 0: 256 dbu per tile.
    assert_eq!(tile_rect(key(0, 0, 0)), Some(rect(0, 0, 255, 255)));
    assert_eq!(tile_rect(key(0, -1, 2)), Some(rect(-256, 512, -1, 767)));
    assert_eq!(tile_rect(key(2, 1, 0)), Some(rect(1024, 0, 2047, 1023)));
    // Level -9 and -10 are finer than a dbu; the rectangle is the dbu those tiles touch.
    assert_eq!(tile_rect(key(-10, 5, -1)), Some(rect(1, -1, 1, -1)));
}

#[test]
fn tiles_cover_view_exactly_once() {
    let cases = [
        (0, rect(-700, -300, 900, 515)),
        (3, rect(-20_000, 5, 33_333, 70_001)),
        (-3, rect(-90, -90, 100, 40)),
        (40, rect(i64::MIN / 2, -1, i64::MAX / 2, 1)),
        (56, rect(i64::MIN, i64::MIN, i64::MAX, i64::MAX)),
    ];
    for (level, r) in cases {
        let keys: Vec<TileKey> = tiles_covering(r, level).collect();
        assert!(!keys.is_empty());
        let mut sorted = keys.clone();
        sorted.sort_by_key(|k| (k.iy, k.ix));
        sorted.dedup();
        assert_eq!(sorted.len(), keys.len(), "level {level}: duplicate keys");
        let rects: Vec<Rect> = keys.iter().map(|&k| tile_rect(k).unwrap()).collect();
        assert!(
            rects.iter().all(|t| t.intersects(&r)),
            "level {level}: a tile misses the view"
        );
        // Sample points of the view, including its corners, each lie in exactly one tile.
        let xs = samples(r.min.x, r.max.x);
        let ys = samples(r.min.y, r.max.y);
        for &x in &xs {
            for &y in &ys {
                let p = Point::new(x, y);
                let n = rects.iter().filter(|t| t.contains(p)).count();
                assert_eq!(n, 1, "level {level}: {p:?} lies in {n} tiles");
            }
        }
        // The count matches the grid.
        let first = keys.first().unwrap();
        let last = keys.last().unwrap();
        let w = (last.ix - first.ix + 1) as u128;
        let h = (last.iy - first.iy + 1) as u128;
        assert_eq!(keys.len() as u128, w * h);
        assert_eq!(tiles_covering(r, level).count_tiles(), w * h);
    }
}

fn samples(lo: i64, hi: i64) -> Vec<i64> {
    let mut v = vec![
        lo,
        hi,
        lo / 2 + hi / 2,
        lo / 3 + hi / 3 * 2,
        0i64.clamp(lo, hi),
    ];
    v.extend((1..=6).map(|i| (i128::from(lo) + (i128::from(hi) - i128::from(lo)) * i / 7) as i64));
    v
}

#[test]
fn fine_levels_give_several_tiles_per_dbu() {
    // Level -10 is 1/4 dbu per tile: four tiles along each axis for every dbu.
    let keys: Vec<TileKey> = tiles_covering(rect(0, 0, 2, 1), -10).collect();
    assert_eq!(keys.len(), 12 * 8);
    assert_eq!(keys.first(), Some(&key(-10, 0, 0)));
    assert_eq!(keys.last(), Some(&key(-10, 11, 7)));
}

#[test]
fn tile_rect_none_past_i64() {
    assert_eq!(tile_rect(key(0, i64::MAX, 0)), None);
    assert_eq!(tile_rect(key(0, i64::MIN, 0)), None);
    assert_eq!(tile_rect(key(0, 0, i64::MAX)), None);
    assert_eq!(
        tile_rect(key(0, (1 << 55) - 1, 0)).map(|r| r.max.x),
        Some(i64::MAX)
    );
    assert_eq!(tile_rect(key(0, 1 << 55, 0)), None);
    // At the top level a tile is wider than i64; the part inside it is what is returned.
    assert_eq!(
        tile_rect(key(56, 0, 0)),
        Some(rect(0, 0, i64::MAX, i64::MAX))
    );
    assert_eq!(
        tile_rect(key(56, -1, -1)),
        Some(rect(i64::MIN, i64::MIN, -1, -1))
    );
    assert_eq!(tile_rect(key(56, 1, 0)), None);
    // Levels outside the range have no rectangle.
    assert_eq!(tile_rect(key(57, 0, 0)), None);
    assert_eq!(tile_rect(key(-11, 0, 0)), None);
    assert_eq!(tile_rect(key(i8::MAX, 0, 0)), None);
    assert_eq!(tile_rect(key(i8::MIN, 0, 0)), None);
    // The edge tiles that do fit have a rectangle ...
    assert_eq!(
        tile_rect(key(-8, i64::MAX, i64::MIN)),
        Some(rect(i64::MAX, i64::MIN, i64::MAX, i64::MIN))
    );
    assert_eq!(
        tile_rect(key(-10, i64::MAX, 0)).map(|r| (r.min.x, r.max.x)),
        Some((i64::MAX >> 2, i64::MAX >> 2))
    );
    // ... and every tile `tiles_covering` yields at the edge has one.
    let n = tiles_covering(rect(i64::MAX - 5, 0, i64::MAX, 0), -8)
        .inspect(|&k| assert!(tile_rect(k).is_some(), "{k:?}"))
        .count();
    assert_eq!(n, 6);
}

#[test]
fn indices_saturate_at_the_edge_of_i64() {
    let b = 1i64 << 61;
    // 2^61-2..2^61+2 at level -10: indices run from 4*(2^61-2) = 2^63-8 up past i64::MAX, so the
    // eight that fit are returned and the rest are not.
    let r = rect(b - 2, 0, b + 2, 0);
    let keys: Vec<TileKey> = tiles_covering(r, -10).collect();
    assert_eq!(keys.len(), 8 * 4);
    assert_eq!(keys.first(), Some(&key(-10, i64::MAX - 7, 0)));
    assert_eq!(keys.last(), Some(&key(-10, i64::MAX, 3)));
    assert_eq!(tiles_covering(r, -10).count_tiles(), 32);
    for k in &keys {
        let t = tile_rect(*k).expect("an addressable tile has a rectangle");
        assert!(t.intersects(&r), "{k:?}");
    }
    // A 100 dbu box at 2^62: at level -8 (one dbu per tile) every tile is addressable ...
    let c = 1i64 << 62;
    let r = rect(c, c, c + 100, c + 100);
    let keys: Vec<TileKey> = tiles_covering(r, -8).collect();
    assert_eq!(keys.len(), 101 * 101);
    assert!(
        keys.iter()
            .all(|&k| tile_rect(k) == Some(rect(k.ix, k.iy, k.ix, k.iy)))
    );
    // ... but at -9 and -10 the indices (2^63, 2^64) have no i64, so there is nothing to yield.
    assert_eq!(tiles_covering(r, -9).count(), 0);
    assert_eq!(tiles_covering(r, -10).count(), 0);
    assert_eq!(tiles_covering(r, -10).count_tiles(), 0);
    // A box that straddles the limit at level -9 keeps its addressable part.
    let r = rect((1 << 62) - 3, 0, (1 << 62) + 3, 0);
    let keys: Vec<TileKey> = tiles_covering(r, -9).collect();
    assert_eq!(keys.len(), 6 * 2);
    assert_eq!(keys.last().map(|k| k.ix), Some(i64::MAX));
    // The extremes of the range never panic at any level.
    for level in LEVEL_MIN..=LEVEL_MAX {
        let all = rect(i64::MIN, i64::MIN, i64::MAX, i64::MAX);
        let n = tiles_covering(all, level).take(4).count();
        assert!(n >= 1, "level {level}");
        assert_eq!(
            tiles_covering(rect(i64::MAX, i64::MAX, i64::MAX, i64::MAX), level).count() > 0,
            level >= -8,
            "level {level}"
        );
    }
}

#[test]
fn parent_contains_children() {
    let keys = [
        key(0, 0, 0),
        key(0, -3, 7),
        key(5, -1, -1),
        key(-10, -4097, 12_345),
        key(-9, 1, -2),
        key(-1, i64::MAX / 4, i64::MIN / 4),
        key(55, -1, 0),
        key(10, 123_456_789, -987_654_321),
    ];
    for k in keys {
        let Some(kids) = children(k) else {
            assert_eq!(k.level, LEVEL_MIN);
            continue;
        };
        let outer = tile_rect(k);
        for c in kids {
            assert_eq!(c.level, k.level - 1);
            assert_eq!(parent(c), Some(k), "{c:?}");
            if let (Some(o), Some(i)) = (outer, tile_rect(c)) {
                assert!(
                    o.contains(i.min) && o.contains(i.max),
                    "{k:?} {o:?} does not hold {c:?} {i:?}"
                );
            }
        }
        // Four distinct children.
        let mut v = kids.to_vec();
        v.sort_by_key(|c| (c.iy, c.ix));
        v.dedup();
        assert_eq!(v.len(), 4);
    }
    assert_eq!(children(key(LEVEL_MIN, 0, 0)), None);
    assert_eq!(parent(key(LEVEL_MAX, 0, 0)), None);
    assert_eq!(children(key(0, i64::MAX, 0)), None);
    assert_eq!(parent(key(0, -1, -1)), Some(key(1, -1, -1)));
    assert_eq!(parent(key(0, -2, 3)), Some(key(1, -1, 1)));
}
