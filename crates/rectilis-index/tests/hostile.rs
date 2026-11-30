// SPDX-License-Identifier: MIT OR Apache-2.0
//! Untrusted input never panics: crafted extremes and random bytes through every decoder.
use rectilis_geom::{Point, Rect};
use rectilis_index::blocks::{compress, inflate};
use rectilis_index::children;
use rectilis_index::coverage;
use rectilis_index::format::NodeSummaryRecord;
use rectilis_index::iblocks::decode_instances;
use rectilis_index::model::{Control, Rep, rep_bbox};
use rectilis_index::rtree::{Node, Step, first_inconsistent_summary, search, sum_up, walk};
use rectilis_index::tiles::{
    TileKey, decode_tile, loose_tile_bounds, tile_level_for, tiles_touching,
};
use rectilis_index::varint::ByteReader;
use zerocopy::FromBytes;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn byte(&mut self) -> u8 {
        let r = self.next();
        match r % 8 {
            0 => 0,
            1 => 1,
            2 => 0x7f,
            3 => 0x80,
            4 => 0xff,
            _ => (r >> 8) as u8,
        }
    }
    fn bytes(&mut self, max: usize) -> Vec<u8> {
        let n = (self.next() % (max as u64 + 1)) as usize;
        (0..n).map(|_| self.byte()).collect()
    }
    fn coord(&mut self) -> i64 {
        match self.next() % 5 {
            0 => i64::MIN,
            1 => i64::MAX,
            2 => (self.next() as i64) >> (self.next() % 64),
            3 => 0,
            _ => self.next() as i64,
        }
    }
}

fn pt(x: i64, y: i64) -> Point {
    Point::new(x, y)
}

#[test]
fn rep_bbox_overflow_is_none() {
    let base = Rect {
        min: pt(0, 0),
        max: pt(i64::MAX, 0),
    };
    let grid = Rep::Grid {
        cols: u64::MAX,
        rows: 8,
        col_step: pt(i64::MAX, 0),
        row_step: pt(1 << 62, 0),
    };
    assert_eq!(rep_bbox(&base, Some(&grid)), None);
    let base = Rect {
        min: pt(i64::MIN, 0),
        max: pt(0, 0),
    };
    let grid = Rep::Grid {
        cols: 3,
        rows: 1,
        col_step: pt(-1, 0),
        row_step: pt(0, 0),
    };
    assert_eq!(rep_bbox(&base, Some(&grid)), None);
}

#[test]
fn loose_tile_bounds_survives_a_crafted_key() {
    for log2 in [0, 63, 64, 65, 120, 200, 255] {
        for level in [0, 1, 31, 32, 255] {
            let key = TileKey {
                level,
                tx: u32::MAX,
                ty: u32::MAX,
            };
            let _ = loose_tile_bounds(pt(i64::MAX, i64::MIN), log2, key);
        }
    }
}

#[test]
fn geometry_helpers_survive_extreme_values() {
    let mut rng = Rng(0xDEAD_BEEF_1234_5679);
    for _ in 0..20_000 {
        let (a, b) = (pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
        let r = Rect::from_points(a, b);
        let root = pt(rng.coord(), rng.coord());
        let (log2, leaf) = (rng.byte(), rng.byte());
        let key = tile_level_for(root, log2, leaf, &r);
        let _ = loose_tile_bounds(root, log2, key);
        let _ = tiles_touching(root, log2, rng.byte(), &r);
        let rep = if rng.next().is_multiple_of(2) {
            Rep::Grid {
                cols: rng.next(),
                rows: rng.next(),
                col_step: pt(rng.coord(), rng.coord()),
                row_step: pt(rng.coord(), rng.coord()),
            }
        } else {
            Rep::Explicit(vec![
                pt(rng.coord(), rng.coord()),
                pt(rng.coord(), rng.coord()),
            ])
        };
        let _ = rep_bbox(&r, Some(&rep));
    }
}

#[test]
fn random_bytes_never_panic_a_decoder() {
    let mut rng = Rng(0x0123_4567_89AB_CDEF);
    let strings = |id: u32| {
        if id.is_multiple_of(2) {
            Ok(String::new())
        } else {
            Err(rectilis_index::IndexError::Corrupt {
                what: "string",
                offset: 0,
            })
        }
    };
    for _ in 0..30_000 {
        let raw = rng.bytes(200);
        let (data, crc) = compress(&raw);
        let _ = decode_tile(&data, raw.len() as u32, crc, &strings, &mut |_| {
            Control::Continue
        });
        let count = if rng.next().is_multiple_of(2) {
            rng.next() as u32
        } else {
            (rng.next() % 6) as u32
        };
        let cells = (rng.next() % 5) as u32;
        let _ = decode_instances(&data, raw.len() as u32, crc, count, cells, &mut |_| {
            Control::Continue
        });
        let _ = inflate(&raw, raw.len() as u32, crc32fast::hash(&raw));
        let _ = inflate(&raw, rng.next() as u32, crc32fast::hash(&raw));
        let _ = inflate(&raw, raw.len() as u32, rng.next() as u32);
        let mut r = ByteReader::new(&raw);
        while r.uvarint().is_ok() && r.svarint().is_ok() {}
        let _ = r.count();
    }
}

#[test]
fn random_nodes_never_panic_search() {
    let mut rng = Rng(0xFEED_FACE_0BAD_F00D);
    let region = Rect {
        min: pt(-1000, -1000),
        max: pt(1000, 1000),
    };
    for _ in 0..20_000 {
        let n = (rng.next() % 40) as usize;
        let mut bytes = Vec::new();
        for _ in 0..n {
            let mut node = [0u8; 40];
            for b in &mut node {
                *b = rng.byte();
            }
            // Keep boxes mostly sane so the walk gets past the bounds test.
            node[..32].iter_mut().for_each(|b| {
                if *b == 0xff {
                    *b = 0
                }
            });
            // Child indices small.
            node[32] %= 40;
            node[34] = 0;
            node[35] = 0;
            node[36] %= 24;
            if rng.next().is_multiple_of(3) {
                node[39] |= 0x80;
            } else {
                node[39] = 0;
            }
            node[37..39].fill(0);
            bytes.extend_from_slice(&node);
        }
        let nodes = <[Node]>::ref_from_bytes(&bytes).unwrap();
        let _ = search(nodes, (rng.next() % 64) as u32, &region, &mut |_, _| {
            Control::Continue
        });
    }
}

#[test]
fn random_manhattan_point_lists_never_panic() {
    let mut rng = Rng(0x0BAD_CAFE_F00D_1234);
    let strings = |_| Ok(String::new());
    for _ in 0..30_000 {
        // A group header, a polygon tag with the Manhattan bit, then random bytes.
        let mut raw = vec![
            1u8,
            0,
            0,
            1 + (rng.next() % 3) as u8,
            [5, 7][(rng.next() % 2) as usize],
        ];
        raw.extend(rng.bytes(60));
        let (data, crc) = compress(&raw);
        let _ = decode_tile(&data, raw.len() as u32, crc, &strings, &mut |_| {
            Control::Continue
        });
    }
}

#[test]
fn random_bytes_never_panic_the_child_count_decoder() {
    let mut rng = Rng(0x5EED_0C41_1D0C_0017);
    for _ in 0..30_000 {
        let run = rng.bytes(60);
        let cells = (rng.next() % 40) as u32;
        let mut ids = Vec::new();
        let r = children::walk_run(&run, 0, cells, &mut |c, _| ids.push(c.0));
        if r.is_ok() {
            assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
            assert!(ids.iter().all(|&c| c < cells));
        }
    }
}

#[test]
fn random_bytes_never_panic_the_coverage_decoder() {
    let mut rng = Rng(0xC0DE_FACE_0000_0042);
    for _ in 0..20_000 {
        let raw = rng.bytes(300);
        let (data, crc) = compress(&raw);
        let layers = if rng.next().is_multiple_of(3) {
            rng.next() as u32
        } else {
            (rng.next() % 3) as u32
        };
        let _ = coverage::decode(&data, layers, crc);
        let _ = coverage::decode(&raw, layers, rng.next() as u32);
    }
}

#[test]
fn coverage_accumulation_survives_extreme_boxes() {
    let mut rng = Rng(0xFACE_B00C_1234_5678);
    for _ in 0..20_000 {
        let (a, b) = (pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
        let bounds = Rect::from_points(a, b);
        let mut acc = coverage::Accumulator::new(bounds);
        let (c, d) = (pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
        let r = Rect::from_points(c, d);
        let rep = if rng.next().is_multiple_of(2) {
            Some(Rep::Grid {
                cols: rng.next() % 40,
                rows: rng.next() % 40,
                col_step: pt(rng.coord(), rng.coord()),
                row_step: pt(rng.coord(), rng.coord()),
            })
        } else {
            None
        };
        let _ = acc.add_shape(&r, rep.as_ref());
        let _ = acc.add(&r, f64::from(rng.byte()));
        let _ = acc.quantise();
        let _ = coverage::cell_rect(
            &bounds,
            (rng.next() % rectilis_index::format::COVERAGE_GRID as u64) as usize,
            (rng.next() % rectilis_index::format::COVERAGE_GRID as u64) as usize,
        );
    }
}

#[test]
fn random_nodes_never_panic_walk_or_the_summary_checks() {
    let mut rng = Rng(0xABAD_1DEA_0000_0007);
    let region = Rect {
        min: pt(-1000, -1000),
        max: pt(1000, 1000),
    };
    for _ in 0..20_000 {
        let n = (rng.next() % 40) as usize;
        let mut bytes = Vec::new();
        for _ in 0..n {
            let mut node = [0u8; 40];
            for b in &mut node {
                *b = rng.byte();
            }
            node[..32].iter_mut().for_each(|b| {
                if *b == 0xff {
                    *b = 0
                }
            });
            node[32] %= 40;
            node[34] = 0;
            node[35] = 0;
            node[36] %= 24;
            if rng.next().is_multiple_of(3) {
                node[39] |= 0x80;
            } else {
                node[39] = 0;
            }
            node[37..39].fill(0);
            bytes.extend_from_slice(&node);
        }
        let nodes = <[Node]>::ref_from_bytes(&bytes).unwrap();
        let items = (rng.next() % 64) as u32;
        let mut steps = 0u32;
        let r: Result<_, rectilis_index::IndexError> = walk(nodes, items, &mut |_, node| {
            steps += 1;
            Ok(if node.rect().intersects(&region) {
                Step::Descend
            } else {
                Step::Skip
            })
        });
        let _ = r;
        assert!(
            steps as usize <= nodes.len(),
            "{steps} steps over {} nodes",
            nodes.len()
        );
        let leaves: Vec<NodeSummaryRecord> = (0..nodes.len())
            .map(|_| NodeSummaryRecord {
                placements: rng.next().into(),
                area: rng.next().into(),
            })
            .collect();
        let sums = sum_up(nodes, &leaves);
        assert_eq!(sums.len(), nodes.len());
        let _ = first_inconsistent_summary(nodes, &leaves);
        let _ = first_inconsistent_summary(nodes, &sums[..sums.len() / 2]);
    }
}

#[test]
fn random_bytes_never_panic_the_fine_coverage_decoder() {
    let mut rng = Rng(0xF1E0_FACE_0000_0043);
    for _ in 0..20_000 {
        // A random box, then mostly the right length for the layer count.
        let layers = (rng.next() % 4) as u32;
        let mut raw = rng.bytes(2_048 * 4);
        if rng.next().is_multiple_of(2) {
            raw.resize(coverage::fine_raw_len(layers) as usize, 0);
        }
        let mut data: Vec<u8> = (0..32).map(|_| rng.byte()).collect();
        data.extend(compress(&raw).0);
        let crc = crc32fast::hash(&data);
        let _ = coverage::peek_fine_box(&data);
        if let Ok(g) = coverage::decode_fine(&data, layers, crc) {
            assert_eq!(g.layers.len(), layers as usize);
            for l in &g.layers {
                assert_eq!(l.len(), coverage::FINE_CELLS);
                assert!(l.iter().all(|&v| v <= coverage::FINE_TOP));
            }
            assert!(g.bounds.min.x < g.bounds.max.x && g.bounds.min.y < g.bounds.max.y);
            let _ = coverage::fine_cell_rect(&g.bounds, 63, 63);
        }
        let huge = rng.next() as u32;
        let _ = coverage::decode_fine(&data, huge, crc);
        let _ = coverage::decode_fine(&raw, layers, rng.next() as u32);
        let _ = coverage::peek_fine_box(&raw);
    }
}

#[test]
fn fine_accumulation_survives_extreme_boxes() {
    let mut rng = Rng(0xFA57_B00C_8765_4321);
    for _ in 0..20_000 {
        let bounds = Rect::from_points(pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
        let side = [2usize, 8, 32, 64, 128][(rng.next() % 5) as usize];
        let mut acc = coverage::Accumulator::with_side(bounds, side);
        for _ in 0..4 {
            let r = Rect::from_points(pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
            let _ = acc.add(&r, f64::from(rng.byte()));
            let _ = acc.add_shape(&r, None);
        }
        let q = acc.quantise_fine();
        assert_eq!(q.len(), side * side);
        assert!(q.iter().all(|&v| v <= coverage::FINE_TOP));
    }
}

/// A grid of random layers, cells, box and orientation, whatever they are.
fn random_grid(rng: &mut Rng) -> rectilis_index::query::CoverageGrid {
    let side = (rng.next() % 5) as u32;
    let layers: Vec<rectilis_index::query::GridLayer> = (0..rng.next() % 3)
        .map(|_| {
            let n = if rng.next().is_multiple_of(4) {
                (side * side) as usize / 2
            } else {
                (side * side) as usize
            };
            rectilis_index::query::GridLayer {
                key: None,
                cells: (0..n).map(|_| rng.byte()).collect(),
                top: rng.byte(),
                count: rng.next(),
            }
        })
        .collect();
    rectilis_index::query::CoverageGrid {
        bbox: Rect::from_points(pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord())),
        side,
        orient: rectilis_index::query::Orient {
            swap: rng.next().is_multiple_of(2),
            flip_x: rng.next().is_multiple_of(2),
            flip_y: rng.next().is_multiple_of(2),
        },
        layers: layers.into(),
    }
}

#[test]
fn hostile_grids_and_areas_never_panic_a_raster() {
    use rectilis_index::cellraster::RasterBuilder;
    let mut rng = Rng(0x0A57_E12A_0000_0099);
    for _ in 0..5_000 {
        let bbox = Rect::from_points(pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
        let mut b = RasterBuilder::new(bbox, 1 << (rng.next() % 7));
        for _ in 0..6 {
            let r = Rect::from_points(pt(rng.coord(), rng.coord()), pt(rng.coord(), rng.coord()));
            let area = f64::from_bits(rng.next());
            b.add_area(None, &r, area, rng.next());
            let g = random_grid(&mut rng);
            for oy in 0..g.side as usize + 1 {
                for ox in 0..g.side as usize + 1 {
                    let _ = (g.value(0, ox, oy), g.value(9, ox, oy), g.cell_rect(ox, oy));
                }
            }
            b.add_grid(&g);
        }
        let raster = b.finish(rng.next() as u32);
        for level in 0..8 {
            let _ = raster.placement(level, bbox, Default::default(), &|_| true);
            let _ = raster.placement(level, bbox, Default::default(), &|_| false);
        }
        assert!(raster.levels.len() <= rectilis_index::cellraster::LEVELS);
    }
}

#[test]
fn orientation_of_a_strange_transform_is_none_or_a_right_angle() {
    use rectilis_geom::Transform;
    let mut rng = Rng(0x0E1E_47A7_0000_0017);
    for _ in 0..20_000 {
        let t = Transform {
            mirror_x: rng.next().is_multiple_of(2),
            rotation_deg: f64::from_bits(rng.next()),
            magnification: f64::from_bits(rng.next()),
            dx: f64::from_bits(rng.next()),
            dy: f64::from_bits(rng.next()),
        };
        let _ = rectilis_index::query::Orient::of(&t);
        let _ = rectilis_index::cellraster::CellRaster::level_for(
            rng.next() as usize,
            f64::from_bits(rng.next()),
            f64::from_bits(rng.next()),
        );
    }
}
