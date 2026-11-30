// SPDX-License-Identifier: MIT OR Apache-2.0
use rectilis_geom::{Point, Rect};
use rectilis_index::IndexError;
use rectilis_index::model::Control;
use rectilis_index::rtree::{LEAF, Node, build, hilbert_sort, rects_up, search};
use zerocopy::little_endian::{I64, U32};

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
    fn rect(&mut self, span: i64, size: i64) -> Rect {
        let (x, y) = (self.range(-span, span), self.range(-span, span));
        Rect {
            min: Point::new(x, y),
            max: Point::new(x + self.range(0, size), y + self.range(0, size)),
        }
    }
}

fn items(rng: &mut Rng, n: usize) -> Vec<(Rect, u32)> {
    let mut v: Vec<_> = (0..n as u32)
        .map(|i| (rng.rect(100_000, 2_000), i))
        .collect();
    hilbert_sort(&mut v);
    v
}

fn found(nodes: &[Node], items: &[(Rect, u32)], region: &Rect) -> Vec<u32> {
    let mut out = Vec::new();
    let control = search(nodes, items.len() as u32, region, &mut |_, range| {
        for i in range {
            if items[i as usize].0.intersects(region) {
                out.push(items[i as usize].1);
            }
        }
        Control::Continue
    })
    .unwrap();
    assert_eq!(control, Control::Continue);
    out.sort_unstable();
    out
}

fn expected(items: &[(Rect, u32)], region: &Rect) -> Vec<u32> {
    let mut v: Vec<u32> = items
        .iter()
        .filter(|(r, _)| r.intersects(region))
        .map(|&(_, id)| id)
        .collect();
    v.sort_unstable();
    v
}

fn uniform(n: usize, size: usize) -> Vec<u32> {
    let mut v = vec![size as u32; n / size];
    if !n.is_multiple_of(size) {
        v.push((n % size) as u32);
    }
    v
}

#[test]
fn search_finds_exactly_the_intersecting_boxes() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let items = items(&mut rng, 10_000);
    let mut random = Vec::new();
    let mut left = items.len();
    while left > 0 {
        let s = (rng.range(1, 64) as usize).min(left);
        random.push(s as u32);
        left -= s;
    }
    for sizes in [uniform(items.len(), 16), uniform(items.len(), 64), random] {
        let nodes = build(&items, &sizes);
        assert!(nodes.len() >= sizes.len());
        for (k, node) in nodes.iter().enumerate().take(sizes.len()) {
            assert_ne!(node.count.get() & LEAF, 0, "leaf {k} comes first");
        }
        for _ in 0..50 {
            let region = rng.rect(100_000, 30_000);
            assert_eq!(found(&nodes, &items, &region), expected(&items, &region));
        }
    }
}

#[test]
fn empty_tree() {
    assert!(build(&[], &[]).is_empty());
    let region = Rect {
        min: Point::new(0, 0),
        max: Point::new(1, 1),
    };
    let r = search(&[], 0, &region, &mut |_, _| panic!("no leaves")).unwrap();
    assert_eq!(r, Control::Continue);
}

#[test]
fn single_leaf() {
    let items: Vec<_> = (0..5)
        .map(|i| {
            (
                Rect {
                    min: Point::new(i * 10, 0),
                    max: Point::new(i * 10 + 5, 5),
                },
                i as u32,
            )
        })
        .collect();
    let nodes = build(&items, &[5]);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].count.get(), 5 | LEAF);
    let region = Rect {
        min: Point::new(12, 0),
        max: Point::new(13, 1),
    };
    assert_eq!(found(&nodes, &items, &region), vec![1]);
}

#[test]
fn stop_ends_the_walk() {
    let mut rng = Rng(7);
    let items = items(&mut rng, 500);
    let nodes = build(&items, &uniform(500, 16));
    let all = Rect {
        min: Point::new(i64::MIN, i64::MIN),
        max: Point::new(i64::MAX, i64::MAX),
    };
    let mut visits = 0;
    let r = search(&nodes, 500, &all, &mut |_, _| {
        visits += 1;
        Control::Stop
    })
    .unwrap();
    assert_eq!((r, visits), (Control::Stop, 1));
}

fn node(first: u32, count: u32) -> Node {
    Node {
        min_x: I64::new(0),
        min_y: I64::new(0),
        max_x: I64::new(10),
        max_y: I64::new(10),
        first: U32::new(first),
        count: U32::new(count),
    }
}

const ALL: Rect = Rect {
    min: Point::new(-100, -100),
    max: Point::new(100, 100),
};

#[test]
fn self_referencing_node_is_corrupt() {
    let nodes = [node(0, 1)];
    let r = search(&nodes, 10, &ALL, &mut |_, _| Control::Continue);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
    let nodes = [node(0, 1 | LEAF), node(1, 1)];
    let r = search(&nodes, 10, &ALL, &mut |_, _| Control::Continue);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

#[test]
fn repeated_child_is_corrupt() {
    let nodes = [node(0, 1 | LEAF), node(0, 1), node(1, 1), node(0, 2)];
    let r = search(&nodes, 10, &ALL, &mut |_, _| Control::Continue);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

#[test]
fn leaf_range_past_item_count_is_corrupt() {
    let nodes = [node(8, 4 | LEAF)];
    let r = search(&nodes, 10, &ALL, &mut |_, _| Control::Continue);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
    let nodes = [node(u32::MAX, 0x7FFF_FFFF | LEAF)];
    let r = search(&nodes, 10, &ALL, &mut |_, _| Control::Continue);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

#[test]
fn inner_node_with_too_many_children_is_corrupt() {
    let mut nodes: Vec<Node> = (0..40).map(|_| node(0, 1 | LEAF)).collect();
    nodes.push(node(0, 40));
    let r = search(&nodes, 10, &ALL, &mut |_, _| Control::Continue);
    assert!(matches!(r, Err(IndexError::Corrupt { .. })));
}

/// The boxes of a tree with cells left out are `Corrupt` where its children are out of place,
/// as a search of it is: a node given no box would be passed over, and what is below it hidden.
#[test]
fn boxes_of_a_node_with_children_out_of_place_are_corrupt() {
    let r = rect_at(0, 0);
    let good = [node(0, 1 | LEAF), node(1, 1 | LEAF), node(0, 2)];
    assert_eq!(
        rects_up(&good, &[Some(r), None]).unwrap(),
        [Some(r), None, Some(r)]
    );
    for nodes in [
        vec![node(0, 1)],
        vec![node(0, 1 | LEAF), node(1, 1)],
        vec![node(0, 1 | LEAF), node(0, 40)],
    ] {
        let r = rects_up(&nodes, &[Some(r)]);
        assert!(matches!(r, Err(IndexError::Corrupt { .. })), "{r:?}");
    }
}

fn rect_at(x: i64, y: i64) -> Rect {
    Rect {
        min: Point::new(x, y),
        max: Point::new(x + 10, y + 10),
    }
}
