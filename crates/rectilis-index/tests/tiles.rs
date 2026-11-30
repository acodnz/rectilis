// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};
use rectilis_index::IndexError;
use rectilis_index::blocks::{MAX_BLOCK_RAW, compress};
use rectilis_index::model::{Geometry, LayerKey, Rep, Shape, TextItem, rep_bbox};
use rectilis_index::tiles::{
    Control, TileEncoder, TileEntry, TileKey, TileSummary, decode_tile, loose_tile_bounds,
    tile_level_for, tiles_touching,
};
use rectilis_index::varint::put_uvarint;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
    Rect {
        min: Point::new(x0, y0),
        max: Point::new(x1, y1),
    }
}

const ROOT: Point = Point::new(0, 0);

fn contains(outer: &Rect, inner: &Rect) -> bool {
    outer.min.x <= inner.min.x
        && outer.min.y <= inner.min.y
        && outer.max.x >= inner.max.x
        && outer.max.y >= inner.max.y
}

fn random_box(rng: &mut Rng, span: i64, size: i64) -> Rect {
    let (x, y) = (rng.range(0, span - size), rng.range(0, span - size));
    rect(x, y, x + rng.range(0, size), y + rng.range(0, size))
}

#[test]
fn tile_level_for_cases() {
    let key = |level, tx, ty| TileKey { level, tx, ty };
    let cases = [
        (rect(10, 10, 20, 20), key(3, 0, 0)),
        (rect(120, 10, 130, 20), key(3, 0, 0)),
        (rect(500, 10, 530, 20), key(3, 4, 0)),
        (rect(128, 0, 255, 127), key(3, 1, 0)),
        (rect(0, 0, 200, 10), key(2, 0, 0)),
        (rect(0, 0, 1023, 1023), key(0, 0, 0)),
    ];
    for (bbox, want) in cases {
        assert_eq!(tile_level_for(ROOT, 10, 3, &bbox), want, "{bbox:?}");
    }
}

#[test]
fn every_shape_lies_in_its_loose_bounds() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for _ in 0..10_000 {
        let size = [4, 60, 300, 1023][rng.range(0, 3) as usize];
        let bbox = random_box(&mut rng, 1024, size);
        let key = tile_level_for(ROOT, 10, 3, &bbox);
        let bounds = loose_tile_bounds(ROOT, 10, key);
        assert!(contains(&bounds, &bbox), "{bbox:?} in {key:?} {bounds:?}");
    }
}

#[test]
fn repeated_shape_is_found_by_a_region_far_from_its_base() {
    let base = rect(0, 0, 10, 10);
    let rep = Rep::Grid {
        cols: 1_000,
        rows: 1,
        col_step: Point::new(500, 0),
        row_step: Point::new(0, 0),
    };
    let expanded = rep_bbox(&base, Some(&rep)).unwrap();
    assert_eq!(expanded, rect(0, 0, 499_510, 10));
    let key = tile_level_for(ROOT, 19, 6, &expanded);
    assert_eq!(
        key,
        TileKey {
            level: 0,
            tx: 0,
            ty: 0
        }
    );
    let region = rect(400_000, 0, 400_100, 10);
    let (xs, ys) = tiles_touching(ROOT, 19, key.level, &region);
    assert!(
        xs.contains(&key.tx) && ys.contains(&key.ty),
        "{key:?} {xs:?} {ys:?}"
    );
}

#[test]
fn tiles_touching_covers_every_assigned_tile() {
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    let boxes: Vec<Rect> = (0..2_000)
        .map(|_| {
            let size = [4, 60, 300, 1023][rng.range(0, 3) as usize];
            random_box(&mut rng, 1024, size)
        })
        .collect();
    for _ in 0..100 {
        let region = random_box(&mut rng, 1024, 400);
        for bbox in boxes.iter().filter(|b| b.intersects(&region)) {
            let key = tile_level_for(ROOT, 10, 3, bbox);
            let (xs, ys) = tiles_touching(ROOT, 10, key.level, &region);
            assert!(
                xs.contains(&key.tx) && ys.contains(&key.ty),
                "{bbox:?} {key:?} vs {region:?}: {xs:?} {ys:?}"
            );
        }
    }
}

#[test]
fn full_range_root_uses_i128() {
    let root = Point::new(i64::MIN, i64::MIN);
    let everything = rect(i64::MIN, i64::MIN, i64::MAX, i64::MAX);
    let key = tile_level_for(root, 64, 6, &everything);
    assert_eq!(key.level, 0);
    let bounds = loose_tile_bounds(root, 64, key);
    assert!(contains(&bounds, &everything));
    let small = rect(-5, -5, 5, 5);
    let key = tile_level_for(root, 64, 6, &small);
    assert_eq!(key.level, 6);
    assert!(contains(&loose_tile_bounds(root, 64, key), &small));
    let (xs, ys) = tiles_touching(root, 64, key.level, &small);
    assert!(xs.contains(&key.tx) && ys.contains(&key.ty));
    let (xs, _) = tiles_touching(root, 64, 6, &everything);
    assert_eq!(xs, 0..64);
}

fn key(layer: u64, datatype: u64) -> LayerKey {
    LayerKey { layer, datatype }
}

fn grid(cols: u64, rows: u64) -> Rep {
    Rep::Grid {
        cols,
        rows,
        col_step: Point::new(100, 0),
        row_step: Point::new(-3, 200),
    }
}

fn sample() -> (Vec<Shape>, Vec<TextItem>) {
    let far = i64::MIN / 2;
    let shapes = vec![
        Shape {
            properties: None,
            key: key(5, 0),
            geometry: Geometry::Rect(rect(0, 0, 10, 20)),
            rep: None,
        },
        Shape {
            properties: None,
            key: key(1, 0),
            geometry: Geometry::Polygon(vec![
                Point::new(0, 0),
                Point::new(50, 0),
                Point::new(0, 60),
            ]),
            rep: Some(grid(3, 4)),
        },
        Shape {
            properties: None,
            key: key(1, 0),
            geometry: Geometry::Rect(rect(far, far, far + 7, far + 9)),
            rep: Some(Rep::Explicit(vec![
                Point::new(0, 0),
                Point::new(-4, 99_999),
            ])),
        },
        Shape {
            properties: None,
            key: key(1, 2),
            geometry: Geometry::Polygon(vec![
                Point::new(0, 0),
                Point::new(i64::MAX, i64::MIN),
                Point::new(i64::MIN, i64::MAX),
            ]),
            rep: None,
        },
        Shape {
            properties: None,
            key: key(1, 0),
            geometry: Geometry::Rect(rect(i64::MIN, i64::MAX - 1, i64::MAX, i64::MAX)),
            rep: None,
        },
    ];
    let texts = vec![
        TextItem {
            properties: None,
            key: key(5, 0),
            string: "alpha".into(),
            at: Point::new(7, -7),
            rep: None,
        },
        TextItem {
            properties: None,
            key: key(5, 0),
            string: "beta".into(),
            at: Point::new(i64::MAX / 2, 3),
            rep: Some(grid(2, 2)),
        },
    ];
    (shapes, texts)
}

fn strings(id: u32) -> Result<String, IndexError> {
    match id {
        10 => Ok("alpha".into()),
        11 => Ok("beta".into()),
        _ => Err(IndexError::Corrupt {
            what: "string id",
            offset: 0,
        }),
    }
}

#[test]
fn tile_round_trips_every_record_kind() {
    let (shapes, texts) = sample();
    let mut enc = TileEncoder::new();
    for s in &shapes {
        enc.shape(s);
    }
    for (i, t) in texts.iter().enumerate() {
        enc.text(t, 10 + i as u32);
    }
    let raw_len_so_far = enc.raw_len();
    let tile = enc.finish();
    assert_eq!(u64::from(tile.raw_len), raw_len_so_far);
    assert_eq!((tile.shape_count, tile.text_count), (5, 2));

    let (mut got_shapes, mut got_texts) = (Vec::new(), Vec::new());
    decode_tile(&tile.data, tile.raw_len, tile.crc32, &strings, &mut |e| {
        match e {
            TileEntry::Shape(s) => got_shapes.push(s.clone()),
            TileEntry::Text(t) => got_texts.push(t.clone()),
        }
        Control::Continue
    })
    .unwrap();
    // Groups come out in ascending layer order and keep their arrival order within a group.
    let mut want = shapes.clone();
    want.sort_by_key(|s| s.key);
    assert_eq!(got_shapes, want);
    assert_eq!(got_texts, texts);
}

#[test]
fn decode_stops_when_asked() {
    let (shapes, _) = sample();
    let mut enc = TileEncoder::new();
    for s in &shapes {
        enc.shape(s);
    }
    let tile = enc.finish();
    let mut n = 0;
    decode_tile(&tile.data, tile.raw_len, tile.crc32, &strings, &mut |_| {
        n += 1;
        Control::Stop
    })
    .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn summaries_count_expanded_shapes_only() {
    let mut enc = TileEncoder::new();
    enc.shape(&Shape {
        properties: None,
        key: key(2, 0),
        geometry: Geometry::Rect(rect(0, 0, 10, 5)),
        rep: Some(grid(3, 4)),
    });
    enc.shape(&Shape {
        properties: None,
        key: key(1, 0),
        geometry: Geometry::Rect(rect(0, 0, 2, 2)),
        rep: None,
    });
    enc.text(
        &TextItem {
            properties: None,
            key: key(1, 0),
            string: "t".into(),
            at: Point::new(0, 0),
            rep: Some(grid(5, 5)),
        },
        0,
    );
    let tile = enc.finish();
    assert_eq!(
        tile.summaries,
        vec![
            TileSummary {
                key: key(1, 0),
                count: 1,
                area: 4
            },
            TileSummary {
                key: key(2, 0),
                count: 12,
                area: 12 * 10 * 5
            },
        ]
    );
    assert_eq!((tile.shape_count, tile.text_count), (2, 1));
}

fn encode_one() -> rectilis_index::tiles::EncodedTile {
    let (shapes, _) = sample();
    let mut enc = TileEncoder::new();
    for s in &shapes {
        enc.shape(s);
    }
    enc.finish()
}

fn is_corrupt(r: Result<(), IndexError>) -> bool {
    matches!(r, Err(IndexError::Corrupt { .. }))
}

#[test]
fn bad_crc_is_corrupt() {
    let t = encode_one();
    let r = decode_tile(&t.data, t.raw_len, t.crc32 ^ 1, &strings, &mut |_| {
        Control::Continue
    });
    assert!(is_corrupt(r));
}

#[test]
fn raw_len_above_max_is_corrupt_before_inflating() {
    let r = decode_tile(
        &[1, 2, 3],
        MAX_BLOCK_RAW as u32 + 1,
        0,
        &strings,
        &mut |_| panic!("must not decode"),
    );
    assert!(is_corrupt(r));
    let t = encode_one();
    let r = decode_tile(&t.data, t.raw_len + 1, t.crc32, &strings, &mut |_| {
        Control::Continue
    });
    assert!(is_corrupt(r));
}

#[test]
fn declared_count_beyond_remaining_bytes_is_corrupt_without_allocating() {
    for polygon_vertices in [false, true] {
        let mut raw = Vec::new();
        for v in [1u64, 0, 0, if polygon_vertices { 1 } else { 1_000_000_000 }] {
            put_uvarint(&mut raw, v);
        }
        if polygon_vertices {
            raw.push(1);
            put_uvarint(&mut raw, u64::MAX >> 2);
        }
        let (data, crc) = compress(&raw);
        let r = decode_tile(&data, raw.len() as u32, crc, &strings, &mut |_| {
            Control::Continue
        });
        assert!(is_corrupt(r), "polygon_vertices={polygon_vertices}");
    }
}

#[test]
fn unknown_group_kind_and_tag_are_corrupt() {
    for raw in [vec![1u8, 0, 2, 0], vec![1, 0, 0, 1, 8]] {
        let (data, crc) = compress(&raw);
        let r = decode_tile(&data, raw.len() as u32, crc, &strings, &mut |_| {
            Control::Continue
        });
        assert!(is_corrupt(r), "{raw:?}");
    }
}

#[test]
fn unknown_string_id_is_the_resolvers_error() {
    let mut enc = TileEncoder::new();
    enc.text(
        &TextItem {
            properties: None,
            key: key(1, 0),
            string: "x".into(),
            at: Point::new(0, 0),
            rep: None,
        },
        99,
    );
    let t = enc.finish();
    let r = decode_tile(&t.data, t.raw_len, t.crc32, &strings, &mut |_| {
        Control::Continue
    });
    assert!(is_corrupt(r));
}

#[test]
fn a_polygon_with_fewer_than_three_points_is_corrupt() {
    for n in 0..3usize {
        let mut enc = TileEncoder::new();
        enc.shape(&Shape {
            properties: None,
            key: LayerKey {
                layer: 1,
                datatype: 0,
            },
            geometry: Geometry::Polygon((0..n as i64).map(|i| Point::new(i, i)).collect()),
            rep: None,
        });
        let tile = enc.finish();
        let r = decode_tile(&tile.data, tile.raw_len, tile.crc32, &strings, &mut |_| {
            Control::Continue
        });
        assert!(matches!(r, Err(IndexError::Corrupt { .. })), "{n}: {r:?}");
    }
}

fn poly(layer: u64, points: &[(i64, i64)], rep: Option<Rep>) -> Shape {
    Shape {
        properties: None,
        key: key(layer, 0),
        geometry: Geometry::Polygon(points.iter().map(|&(x, y)| Point::new(x, y)).collect()),
        rep,
    }
}

fn decode_all(tile: &rectilis_index::tiles::EncodedTile) -> Result<Vec<Shape>, IndexError> {
    let mut out = Vec::new();
    decode_tile(&tile.data, tile.raw_len, tile.crc32, &strings, &mut |e| {
        if let TileEntry::Shape(s) = e {
            out.push(s.clone());
        }
        Control::Continue
    })?;
    Ok(out)
}

/// The tag byte of the first record of a one-group tile (the group header is four small varints).
fn first_tag(tile: &rectilis_index::tiles::EncodedTile) -> u8 {
    let raw = rectilis_index::blocks::inflate(&tile.data, tile.raw_len, tile.crc32).unwrap();
    raw[4]
}

#[test]
fn manhattan_polygons_use_the_point_list_tag_and_round_trip() {
    let l_shape = [(0, 0), (40, 0), (40, 10), (10, 10), (10, 30), (0, 30)];
    // Collinear vertices (as fragmentation leaves them) and a step that turns straight back.
    let collinear = [(0, 0), (5, 0), (40, 0), (40, 10), (40, 20), (0, 20), (0, 7)];
    let reversing = [(0, 0), (40, 0), (10, 0), (10, 30), (0, 30)];
    let backwards = [(0, 0), (0, 30), (10, 30), (10, 10), (40, 10), (40, 0)];
    let extreme = [
        (i64::MIN, i64::MIN),
        (i64::MIN, i64::MIN + 100),
        (i64::MIN + 100, i64::MIN + 100),
        (i64::MIN + 100, i64::MIN),
    ];
    for (points, rep, tag) in [
        (&l_shape[..], None, 5),
        (&collinear[..], None, 5),
        (&reversing[..], None, 5),
        (&l_shape[..], Some(grid(3, 2)), 7),
        (&backwards[..], None, 5),
        (&extreme[..], None, 5),
    ] {
        let shape = poly(2, points, rep);
        let mut enc = TileEncoder::new();
        enc.shape(&shape);
        let tile = enc.finish();
        assert_eq!(first_tag(&tile), tag, "{points:?}");
        assert_eq!(decode_all(&tile).unwrap(), vec![shape]);
    }
}

#[test]
fn polygons_that_are_not_strict_manhattan_keep_the_pair_form() {
    let wide = (1i64 << 62) + 5;
    let cases: [&[(i64, i64)]; 4] = [
        // A diagonal edge.
        &[(0, 0), (10, 0), (10, 10), (5, 15), (0, 10)],
        // A zero-length edge.
        &[(0, 0), (10, 0), (10, 0), (10, 10), (0, 10)],
        // An implicit closing edge that is not axis-parallel.
        &[(0, 0), (10, 0), (10, 10), (5, 10)],
        // A step too long for the magnitude field.
        &[(0, 0), (wide, 0), (wide, 10), (0, 10)],
    ];
    for points in cases {
        let shape = poly(3, points, None);
        let mut enc = TileEncoder::new();
        enc.shape(&shape);
        let tile = enc.finish();
        assert_eq!(first_tag(&tile), 1, "{points:?}");
        assert_eq!(decode_all(&tile).unwrap(), vec![shape]);
    }
}

fn manhattan_raw(n: u64, first: (i64, i64), steps: &[u64]) -> Vec<u8> {
    let mut raw = vec![1u8, 0, 0, 1, 5];
    put_uvarint(&mut raw, n);
    rectilis_index::varint::put_svarint(&mut raw, first.0);
    rectilis_index::varint::put_svarint(&mut raw, first.1);
    for &s in steps {
        put_uvarint(&mut raw, s);
    }
    raw
}

fn decode_raw(raw: &[u8]) -> Result<Vec<Shape>, IndexError> {
    let (data, crc) = compress(raw);
    decode_all(&rectilis_index::tiles::EncodedTile {
        data,
        raw_len: raw.len() as u32,
        crc32: crc,
        shape_count: 0,
        text_count: 0,
        summaries: Vec::new(),
        footprint: 0,
    })
}

#[test]
fn a_well_formed_manhattan_point_list_decodes() {
    // Right 10, up 20, left 10: (0,0) (10,0) (10,20) (0,20).
    let raw = manhattan_raw(4, (0, 0), &[10 << 2, 20 << 2 | 1, 10 << 2 | 2]);
    assert_eq!(
        decode_raw(&raw).unwrap(),
        vec![poly(1, &[(0, 0), (10, 0), (10, 20), (0, 20)], None)]
    );
    // Two steps on one axis in a row are fine: fragmentation leaves collinear vertices.
    let raw = manhattan_raw(5, (0, 0), &[5 << 2, 5 << 2, 20 << 2 | 1, 10 << 2 | 2]);
    assert_eq!(
        decode_raw(&raw).unwrap(),
        vec![poly(1, &[(0, 0), (5, 0), (10, 0), (10, 20), (0, 20)], None)]
    );
}

#[test]
fn hostile_manhattan_point_lists_are_corrupt() {
    let max = i64::MAX;
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "a zero magnitude",
            manhattan_raw(4, (0, 0), &[10 << 2, 1, 10 << 2 | 2]),
        ),
        (
            "overflow past i64::MAX",
            manhattan_raw(4, (max, 0), &[1 << 2, 1 << 2 | 1, 1 << 2 | 2]),
        ),
        (
            "overflow past i64::MIN",
            manhattan_raw(4, (0, i64::MIN), &[1 << 2 | 3, 1 << 2 | 2, 1 << 2]),
        ),
        ("a count of zero", manhattan_raw(0, (0, 0), &[])),
        ("a count of two", manhattan_raw(2, (0, 0), &[4])),
        (
            "a count past the bytes",
            manhattan_raw(u64::MAX >> 2, (0, 0), &[4, 5]),
        ),
        ("steps cut short", manhattan_raw(5, (0, 0), &[4, 5])),
    ];
    for (what, raw) in cases {
        assert!(
            matches!(decode_raw(&raw), Err(IndexError::Corrupt { .. })),
            "{what}"
        );
    }
    // The Manhattan bit on a rectangle, and tags past 7.
    for tag in [4u8, 6, 8, 15, 255] {
        let (data, crc) = compress(&[1, 0, 0, 1, tag, 0, 0, 1, 1]);
        let r = decode_tile(&data, 9, crc, &strings, &mut |_| Control::Continue);
        assert!(is_corrupt(r), "tag {tag}");
    }
}
