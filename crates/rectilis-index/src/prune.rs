// SPDX-License-Identifier: MIT OR Apache-2.0
//! Where two files can differ, worked out from fingerprints and placements rather than geometry.
//!
//! [`crate::diff::compare`] is exact and flat: it asks both files for every polygon over a region
//! and takes an XOR. Two revisions of a die share nearly all of their hierarchy, so nearly all of
//! that is identical geometry compared with itself. This module answers the cheaper question
//! first - *where could the answer be anything but empty* - and the comparison then runs only
//! there.
//!
//! The argument it rests on, which every test here checks against the flat answer:
//!
//! * A placement whose child has the same [fingerprint](crate::fingerprint) and the same absolute
//!   transform on both sides puts the same geometry in the same place on both sides.
//! * A shape with the same layer and the same absolute points on both sides is the same geometry.
//! * Cancel those off in pairs and whatever is left is the only geometry the two sides do not
//!   share. Outside the boxes those leftovers occupy, both sides are a union of the same pieces,
//!   so the symmetric difference there is empty.
//!
//! The guarantee is therefore the fingerprint's, one way round: the boxes are where the files
//! *may* differ, never a claim that they do. Anything that cannot be shown to agree is left in,
//! and whatever the walk cannot finish within its [`Budget`] is left suspect over the part of the
//! pair it was in - the whole area, and so [`Suspects::Everywhere`], when that part is the root.
use std::cmp::Ordering;
use std::collections::HashMap;

use rectilis_geom::{Point, Rect, Transform};
use xxhash_rust::xxh3::Xxh3;

use crate::diff::Side;
use crate::error::IndexError;
use crate::fingerprint::{fingerprints, rep};
use crate::model::{CellId, Control, Rep};
use crate::query::{
    InstanceHit, LayerFilter, MAX_WALK_DEPTH, Query, QueryEvent, QueryOptions, ResultForm,
    ShapeBatch,
};
use crate::reader::Index;

/// What the walk is allowed to spend before it gives up on the part of the pair it is in.
///
/// Every one of them is there so that a hostile or merely enormous pair cannot turn a bounded
/// comparison into an unbounded one: two bound the work ([`pairs`](Budget::pairs),
/// [`depth`](Budget::depth)), two bound what one level may be read into memory
/// ([`shapes`](Budget::shapes), [`placements`](Budget::placements)), and one bounds the answer
/// ([`boxes`](Budget::boxes)). Running out is not an error: what the walk was looking at becomes
/// suspect, which is the work the caller would have done anyway, and what it had already shown to
/// agree still stands.
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    /// Cell pairs the walk descends into.
    pub pairs: u64,
    /// Boxes kept. A pair that differs in more places than this is not usefully pruned.
    pub boxes: usize,
    /// How deep the walk may descend. Past it the level is given up on, because a native stack
    /// cannot be grown by asking.
    pub depth: u32,
    /// The most own shapes of one cell level the walk may hold. It keeps a hash and a box per
    /// shape, 48 bytes, and a level past the bound is given up on rather than read - checked a
    /// batch at a time, so the overshoot is one batch.
    pub shapes: usize,
    /// The most cells one level may place before the walk gives up on it rather than reading it,
    /// the sibling of [`Budget::shapes`] and the one the measurement found: the walk keeps one
    /// `Placed` per instance of the level, 112 bytes of content, position, transform and box.
    /// Checked a batch at a time, so the overshoot is one batch.
    pub placements: usize,
}

impl Default for Budget {
    fn default() -> Self {
        // A die's top cell holds thousands of placements, not millions, and the walk descends only
        // where a pair of placements disagrees; a revision that disagrees in a hundred thousand
        // cells is one the flat comparison may as well do.
        Budget {
            pairs: 100_000,
            boxes: 4_096,
            // 48 bytes a shape, so a million of them is 48 MiB a side: the same order as the
            // fingerprints the walk already holds, and small beside the 2 GiB a comparison is
            // allowed. A level with more own shapes than that is flat geometry rather than a
            // hierarchy to cancel, and cancelling it shape by shape is the flat comparison's
            // work done the expensive way. It is a guard and not the measured cost: on the one
            // real pair measured, a hardened block whose routing sits in its top cell, that
            // level held 202,084 own shapes, under 10 MiB a side.
            shapes: 1_000_000,
            // 112 bytes a placement, so a million of them is 107 MiB a side: the same order as
            // the fingerprints the walk already holds for the whole file, and small beside the
            // 2 GiB a comparison is allowed. The bound is deliberately above a real assembly's
            // top level rather than at it, because giving up on a level that places half a
            // million cells is giving up on exactly the pruning this walk exists for - a chip
            // assembly is a level that wide, and most of what it places cancels. Measured on a
            // block whose routing sits in its top cell: 487,303 placements a side, 122 MiB for
            // the pair, read and then given up on for want of boxes.
            placements: 1_000_000,
            // The query walk's measured limit. A frame here is smaller than one of those - two
            // `Level`s and their iterators, where a query frame carries its own decoding state -
            // so the depth that constant was measured for is safe at this frame size too, and
            // using the same number keeps one answer to "how deep is too deep".
            depth: MAX_WALK_DEPTH,
        }
    }
}

/// Where two sides may differ.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Suspects {
    /// Nothing was shown to agree, so everywhere has to be compared.
    Everywhere,
    /// Outside these boxes the two sides hold the same geometry. An empty list means the two
    /// sides were shown to agree over the whole area, with no geometry read.
    Boxes(Vec<Rect>),
}

impl Suspects {
    /// True when the two sides were shown to agree everywhere.
    pub fn is_nothing(&self) -> bool {
        matches!(self, Suspects::Boxes(boxes) if boxes.is_empty())
    }

    /// Whether any part of `region` still has to be compared.
    pub fn meets(&self, region: &Rect) -> bool {
        match self {
            Suspects::Everywhere => true,
            Suspects::Boxes(boxes) => boxes.iter().any(|box_| box_.intersects(region)),
        }
    }

    /// The boxes, or `None` when the answer is [`Suspects::Everywhere`].
    pub fn boxes(&self) -> Option<&[Rect]> {
        match self {
            Suspects::Everywhere => None,
            Suspects::Boxes(boxes) => Some(boxes),
        }
    }
}

/// The boxes within `over` where `a` and `b` may differ.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
///
/// use rectilis_geom::{Point, Rect};
/// use rectilis_index::build::IndexOptions;
/// use rectilis_index::diff::Side;
/// use rectilis_index::open_or_build;
/// use rectilis_index::prune::{Budget, suspects};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let options = IndexOptions::default();
/// let (before, _) = open_or_build(Path::new("before.oas"), None, &options, &mut |_| {})?;
/// let (after, _) = open_or_build(Path::new("after.oas"), None, &options, &mut |_| {})?;
///
/// let where_ = suspects(
///     &Side { index: &before, top: before.top_cells()[0] },
///     &Side { index: &after, top: after.top_cells()[0] },
///     Rect { min: Point::new(0, 0), max: Point::new(1_000_000, 1_000_000) },
///     &Budget::default(),
/// )?;
///
/// if where_.is_nothing() {
///     println!("the hierarchies agree; no geometry was read");
/// }
/// # Ok(())
/// # }
/// ```
pub fn suspects(a: &Side, b: &Side, over: Rect, budget: &Budget) -> Result<Suspects, IndexError> {
    let Some((first, second)) = both_fingerprints(a.index, b.index)? else {
        return Ok(Suspects::Everywhere);
    };
    with_fingerprints(a, b, over, budget, &first, &second)
}

/// A fingerprint per cell for each of two indexes.
pub type BothFingerprints = (HashMap<CellId, u128>, HashMap<CellId, u128>);

/// The fingerprints of both indexes, or `None` for a hierarchy that reaches itself: it has no
/// fingerprint, so it can be shown to agree with nothing. The build refuses such a file, so that
/// arm is unreachable from an index that opened, and it is here so a later change cannot turn a
/// file that should not open into a wrong verdict.
///
/// Both sides at once because this is the expensive part - each cell's stored content is read
/// once - and more than one of the shortcuts in [`crate::diff`] wants the same numbers.
pub fn both_fingerprints(a: &Index, b: &Index) -> Result<Option<BothFingerprints>, IndexError> {
    match (fingerprints(a), fingerprints(b)) {
        (Ok(first), Ok(second)) => Ok(Some((first, second))),
        (Err(IndexError::CycleDetected(_)), _) | (_, Err(IndexError::CycleDetected(_))) => Ok(None),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}

/// As [`suspects`], with the fingerprints already taken.
pub fn with_fingerprints(
    a: &Side,
    b: &Side,
    over: Rect,
    budget: &Budget,
    first: &HashMap<CellId, u128>,
    second: &HashMap<CellId, u128>,
) -> Result<Suspects, IndexError> {
    let mut walk = Walk {
        a: a.index,
        b: b.index,
        first,
        second,
        budget: *budget,
        boxes: Vec::new(),
        spent: 0,
        gave_up: false,
    };
    walk.pair(a.top, b.top, Transform::IDENTITY, over, 0)?;
    if walk.gave_up {
        return Ok(Suspects::Everywhere);
    }
    // A box covering everything asked about says the same as `Everywhere`, and saying it the same
    // way keeps one answer to "nothing was ruled out" - which is what a give-up at the root is.
    if walk.boxes.iter().any(|b| covers(b, &over)) {
        return Ok(Suspects::Everywhere);
    }
    Ok(Suspects::Boxes(walk.boxes))
}

/// Whether `box_` holds all of `over`.
fn covers(box_: &Rect, over: &Rect) -> bool {
    box_.min.x <= over.min.x
        && box_.min.y <= over.min.y
        && box_.max.x >= over.max.x
        && box_.max.y >= over.max.y
}

struct Walk<'x> {
    a: &'x Index,
    b: &'x Index,
    first: &'x HashMap<CellId, u128>,
    second: &'x HashMap<CellId, u128>,
    budget: Budget,
    boxes: Vec<Rect>,
    spent: u64,
    gave_up: bool,
}

/// One level of a cell: its own shapes and the placements immediately under it, both already in
/// the coordinates the comparison works in.
struct Level {
    /// The hash of each shape's layer and absolute points, with the box it covers.
    shapes: Vec<(u128, Rect)>,
    placements: Vec<Placed>,
}

struct Placed {
    /// Content and position together: the same number on both sides means the same geometry in
    /// the same place.
    whole: u128,
    /// Position alone, so two placements of different cells at one spot can be paired up and
    /// descended into.
    place: u128,
    child: CellId,
    /// The child's own absolute transform, so a descent carries on in the same coordinates.
    transform: Transform,
    bbox: Rect,
    /// A repetition is not descended into yet, so its whole box is suspect when it does not
    /// cancel. Correct, and coarser than it needs to be.
    repeated: bool,
}

impl Walk<'_> {
    /// Adds to `self.boxes` every box within `over` where the two subtrees may differ.
    fn pair(
        &mut self,
        ca: CellId,
        cb: CellId,
        abs: Transform,
        over: Rect,
        depth: u32,
    ) -> Result<(), IndexError> {
        if self.gave_up {
            return Ok(());
        }
        self.spent += 1;
        // The count bounds the work and the depth bounds the stack; they are not the same bound,
        // and a hierarchy that is deep rather than wide runs into the second one first. Running
        // out is given up on **here**: everything this pair covers is suspect, and every box the
        // walk has already established elsewhere stands. A global give-up would throw those away,
        // which on a pair sharing most of its die is most of the answer lost to one changed cell.
        if self.spent > self.budget.pairs || depth > self.budget.depth {
            self.suspect(over);
            return Ok(());
        }
        // A level holding more of its own shapes, or placing more cells, than the budget allows
        // is the same case: it is not read, and what it covers is suspect.
        let (Some(first), Some(second)) = (
            self.level(true, ca, abs, over)?,
            self.level(false, cb, abs, over)?,
        ) else {
            self.suspect(over);
            return Ok(());
        };
        if self.gave_up {
            return Ok(());
        }

        let Level {
            shapes: mut my_shapes,
            placements: mut my_places,
        } = first;
        let Level {
            shapes: mut their_shapes,
            placements: mut their_places,
        } = second;

        // Own shapes: what does not cancel is geometry one side has and the other does not. Both
        // sides are sorted by hash and walked together, which holds the level once; the hash join
        // this replaced copied it into a map of key to values, and allocated per key.
        my_shapes.sort_unstable_by_key(|(h, _)| *h);
        their_shapes.sort_unstable_by_key(|(h, _)| *h);
        let (mut i, mut j) = (0, 0);
        loop {
            // One side running out is the same as everything left on the other sorting after it,
            // so the three arms below are the only places a shape is cancelled or suspected. Two
            // loops with a tail each would be two places, and which one a given pair reached would
            // depend on the hash order - untestable by construction.
            let first = match (my_shapes.get(i), their_shapes.get(j)) {
                (Some(mine), Some(theirs)) => mine.0.cmp(&theirs.0),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => break,
            };
            match first {
                // Counting multiples: two copies of a shape on one side against one on the other
                // leave one over, which is what cancelling in pairs means.
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                Ordering::Less => {
                    self.suspect(my_shapes[i].1);
                    i += 1;
                }
                Ordering::Greater => {
                    self.suspect(their_shapes[j].1);
                    j += 1;
                }
            }
        }
        drop((my_shapes, their_shapes));

        // Placements agreeing in content and position are the same geometry in the same place, so
        // they cancel. What is left is paired up by position alone and descended into, which is
        // what narrows a cell edited deep in the hierarchy down to the box it is placed in.
        //
        // One sort does both matchings: `whole` is content and position together and `place` is
        // the position alone, so placements that agree in both sit inside the group that agrees
        // on the position, and the group is a run of the sorted order.
        //
        // The second key, the content, is what makes the pairing inside a position independent of
        // the order the query hands instances back in. A mutation that drops it passes every test
        // in `tests/prune.rs`, because that order is currently the same for both files, so the
        // pairing comes out right without being asked to - and the answer would quietly depend on
        // a query's ordering the moment that stopped holding. Recorded rather than removed: the
        // key costs one comparison and the dependency it removes is invisible when it breaks.
        my_places.sort_unstable_by_key(|p| (p.place, p.whole));
        their_places.sort_unstable_by_key(|p| (p.place, p.whole));
        let (mut i, mut j) = (0, 0);
        loop {
            let side = match (my_places.get(i), their_places.get(j)) {
                (Some(left), Some(right)) => left.place.cmp(&right.place),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => break,
            };
            // A position only one side places anything at is suspect wherever those placements
            // reach: there is nothing on the other side to descend against.
            if side == Ordering::Less {
                let end = same_place(&my_places, i);
                for p in &my_places[i..end] {
                    self.suspect(p.bbox);
                }
                i = end;
                continue;
            }
            if side == Ordering::Greater {
                let end = same_place(&their_places, j);
                for p in &their_places[j..end] {
                    self.suspect(p.bbox);
                }
                j = end;
                continue;
            }
            let (my_end, their_end) = (same_place(&my_places, i), same_place(&their_places, j));
            // Inside one position: the placements agreeing in content cancel, and what is left
            // over on each side is paired up in order and descended into.
            let (mut l, mut r) = (i, j);
            let (mut mine, mut theirs) = (Vec::new(), Vec::new());
            loop {
                let first = match (l < my_end, r < their_end) {
                    (true, true) => my_places[l].whole.cmp(&their_places[r].whole),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => break,
                };
                match first {
                    Ordering::Equal => {
                        l += 1;
                        r += 1;
                    }
                    Ordering::Less => {
                        mine.push(l);
                        l += 1;
                    }
                    Ordering::Greater => {
                        theirs.push(r);
                        r += 1;
                    }
                }
            }
            let paired = mine.len().min(theirs.len());
            for k in 0..paired {
                let (left, right) = (&my_places[mine[k]], &their_places[theirs[k]]);
                if left.repeated || right.repeated {
                    // The copies of a repetition are not walked yet, so the pair is taken as
                    // suspect wherever either of them reaches.
                    self.suspect(left.bbox.union(&right.bbox));
                    continue;
                }
                let Some(within) = left.bbox.union(&right.bbox).intersection(&over) else {
                    continue;
                };
                let (ca, cb, child) = (left.child, right.child, left.transform);
                self.pair(ca, cb, child, within, depth + 1)?;
            }
            // More placements at this position on one side than the other: the odd ones out have
            // nothing to cancel against.
            for &k in &mine[paired..] {
                self.suspect(my_places[k].bbox);
            }
            for &k in &theirs[paired..] {
                self.suspect(their_places[k].bbox);
            }
            i = my_end;
            j = their_end;
        }
        Ok(())
    }

    /// One level of `cell`, in the coordinates `abs` puts it in, restricted to `over`, or `None`
    /// for a level holding more of its own shapes than [`Budget::shapes`] allows.
    fn level(
        &mut self,
        first: bool,
        cell: CellId,
        abs: Transform,
        over: Rect,
    ) -> Result<Option<Level>, IndexError> {
        let index = if first { self.a } else { self.b };
        let prints = if first { self.first } else { self.second };
        let query = Query {
            top: cell,
            transform: abs,
            region: Some(over),
            layers: LayerFilter::All,
            depth: u32::MAX,
            min_feature: 0,
            form: ResultForm::Hierarchical,
            texts: false,
        };
        let mut level = Level {
            shapes: Vec::new(),
            placements: Vec::new(),
        };
        let mut unexpected = false;
        // Read before the closure borrows `self`; a batch that takes the level past it stops the
        // query where it is, so the memory is bounded by the budget and not by the cell.
        let most = self.budget.shapes;
        let most_placed = self.budget.placements;
        let mut too_many = false;
        index.query(&query, &QueryOptions::default(), &mut |e: QueryEvent| {
            match e {
                QueryEvent::Shapes(batch) => {
                    take_shapes(&batch, &mut level.shapes);
                    if level.shapes.len() > most {
                        too_many = true;
                        return Control::Stop;
                    }
                }
                QueryEvent::Instances(hits) => {
                    for hit in &hits {
                        match placed(hit, abs, prints) {
                            Some(p) => level.placements.push(p),
                            None => unexpected = true,
                        }
                    }
                    if level.placements.len() > most_placed {
                        too_many = true;
                        return Control::Stop;
                    }
                }
                // Both sides are queried under the same transform, so a rounded cell rounds the
                // same way on each and the cancelling is as sound as the comparison it stands in
                // for. Whether the comparison itself is exact is the comparison's to report.
                QueryEvent::Texts(_) | QueryEvent::Rounded(_) => {}
                QueryEvent::CellBoxes(_)
                | QueryEvent::Densities(_)
                | QueryEvent::Coverage(_)
                | QueryEvent::Repeated(_) => unexpected = true,
            }
            Control::Continue
        })?;
        if unexpected {
            self.gave_up = true;
        }
        if too_many {
            return Ok(None);
        }
        Ok(Some(level))
    }

    fn suspect(&mut self, box_: Rect) {
        if self.boxes.len() >= self.budget.boxes {
            self.gave_up = true;
            return;
        }
        self.boxes.push(box_);
    }
}

/// The end of the run of placements sharing the position of the one at `from`, which the sort by
/// position put next to each other.
fn same_place(of: &[Placed], from: usize) -> usize {
    let place = of[from].place;
    let mut end = from + 1;
    while end < of.len() && of[end].place == place {
        end += 1;
    }
    end
}

/// The hash of each polygon in `batch`, with its box, in the coordinates the query produced.
fn take_shapes(batch: &ShapeBatch, into: &mut Vec<(u128, Rect)>) {
    for w in batch.starts.windows(2) {
        let points = &batch.points[w[0] as usize..w[1] as usize];
        let mut h = Xxh3::new();
        h.update(&batch.key.layer.to_le_bytes());
        h.update(&batch.key.datatype.to_le_bytes());
        h.update(&(points.len() as u64).to_le_bytes());
        for p in points {
            h.update(&p.x.to_le_bytes());
            h.update(&p.y.to_le_bytes());
        }
        if let Some(bbox) = Rect::bounding(points.iter().copied()) {
            into.push((h.digest128(), bbox));
        }
    }
}

/// A placement hit turned into the two keys the cancelling works on, or `None` when the cell it
/// places has no fingerprint, which leaves nothing to compare it by.
fn placed(hit: &InstanceHit, parent: Transform, prints: &HashMap<CellId, u128>) -> Option<Placed> {
    let print = *prints.get(&hit.cell)?;
    let child = hit.placement.transform(Point::new(0, 0)).then(&parent);
    let place = place_hash(&child, hit.rep.as_ref());
    let mut h = Xxh3::new();
    h.update(&place.to_le_bytes());
    h.update(&print.to_le_bytes());
    Some(Placed {
        whole: h.digest128(),
        place,
        child: hit.cell,
        transform: child,
        bbox: hit.bbox,
        repeated: hit.rep.is_some(),
    })
}

/// A position: the absolute transform and the repetition, by their bits.
///
/// The bits and not the value, as the fingerprint does it: two ways of writing one angle hash
/// apart, which costs a comparison that would have happened anyway, where rounding two positions
/// together could call two layouts one. Negative zero is the one exception, folded onto zero
/// because the arithmetic cannot tell them apart.
///
/// The repetition is hashed by [`crate::fingerprint::rep`] and not by a second copy of it here:
/// the two have to agree on what a repetition is, and a copy would be one edit away from not.
/// What is not shared is the transform, because a fingerprint hashes a placement as it sits in
/// its parent and this hashes the composed absolute transform; the same placement under two
/// different parents is one key there and two here, which is the whole point of composing it.
fn place_hash(t: &Transform, repetition: Option<&Rep>) -> u128 {
    let mut h = Xxh3::new();
    h.update(&[u8::from(t.mirror_x)]);
    for v in [t.rotation_deg, t.magnification, t.dx, t.dy] {
        h.update(&(v + 0.0).to_bits().to_le_bytes());
    }
    rep(&mut h, repetition);
    h.digest128()
}
