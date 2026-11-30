// SPDX-License-Identifier: MIT OR Apache-2.0
//! Findings: what a rule reports when it is broken.
//!
//! A rule is answered by [`rectilis_geom::Region`], which reports a *region* - the area where the
//! rule is broken. A finding is the next step out: one row per violation, named by its rule, for a
//! reader rather than for more geometry.
//!
//! The one thing this module does that the region cannot is handle the window. `gaps_narrower_than`
//! judges the gap against the edge of the window it is given, because beyond that edge the gap is
//! as wide as a world it cannot see, and reporting it is the only answer that cannot miss a
//! violation lying across the edge. As a *finding* that is wrong: the second side of the violation
//! would be the caller's own window rather than anything in the layout. The fix is the one this
//! corner of the industry already uses for tiled checking - a halo wide enough that a violation is
//! never split - so the check judges on the window grown by the rule and reports what lands in the
//! window asked for.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rectilis_geom::{BoolOp, BooleanError, Point, Polygon, Rect, Region, boolean, merge};

use crate::diff::{Bounds, DiffError, DiffOptions, Meter, Pace, Side, Summary, Which, walk_in};
use crate::error::IndexError;
#[cfg(feature = "json")]
pub use crate::jsonl::{
    FileError, ReviewFile, ReviewLog, append_review, append_reviews, append_unreviewed,
    read_findings, read_review_file, read_reviews, read_sided_findings, read_waivers, review_lines,
    review_path,
};
use crate::model::{CancelFlag, CellId, Control, LayerKey};
use crate::query::{LayerFilter, Query, QueryEvent, QueryOptions, ResultForm, ShapeBatch};
use crate::reader::Index;

/// One violation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// The rule's name, as the caller gave it.
    pub rule: String,
    /// The violating piece's rings, in database units. The check writes outlines
    /// counter-clockwise and holes clockwise, but nothing reads the direction. A layout format cannot hold a
    /// hole, but a violation can have one - the clearance around an island inside a shape is a
    /// ring of area, not a filled square - and claiming the island as part of the violation
    /// would overstate every enclosure finding.
    ///
    /// The rings come in no particular order, and none is needed: a point is in the piece when an
    /// odd number of them go round it, which is how [`Region::from_rings`] reads them back.
    pub piece: Vec<Polygon>,
    /// The groups the rule sits under, outermost first: empty for a rule of this engine's own,
    /// and the category path above the rule for a run read from another tool's results, where a
    /// rule is filed under a group of rules (`["metal1"]` above `m1.2`). The rule is the leaf, so
    /// `category` followed by `rule` is the full path of the tree a reader browses.
    pub category: Vec<String>,
    /// The cell the piece is drawn in, its coordinates in that cell's own frame; `None` for the
    /// top cell the run was made over, which is every finding of this engine's own checks.
    pub cell: Option<String>,
    /// What produced the finding, as the run named itself: `None` for this engine's checks, and
    /// the generator a results file names for one read from it.
    pub source: Option<String>,
}

/// Where `region` leaves a gap narrower than `space`, for the part of the layout in `window`.
///
/// `region` must cover `window` grown by `space` - that is the halo, and the answer is only as
/// good as the geometry it was handed. `None` when the window cannot be grown that far, because a
/// halo narrower than the rule puts the window's own edge back into the answer, and it would do it
/// silently and only near the end of the coordinate range.
pub fn spacing(region: &Region, rule: &str, space: u64, window: Rect) -> Option<Vec<Finding>> {
    let read = grown_by(&window, space)?;
    Some(
        region
            .gaps_narrower_than(space, read)
            // One finding per connected piece, not per rectangle of the decomposition and not per
            // ring: a piece with a hole has two rings and is still one violation.
            .components()
            .into_iter()
            .filter(|piece| piece.bbox().is_some_and(|seen| seen.intersects(&window)))
            .map(|piece| Finding::new(rule, piece.rings_through_pinches()))
            .collect(),
    )
}

impl Finding {
    /// A finding of `rule` over `piece`, at the top cell, of this engine's own: no category, no
    /// cell and no source.
    pub fn new(rule: impl Into<String>, piece: Vec<Polygon>) -> Finding {
        Finding {
            rule: rule.into(),
            piece,
            category: Vec::new(),
            cell: None,
            source: None,
        }
    }

    /// The piece's area in square database units: what an odd number of its rings go round, read
    /// as a waiver and a comparison read the piece, so neither the order of the rings nor which way
    /// each runs changes it.
    ///
    /// Fails only on a ring that is not Manhattan.
    pub fn area(&self) -> Result<u128, BooleanError> {
        Ok(Region::from_rings(&self.piece)?.area())
    }

    /// The length of the piece's boundary in database units, every ring counted.
    ///
    /// A hole's ring is boundary as much as the outline is, so both count - the same convention
    /// `Region::perimeter` uses, and the one a perimeter rule is measured with. The rings of a
    /// finding are rectilinear, so the sum of `|dx| + |dy|` over their edges is exact.
    pub fn perimeter(&self) -> u128 {
        self.piece.iter().map(Polygon::perimeter2).sum()
    }

    /// The box the piece fits in, every outline counted.
    pub fn bbox(&self) -> Option<Rect> {
        Rect::bounding(
            self.piece
                .iter()
                .flat_map(|ring| ring.points.iter().copied()),
        )
    }
}

/// `r` with `by` added on every side, or `None` if that leaves the coordinate range.
///
/// Checked and not saturating: the caller is asking for a halo of a stated width, and a halo that
/// quietly came back narrower is the defect this exists to prevent.
fn grown_by(r: &Rect, by: u64) -> Option<Rect> {
    let by = i64::try_from(by).ok()?;
    Some(Rect::from_points(
        Point::new(r.min.x.checked_sub(by)?, r.min.y.checked_sub(by)?),
        Point::new(r.max.x.checked_add(by)?, r.max.y.checked_add(by)?),
    ))
}

/// A finding as one JSON object: its category when it has one, the rule, its cell and source when
/// it has them, then the piece's rings as coordinate pairs.
///
/// Written by hand rather than derived, because [`rectilis_geom`] carries no dependencies and is not
/// going to take one on for this. The shape is the nesting a reader already knows from a polygon's
/// coordinates - a list of rings, each a list of `[x, y]` - and the numbers are database units.
#[cfg(feature = "json")]
impl serde::Serialize for Finding {
    fn serialize<S: serde::Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        // The three fields a run of another tool carries are written only when they say
        // something, so a file of this engine's own findings is the two fields it always was.
        let mut row = into.serialize_struct("Finding", 5)?;
        if !self.category.is_empty() {
            row.serialize_field("category", &self.category)?;
        }
        row.serialize_field("rule", &self.rule)?;
        if let Some(cell) = cell_of(&self.cell) {
            row.serialize_field("cell", cell)?;
        }
        if let Some(source) = &self.source {
            row.serialize_field("source", source)?;
        }
        row.serialize_field("piece", &Rings(&self.piece))?;
        row.end()
    }
}

/// A piece's rings, as a list of rings.
#[cfg(feature = "json")]
struct Rings<'a>(&'a [rectilis_geom::Polygon]);

#[cfg(feature = "json")]
impl serde::Serialize for Rings<'_> {
    fn serialize<S: serde::Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut rings = into.serialize_seq(Some(self.0.len()))?;
        for ring in self.0 {
            rings.serialize_element(&Ring(ring))?;
        }
        rings.end()
    }
}

/// One ring, as a list of `[x, y]` pairs. Not closed: the last point joins the first.
#[cfg(feature = "json")]
struct Ring<'a>(&'a rectilis_geom::Polygon);

#[cfg(feature = "json")]
impl serde::Serialize for Ring<'_> {
    fn serialize<S: serde::Serializer>(&self, into: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut points = into.serialize_seq(Some(self.0.points.len()))?;
        for p in &self.0.points {
            points.serialize_element(&[p.x, p.y])?;
        }
        points.end()
    }
}

// ---------------------------------------------------------------------------------------
// The walk over an index.
// ---------------------------------------------------------------------------------------

/// The layer a rule measures: a drawn layer, or one derived from drawn layers by booleans and
/// sizing.
///
/// Each case is exact, and each says how far it reaches, which is what lets the walk keep its
/// promise for a derived layer. A boolean is pointwise, so its answer at a point needs only its
/// operands at that point and it adds nothing. Growing or shrinking by `d` is a question about
/// the box of `d` round a point, so it adds `d`. An opening by `b` is a shrink and then a grow,
/// so it adds `2b`. Along a path of the expression the reaches add, and over two branches the
/// larger counts. Read with the measure's reach plus this, an operand is exact within the
/// measure's reach of the region, which is all the measure asks of a drawn layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operand {
    /// A layer as drawn, merged.
    Drawn(LayerKey),
    /// Where both operands are.
    And(Box<Operand>, Box<Operand>),
    /// Where either operand is.
    Or(Box<Operand>, Box<Operand>),
    /// Where the first operand is and the second is not.
    Not(Box<Operand>, Box<Operand>),
    /// Where exactly one of the operands is.
    Xor(Box<Operand>, Box<Operand>),
    /// The operand grown by a distance on every side, as [`Region::grown`] does.
    Grown(Box<Operand>, u64),
    /// The operand shrunk by a distance on every side, as [`Region::shrunk`] does.
    Shrunk(Box<Operand>, u64),
    /// The operand shrunk and grown back by a distance, as [`Region::opened`] does.
    Opened(Box<Operand>, u64),
}

impl From<LayerKey> for Operand {
    fn from(key: LayerKey) -> Operand {
        Operand::Drawn(key)
    }
}

impl Operand {
    /// How far the operand reaches past a point: what it adds to a measure's reach.
    pub fn reach(&self) -> u64 {
        match self {
            Operand::Drawn(_) => 0,
            Operand::And(a, b) | Operand::Or(a, b) | Operand::Not(a, b) | Operand::Xor(a, b) => {
                a.reach().max(b.reach())
            }
            Operand::Grown(a, by) | Operand::Shrunk(a, by) => a.reach().saturating_add(*by),
            Operand::Opened(a, by) => a.reach().saturating_add(by.saturating_mul(2)),
        }
    }

    /// The drawn layers it is made of, each once, in the order they are first met.
    pub fn layers(&self) -> Vec<LayerKey> {
        let mut out = Vec::new();
        self.leaves(&mut out);
        out
    }

    fn leaves(&self, out: &mut Vec<LayerKey>) {
        match self {
            Operand::Drawn(key) => {
                if !out.contains(key) {
                    out.push(*key);
                }
            }
            Operand::And(a, b) | Operand::Or(a, b) | Operand::Not(a, b) | Operand::Xor(a, b) => {
                a.leaves(out);
                b.leaves(out);
            }
            Operand::Grown(a, _) | Operand::Shrunk(a, _) | Operand::Opened(a, _) => a.leaves(out),
        }
    }

    /// The drawn layer, when this is one.
    pub fn drawn(&self) -> Option<LayerKey> {
        match self {
            Operand::Drawn(key) => Some(*key),
            _ => None,
        }
    }

    /// The operand written out: `1/0` for a drawn layer, and each operation in brackets with its
    /// operands, `(1/0 and (2/0 grown 3))`, so that no two operands share a name.
    ///
    /// The name is of the operand as written, not of the layer it makes. Operands that make the
    /// same layer can have different names: `(1/0 and 2/0)` and `(2/0 and 1/0)` are one layer
    /// with two names, as are `and`, `or` and `xor` with their operands either way round. A
    /// waiver or a comparison matches a rule by its name, so it must write the operand in the
    /// same form as the rule it is for.
    pub fn name(&self) -> String {
        let pair = |a: &Operand, op: &str, b: &Operand| format!("({} {op} {})", a.name(), b.name());
        match self {
            Operand::Drawn(key) => format!("{}/{}", key.layer, key.datatype),
            Operand::And(a, b) => pair(a, "and", b),
            Operand::Or(a, b) => pair(a, "or", b),
            Operand::Not(a, b) => pair(a, "not", b),
            Operand::Xor(a, b) => pair(a, "xor", b),
            Operand::Grown(a, by) => format!("({} grown {by})", a.name()),
            Operand::Shrunk(a, by) => format!("({} shrunk {by})", a.name()),
            Operand::Opened(a, by) => format!("({} opened {by})", a.name()),
        }
    }

    /// The operand worked out from its drawn layers, each read once for the region and held in
    /// `drawn`.
    ///
    /// A drawn operand is borrowed rather than copied, so a rule on a drawn layer costs nothing
    /// here; only what an operation makes is new.
    fn evaluated<'a>(
        &self,
        drawn: &'a BTreeMap<LayerKey, Region>,
    ) -> Result<Cow<'a, Region>, WalkError> {
        Ok(match self {
            Operand::Drawn(key) => Cow::Borrowed(
                drawn
                    .get(key)
                    .expect("every drawn layer of the rule is read before it is evaluated"),
            ),
            Operand::And(a, b) => Cow::Owned(Operand::both(a, b, BoolOp::And, drawn)?),
            Operand::Or(a, b) => Cow::Owned(Operand::both(a, b, BoolOp::Or, drawn)?),
            Operand::Not(a, b) => Cow::Owned(Operand::both(a, b, BoolOp::Not, drawn)?),
            Operand::Xor(a, b) => Cow::Owned(Operand::both(a, b, BoolOp::Xor, drawn)?),
            Operand::Grown(a, by) => Cow::Owned(a.evaluated(drawn)?.grown(*by)),
            Operand::Shrunk(a, by) => Cow::Owned(a.evaluated(drawn)?.shrunk(*by)),
            Operand::Opened(a, by) => Cow::Owned(a.evaluated(drawn)?.opened(*by)),
        })
    }

    fn both(
        a: &Operand,
        b: &Operand,
        op: BoolOp,
        drawn: &BTreeMap<LayerKey, Region>,
    ) -> Result<Region, WalkError> {
        let polygons = |r: &Region| r.rects().iter().map(rect_polygon).collect::<Vec<Polygon>>();
        let (a, b) = (a.evaluated(drawn)?, b.evaluated(drawn)?);
        boolean(&polygons(&a), &polygons(&b), op).map_err(WalkError::Boolean)
    }
}

/// What a rule measures, and on which layers.
///
/// Each one is an exact operation on a [`Region`], and each says how far it reaches: the walk
/// reads every region with a halo that wide, which is what keeps a violation from being invented
/// at a cut or missed across one.
///
/// For three of them the reach is the rule's own distance, and that is not a coincidence: a
/// clearance, a width and an enclosure are each a question about what fits within the rule's own
/// distance of a point, so nothing further away can change the answer, and a halo of exactly that
/// distance is both necessary and enough.
///
/// [`Rule::Area`] looks like it cannot work that way, and the distinction it turns on is worth
/// stating because it was got wrong first. An area is a property of a *whole* shape: abutting
/// shapes are one shape, so what is measured is a chain of touching shapes with no bound on how
/// far it runs, and no bounded neighbourhood can tell you the area. But the rule does not ask for
/// the area - it asks whether the area is **under** a number, and that question is local, because
/// being under the number bounds the shape:
///
/// > A connected shape spanning `n` units in x needs at least one unit of area in each of those
/// > `n` columns, so its area is at least `n`. Hence `extent >= area` for any shape that breaks
/// > the rule - and a shape reaching the rule's own area past a region holds at least that much
/// > and keeps it.
///
/// So the reach of an area rule is its own `area`, read as a distance, and a shape the walk could
/// not see whole cannot have changed the answer. [`Rule::EnclosedArea`] stands on the same lemma
/// applied to the layer's complement: a void spanning `n` units holds at least `n` square units,
/// so one reaching the rule's area past a region keeps the rule. The number is large - a realistic minimum area is
/// around 10^5 database units - which makes the region side matter in a way it never did for the
/// other three; [`walk`] chooses one that is at least twice the reach for exactly that reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rule {
    /// The clearance a layer must keep from itself: where no `space` by `space` box fits in a gap.
    Space {
        /// The layer the rule is about.
        key: Operand,
        /// The clearance, in database units.
        space: u64,
    },
    /// The width a layer's shapes must reach: where no `width` by `width` box fits in the shape.
    Width {
        /// The layer the rule is about.
        key: Operand,
        /// The width, in database units.
        width: u64,
    },
    /// The area a layer's shapes must reach, in square database units: where a merged shape holds
    /// less than `area`.
    ///
    /// Measured on the merged layer, because abutting shapes are one shape and a deck's minimum
    /// area is the area of what they make together. A hole does not count, for the same reason it
    /// is not metal; how big a hole may be is a rule of its own in the field, which is the proof
    /// that the two are different questions.
    Area {
        /// The layer the rule is about.
        key: Operand,
        /// The smallest area a shape may hold, in square database units.
        area: u64,
    },
    /// The area a **hole** in a layer must reach, in square database units: where a void enclosed
    /// by the merged layer holds less than `area`.
    ///
    /// A hole is a bounded connected component of the layer's complement, which is the definition
    /// that makes the rule computable and settles three cases at once. An island sitting inside a
    /// hole is layer and not void, so it does not count towards the hole's area - which is exactly
    /// the split the field draws, a minimum area being about islands and a minimum enclosed area
    /// about holes, with different numbers in a real deck. A notch that opens to the outside is
    /// part of the unbounded component and so is not a hole, with no special case needed. And the
    /// room around a shape is that same unbounded component, however small the shape is.
    EnclosedArea {
        /// The layer whose holes the rule is about.
        key: Operand,
        /// The smallest area a hole may hold, in square database units.
        area: u64,
    },
    /// The boundary a shape's outline must reach, in database units: where a merged shape's
    /// boundary, holes included, is shorter than `perimeter`.
    ///
    /// Not a foundry constraint. The public library-exchange format carries a minimum area and a
    /// minimum enclosed area and has no keyword for this, because a perimeter is something a rule
    /// deck measures on a layer rather than something a place-and-route tool is told to honour. It
    /// is here as the operation the decks perform, in the same under form as the rest.
    ///
    /// It is not the area rule in other units. An area ranks a shape by its extent times its
    /// width; a boundary ranks it by extent, since a 1-wide shape's boundary is about twice its
    /// length. So this clears a long thin sliver that the area rule reports, and reports a short
    /// stub however wide it is. A hole only adds: its ring is boundary, where its area is not
    /// area, which is the one place the two disagree about the same shape.
    Perimeter {
        /// The layer the rule is about.
        key: Operand,
        /// The shortest boundary a shape may have, in database units.
        perimeter: u64,
    },
    /// How far one layer must be inside another: where `key` is not covered by `by` with
    /// `enclosure` to spare all round.
    Enclosure {
        /// The layer that must be enclosed.
        key: Operand,
        /// The layer that must enclose it.
        by: Operand,
        /// How much to spare, in database units.
        enclosure: u64,
    },
}

impl Rule {
    /// How far the rule reaches, which is the halo a region is read with: the measure's own reach
    /// and its operand's added, and over two operands the larger.
    ///
    /// For [`Rule::Area`] the measure's own reach is the rule's area read as a distance, which is
    /// sound for the reason given on the type: a shape reaching that far past a region holds at
    /// least that much area and so keeps the rule. It is dimensionally odd and deliberately so - the alternative
    /// was a second mechanism in the walk for one rule, measured at twice the time and twice the
    /// memory of this.
    pub fn reach(&self) -> u64 {
        self.distance().saturating_add(self.operand_reach())
    }

    /// What the operands add to the reach: over two operands the larger.
    ///
    /// It is also how far a finding can lie past the drawn layers it is made of, since growing
    /// is the only operation that reaches out of its operand, and no operand grows by more than
    /// its reach.
    fn operand_reach(&self) -> u64 {
        match self {
            Rule::Enclosure { key, by, .. } => key.reach().max(by.reach()),
            Rule::Space { key, .. }
            | Rule::Width { key, .. }
            | Rule::Area { key, .. }
            | Rule::EnclosedArea { key, .. }
            | Rule::Perimeter { key, .. } => key.reach(),
        }
    }

    /// How far the measure itself reaches on a drawn layer: the rule's reach without what its
    /// operands add.
    fn distance(&self) -> u64 {
        match *self {
            Rule::Space { space, .. } => space,
            Rule::Width { width, .. } => width,
            Rule::Enclosure { enclosure, .. } => enclosure,
            Rule::Area { area, .. } | Rule::EnclosedArea { area, .. } => area,
            // Half, because the lemma gives two units of boundary for every unit of extent: a
            // connected shape's boundary is at least twice its box's width plus height. Rounded
            // up, so the reach is never short of what the lemma needs.
            Rule::Perimeter { perimeter, .. } => perimeter.div_ceil(2),
        }
    }

    /// The drawn layers it reads, each once, in the order it needs them.
    pub fn layers(&self) -> Vec<LayerKey> {
        match self {
            Rule::Space { key, .. }
            | Rule::Width { key, .. }
            | Rule::Area { key, .. }
            | Rule::EnclosedArea { key, .. }
            | Rule::Perimeter { key, .. } => key.layers(),
            Rule::Enclosure { key, by, .. } => {
                let mut out = key.layers();
                for one in by.layers() {
                    if !out.contains(&one) {
                        out.push(one);
                    }
                }
                out
            }
        }
    }

    /// A name for the rule, for a caller who has none of their own.
    ///
    /// [`Walk::rule`] is the name that reaches the report, and it is the caller's because a real
    /// rule deck names its rules and that name is what a reader is looking for. This is what to
    /// use when there is no deck: the kind, the layers and the distance, which is everything the
    /// rule is. It lives here rather than in each surface because three surfaces each formatting
    /// one are three formats one edit apart.
    pub fn name(&self) -> String {
        match self {
            Rule::Space { key, space } => format!("space {}:{space}", key.name()),
            Rule::Width { key, width } => format!("width {}:{width}", key.name()),
            Rule::Area { key, area } => format!("area {}:{area}", key.name()),
            Rule::EnclosedArea { key, area } => format!("enclosed area {}:{area}", key.name()),
            Rule::Perimeter { key, perimeter } => {
                format!("perimeter {}:{perimeter}", key.name())
            }
            Rule::Enclosure { key, by, enclosure } => {
                format!("enclosure {} in {}:{enclosure}", key.name(), by.name())
            }
        }
    }
}

/// One rule, and how to walk a layout with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walk {
    /// The name every finding of this rule carries.
    pub rule: String,
    /// What it measures.
    pub measure: Rule,
    /// The side of the regions the area is cut into, in database units; 0 chooses one, as the
    /// difference does. Cutting bounds the memory one answer takes, not the answer itself.
    pub region_side: u64,
}

/// What a walk did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkSummary {
    /// The area walked.
    pub over: Rect,
    /// The region side it was cut with, chosen or given.
    pub region_side: u64,
    /// How many regions that came to.
    pub regions: u64,
    /// How many findings were reported in all.
    pub findings: u64,
    /// How many of those came out of the fuse at the cuts: violations that no single region saw
    /// the whole of. 0 says the cutting touched nothing, so the regions could have been walked
    /// in any order with the same answer.
    pub fused: u64,
    /// Whether the caller stopped the walk. A summary of a stopped walk is of what was reached.
    pub stopped: bool,
}

/// Why a walk could not answer.
#[derive(Debug)]
pub enum WalkError {
    /// Reading the index failed.
    Query(IndexError),
    /// The layer holds geometry the rectilinear engine cannot take. The octilinear engine can,
    /// and this walk does not use it yet.
    Boolean(BooleanError),
    /// A query answered with a summary instead of shapes, which would make the walk report a
    /// clean layer for a layer it never read. It cannot arise from the query this builds, and
    /// exists so that a later change to the query cannot make it quietly answer less.
    Summarised,
    /// A region could not be grown by the rule, which only a region at the end of the coordinate
    /// range can fail at. Refused rather than answered with a short halo.
    HaloOutOfRange,
    /// The rule measures less than two database units, carried here as the distance it asked for.
    ///
    /// Nothing that is not touching keeps less than two units apart on this grid, so such a rule
    /// is kept by every layout and reports nothing on all of them. Answering that emptiness would
    /// read as the rule being kept, which is the one answer that cannot be told from the truth, so
    /// the walk refuses instead.
    RuleTooSmall(u64),
    /// An area rule measures less than two square database units, carried here as the area it
    /// asked for.
    ///
    /// The same refusal as [`WalkError::RuleTooSmall`] for a different reason, which is why it is
    /// a different error: the smallest shape or hole this grid can hold is one unit by one, so a
    /// rule of one square unit or of nothing is kept by everything there is.
    AreaRuleTooSmall(u64),
    /// A perimeter rule measures less than five database units, carried here as the length it
    /// asked for.
    ///
    /// Its own number for its own reason: the smallest shape this grid can hold is one unit by
    /// one, whose boundary is four, so a rule of four or less is kept by everything there is.
    PerimeterRuleTooSmall(u64),
}

impl WalkError {
    /// The machine code of this failure.
    pub fn code(&self) -> crate::error::ErrorCode {
        use crate::error::ErrorCode;
        match self {
            WalkError::Query(e) => e.code(),
            WalkError::Boolean(e) => crate::error::boolean_code(e),
            WalkError::Summarised => ErrorCode::AnswerSummarised,
            WalkError::HaloOutOfRange => ErrorCode::HaloOutOfRange,
            WalkError::RuleTooSmall(_)
            | WalkError::AreaRuleTooSmall(_)
            | WalkError::PerimeterRuleTooSmall(_) => ErrorCode::RuleTooSmall,
        }
    }

    /// The limit this failure hit, when it is one.
    pub fn limit(&self) -> Option<crate::error::Limit> {
        match self {
            WalkError::Query(e) => e.limit(),
            WalkError::Boolean(_)
            | WalkError::Summarised
            | WalkError::HaloOutOfRange
            | WalkError::RuleTooSmall(_)
            | WalkError::AreaRuleTooSmall(_)
            | WalkError::PerimeterRuleTooSmall(_) => None,
        }
    }
}

impl From<IndexError> for WalkError {
    fn from(e: IndexError) -> WalkError {
        WalkError::Query(e)
    }
}

impl std::fmt::Display for WalkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WalkError::Query(e) => write!(f, "{e}"),
            WalkError::Boolean(e) => write!(f, "the layer cannot be merged: {e}"),
            WalkError::Summarised => f.write_str("the query answered with a summary"),
            WalkError::HaloOutOfRange => {
                f.write_str("the rule cannot be read around a region at the edge of the range")
            }
            WalkError::AreaRuleTooSmall(area) => write!(
                f,
                "an area rule of {area} square units is kept by everything this grid can hold, \
                 so it would report nothing"
            ),
            WalkError::PerimeterRuleTooSmall(perimeter) => write!(
                f,
                "a perimeter rule of {perimeter} units is kept by everything this grid can hold, \
                 whose smallest shape has a boundary of four, so it would report nothing"
            ),
            WalkError::RuleTooSmall(reach) => write!(
                f,
                "a rule of {reach} units is kept by anything that is not touching, so it would \
                 report nothing"
            ),
        }
    }
}

impl std::error::Error for WalkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WalkError::Query(e) => Some(e),
            WalkError::Boolean(e) => Some(e),
            _ => None,
        }
    }
}

/// Every violation of `walk`'s rule in `over`, one at a time, region by region.
///
/// Each region is read with a halo of the rule, so a violation is neither invented nor missed at a
/// cut. What a halo does not settle is a violation two regions both see, and the answer here is to
/// **fuse at the cut**: a piece that reaches a boundary between regions is held and merged with
/// the pieces of the regions that follow, and what comes out of that merge is reported once the
/// area is walked. Everything else is reported as its region is read, which is what keeps the walk
/// streaming: what it holds is not the findings of a layout but only those crossing a cut.
///
/// Every region's answer is cut to the region, so a piece is held by the region it came from and by
/// no other, and the regions tile the area: a finding is the part of a violation inside `over`,
/// whatever the side.
pub fn walk(
    index: &Index,
    top: CellId,
    walk: &Walk,
    over: Rect,
    each: &mut dyn FnMut(&Finding) -> Control,
) -> Result<WalkSummary, WalkError> {
    if let Rule::Area { area, .. } | Rule::EnclosedArea { area, .. } = walk.measure {
        if area < 2 {
            return Err(WalkError::AreaRuleTooSmall(area));
        }
    } else if let Rule::Perimeter { perimeter, .. } = walk.measure {
        if perimeter < 5 {
            return Err(WalkError::PerimeterRuleTooSmall(perimeter));
        }
    } else if walk.measure.distance() < 2 {
        // The measure's own distance, since what an operand adds to the reach makes no rule of
        // one unit report anything.
        return Err(WalkError::RuleTooSmall(walk.measure.distance()));
    }
    let side = if walk.region_side == 0 {
        // A region is read with a halo of the reach on all sides, so one of side `s` reads
        // `(s + 2 * reach)` squared: a region narrower than the reach is nearly all halo and the
        // cutting costs more than it saves. Twice the reach caps that at four times the region.
        // It never mattered while every reach was a clearance; an area rule's reach is its own
        // area, and on a real block this choice is 6 s against 150 s for the same answer.
        crate::diff::chosen_side(over).max(walk.measure.reach().saturating_mul(2))
    } else {
        walk.region_side
    };
    let mut summary = WalkSummary {
        over,
        region_side: side,
        regions: 0,
        findings: 0,
        fused: 0,
        stopped: false,
    };
    // Only the pieces that reach a cut, which is what makes holding them affordable.
    let mut carried: Vec<Polygon> = Vec::new();
    'walk: for y in crate::diff::steps(over.min.y, over.max.y, side) {
        for x in crate::diff::steps(over.min.x, over.max.x, side) {
            let region = Rect {
                min: Point::new(x, y),
                max: Point::new(
                    crate::diff::upper(x, side, over.max.x),
                    crate::diff::upper(y, side, over.max.y),
                ),
            };
            summary.regions += 1;
            for piece in broken(index, top, &walk.measure, region)?.components() {
                let Some(bbox) = piece.bbox() else { continue };
                if reaches_a_cut(&bbox, &region, &over) {
                    carried.extend(piece.rects().iter().map(rect_polygon));
                    continue;
                }
                summary.findings += 1;
                if each(&finding(&walk.rule, &piece)) == Control::Stop {
                    summary.stopped = true;
                    break 'walk;
                }
            }
        }
    }
    if !summary.stopped && !carried.is_empty() {
        for piece in merge(&carried).map_err(WalkError::Boolean)?.components() {
            summary.findings += 1;
            summary.fused += 1;
            if each(&finding(&walk.rule, &piece)) == Control::Stop {
                summary.stopped = true;
                break;
            }
        }
    }
    Ok(summary)
}

/// What a check of several rules came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    /// The area checked: the box asked for, or the one [`area`] chose.
    pub over: Rect,
    /// One summary per rule walked, in the order of the rules. Shorter than the rules when the
    /// check was stopped, since the rules after the one stopped in are not walked.
    pub rules: Vec<WalkSummary>,
    /// Whether the caller stopped the check. A verdict of a stopped check is of what was reached.
    pub stopped: bool,
}

/// Why a check could not answer.
#[derive(Debug)]
pub enum CheckError {
    /// Reading the cell's box failed: the cell is not in the index, or the index is damaged.
    Query(IndexError),
    /// No rule was given. Refused rather than answered clean, since a check of no rules would
    /// pass every layout.
    NoRules,
    /// No area was given and the cell has no box, so there is nothing to check. Refused rather
    /// than answered clean, since a clean verdict is only of the area walked; the remedy is an
    /// area to check, so it is the caller's argument and not the file that is wrong.
    NoBox,
    /// The walk of one rule failed: `rule` is its position in the rules given.
    Walk {
        /// The position of the rule in the rules given.
        rule: usize,
        /// Why its walk failed.
        error: WalkError,
    },
}

impl CheckError {
    /// The machine code of this failure.
    pub fn code(&self) -> crate::error::ErrorCode {
        match self {
            CheckError::Query(e) => e.code(),
            CheckError::NoRules | CheckError::NoBox => crate::error::ErrorCode::InvalidArgument,
            CheckError::Walk { error, .. } => error.code(),
        }
    }

    /// The limit this failure hit, when it is one.
    pub fn limit(&self) -> Option<crate::error::Limit> {
        match self {
            CheckError::Query(e) => e.limit(),
            CheckError::NoRules | CheckError::NoBox => None,
            CheckError::Walk { error, .. } => error.limit(),
        }
    }
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckError::Query(e) => write!(f, "{e}"),
            CheckError::NoRules => f.write_str(
                "no rules to check: give at least one rule of space, width, enclosure, area, \
                 enclosed area or perimeter",
            ),
            CheckError::NoBox => f.write_str(
                "the cell has no box, so there is nothing to check; give a box to check over \
                 (--box on the command line, over= in Python, over in C)",
            ),
            CheckError::Walk { error, .. } => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CheckError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CheckError::Query(e) => Some(e),
            CheckError::NoRules | CheckError::NoBox => None,
            CheckError::Walk { error, .. } => Some(error),
        }
    }
}

/// The area a check of `walks` over `top` walks: `over` when one is given, and when not, `top`'s
/// own box grown by the largest reach the rules' operands add. [`CheckError::NoRules`] when
/// `walks` is empty and [`CheckError::NoBox`] for a cell with no box and no area, which a caller
/// can learn before it opens anything a check would write to.
///
/// The box is grown because a grown operand is wider than what it is grown from: a finding on a
/// layer grown by 5 can lie 5 past every drawn shape, and the cell's box alone would cut it. No
/// operand reaches out further than its reach, so the grown box holds every finding. For rules on
/// drawn layers it adds nothing.
pub fn area(
    index: &Index,
    top: CellId,
    walks: &[Walk],
    over: Option<Rect>,
) -> Result<Rect, CheckError> {
    if walks.is_empty() {
        return Err(CheckError::NoRules);
    }
    if let Some(over) = over {
        return Ok(over);
    }
    let bbox = index
        .cell(top)
        .map_err(CheckError::Query)?
        .bbox
        .ok_or(CheckError::NoBox)?;
    // The rule that reaches furthest, which is the one a box out of range is refused for: its
    // walk would be refused the same way, since its halo reaches further still.
    let (rule, by) = walks
        .iter()
        .map(|w| w.measure.operand_reach())
        .enumerate()
        .max_by_key(|&(_, by)| by)
        .unwrap_or((0, 0));
    grown_by(&bbox, by).ok_or(CheckError::Walk {
        rule,
        error: WalkError::HaloOutOfRange,
    })
}

/// Every violation of each of `walks` in `over`, or over the area [`area`] chooses when `over` is
/// `None`: each rule walked in turn by [`walk`], every finding handed to `each` with the position
/// of its rule. `Control::Stop` from `each` ends the check with what was reached, marked
/// [`Checked::stopped`]. This is the check every surface runs, so the area, the refusal of no
/// rules and of a cell with no box, and the stop are the same on all of them.
pub fn check(
    index: &Index,
    top: CellId,
    walks: &[Walk],
    over: Option<Rect>,
    each: &mut dyn FnMut(usize, &Finding) -> Control,
) -> Result<Checked, CheckError> {
    let over = area(index, top, walks, over)?;
    let mut checked = Checked {
        over,
        rules: Vec::with_capacity(walks.len()),
        stopped: false,
    };
    for (rule, one) in walks.iter().enumerate() {
        let summary = walk(index, top, one, over, &mut |f| each(rule, f))
            .map_err(|error| CheckError::Walk { rule, error })?;
        checked.rules.push(summary);
        if summary.stopped {
            checked.stopped = true;
            break;
        }
    }
    Ok(checked)
}

/// Where the rule is broken in `region`, read with a halo of the rule's reach.
///
/// Every one of these rules is a morphological question - what box fits where - so an answer must
/// not depend on how far the walk happened to look. What is read is every shape that meets the
/// halo, whole, and not the shapes beyond it: so the layer is exact inside the halo and not past
/// it, and the answer at a point is exact only where everything within the rule's reach of the
/// point lies inside the halo. That is the region, and the answer anywhere else is a guess.
///
/// The guess goes both ways. A shape left out can only take area from the layer, so past the
/// region width and enclosure report violations that are not there - the far end of a long rail
/// whose pad lies beyond the halo, judged without the pad - and spacing misses gaps that are. And
/// a guess changes with where the cuts fall: past the edge of `over`, where no region is exact,
/// what a spacing answer reached depended on which halos happened to cover it. So every answer is
/// cut to the region, the one place it is known to be right, and the fuse at the cuts joins what
/// the regions each report into the violation as a whole. The three that judge a whole shape or
/// hole by its size are exact past the region too, and are cut all the same, so that every rule
/// stops at the edge of `over` and none changes with the side.
///
/// The spacing rule also *needs* an edge of the world: its answer is taken against a box, since
/// outside a shape a gap is infinite and a box is how that is said. The halo is **not** that box,
/// and using it for both was a bug. A box acts as a shape's edge where it runs close to one, so a
/// halo whose own boundary lands less than the rule past the layer's outer edge turns the strip
/// between them into a gap narrower than the rule - a violation the layout does not hold, at some
/// region sizes and not others. The world's edge is therefore taken from the shapes that were
/// read: their box, grown by the rule, so no strip between a shape's edge and the world's is
/// narrower than the rule can measure.
fn broken(index: &Index, top: CellId, rule: &Rule, region: Rect) -> Result<Region, WalkError> {
    let halo = grown_by(&region, rule.reach()).ok_or(WalkError::HaloOutOfRange)?;
    // Each drawn layer is read and merged once for the region, however many times the rule's
    // operands name it: `Not(a, Shrunk(a, 1))`, or an enclosure whose two sides share a layer.
    // Every layer the rule names is used, so reading them all first reads nothing extra; what it
    // costs is holding them all at once, which a boolean of two of them does anyway.
    let mut drawn = BTreeMap::new();
    for key in rule.layers() {
        let layer = merge(&layer_polygons(index, top, key, halo)?).map_err(WalkError::Boolean)?;
        drawn.insert(key, layer);
    }
    // The drawn layers are exact inside the halo, so an operand is exact inside the halo shrunk
    // by its own reach, which holds everything within the measure's reach of the region.
    let read = |op: &Operand| op.evaluated(&drawn);
    let answer = match rule {
        Rule::Space { key, space } => {
            let layer = read(key)?;
            // No shapes means no gaps: there is nothing for one to be between.
            let Some(seen) = layer.bbox() else {
                return Ok(Region::default());
            };
            let world = grown_by(&seen, *space).ok_or(WalkError::HaloOutOfRange)?;
            layer.gaps_narrower_than(*space, world)
        }
        Rule::Width { key, width } => read(key)?.narrower_than(*width),
        // The holes that hold less than the rule. A hole is a bounded connected component of the
        // complement, and the halo is the box that complement is taken in - which is enough on
        // its own. A void reaching the halo's edge from this region has spanned the rule's own
        // area and so holds at least that much, so a void under the rule never touches that edge
        // and the outside, which always does, is never mistaken for a hole.
        Rule::EnclosedArea { key, area } => {
            let layer = read(key)?;
            let all = merge(&[rect_polygon(&halo)]).map_err(WalkError::Boolean)?;
            let voids: Vec<Polygon> = all
                .without(&layer)
                .components()
                .into_iter()
                .filter(|hole| {
                    hole.bbox().is_some_and(|b| inside(&b, &halo))
                        && hole.area() < u128::from(*area)
                })
                .flat_map(|hole| {
                    hole.rects()
                        .iter()
                        .map(rect_polygon)
                        .collect::<Vec<Polygon>>()
                })
                .collect();
            if voids.is_empty() {
                Region::default()
            } else {
                merge(&voids).map_err(WalkError::Boolean)?
            }
        }
        // The shapes that hold less than the rule. Judged here, as the other three are, because
        // the reach makes it sound to: a shape reaching the rule's own area past this halo holds
        // at least that much and keeps the rule, so one that is under it was read whole.
        Rule::Perimeter { key, perimeter } => {
            let short: Vec<Polygon> = read(key)?
                .components()
                .into_iter()
                .filter(|shape| shape.perimeter() < u128::from(*perimeter))
                .flat_map(|shape| {
                    shape
                        .rects()
                        .iter()
                        .map(rect_polygon)
                        .collect::<Vec<Polygon>>()
                })
                .collect();
            if short.is_empty() {
                Region::default()
            } else {
                merge(&short).map_err(WalkError::Boolean)?
            }
        }
        Rule::Area { key, area } => {
            let under: Vec<Polygon> = read(key)?
                .components()
                .into_iter()
                .filter(|shape| shape.area() < u128::from(*area))
                .flat_map(|shape| {
                    shape
                        .rects()
                        .iter()
                        .map(rect_polygon)
                        .collect::<Vec<Polygon>>()
                })
                .collect();
            if under.is_empty() {
                Region::default()
            } else {
                merge(&under).map_err(WalkError::Boolean)?
            }
        }
        Rule::Enclosure { key, by, enclosure } => {
            let (inner, outer) = (read(key)?, read(by)?);
            inner.not_enclosed_by(&outer, *enclosure)
        }
    };
    Ok(answer.clipped(&region))
}

fn finding(rule: &str, piece: &Region) -> Finding {
    Finding::new(rule, piece.rings_through_pinches())
}

/// Whether the piece reaches a boundary this region shares with another, which is where a
/// violation can be longer than any one region sees.
fn reaches_a_cut(bbox: &Rect, region: &Rect, over: &Rect) -> bool {
    (bbox.min.x <= region.min.x && region.min.x > over.min.x)
        || (bbox.max.x >= region.max.x && region.max.x < over.max.x)
        || (bbox.min.y <= region.min.y && region.min.y > over.min.y)
        || (bbox.max.y >= region.max.y && region.max.y < over.max.y)
}

/// Whether the box lies strictly inside the halo, touching none of its edges.
///
/// What the enclosed-area rule asks of a void to call it a hole: one that reaches the halo's edge
/// either carries on outside it or has already spanned the reach, and either way is not a hole
/// this region may report.
fn inside(b: &Rect, halo: &Rect) -> bool {
    b.min.x > halo.min.x && b.min.y > halo.min.y && b.max.x < halo.max.x && b.max.y < halo.max.y
}

fn rect_polygon(r: &Rect) -> Polygon {
    Polygon {
        points: vec![
            Point::new(r.min.x, r.min.y),
            Point::new(r.max.x, r.min.y),
            Point::new(r.max.x, r.max.y),
            Point::new(r.min.x, r.max.y),
        ],
    }
}

/// Every polygon of one layer in `window`, flat, from the index.
fn layer_polygons(
    index: &Index,
    top: CellId,
    key: LayerKey,
    window: Rect,
) -> Result<Vec<Polygon>, WalkError> {
    let query = Query {
        region: Some(window),
        layers: LayerFilter::Only(vec![key]),
        form: ResultForm::Flat,
        texts: false,
        ..Query::flat(top)
    };
    let mut out = Vec::new();
    let mut summarised = false;
    index.query(&query, &QueryOptions::default(), &mut |e: QueryEvent| {
        match e {
            QueryEvent::Shapes(ShapeBatch { starts, points, .. }) => {
                for w in starts.windows(2) {
                    out.push(Polygon {
                        points: points[w[0] as usize..w[1] as usize].to_vec(),
                    });
                }
            }
            QueryEvent::Texts(_) | QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
            QueryEvent::CellBoxes(_)
            | QueryEvent::Densities(_)
            | QueryEvent::Coverage(_)
            | QueryEvent::Repeated(_) => summarised = true,
        }
        Control::Continue
    })?;
    if summarised {
        return Err(WalkError::Summarised);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// The difference of two layouts, as findings.
// ---------------------------------------------------------------------------------------

/// The rule a piece of the difference on `key` is named by: `diff 68/20`.
pub fn difference_rule(key: LayerKey) -> String {
    format!("diff {}/{}", key.layer, key.datatype)
}

/// One piece of the difference of two layouts: a connected part of one layer that one file covers
/// and the other does not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DifferencePiece {
    /// Which file covers it: [`Which::First`] for what the second removed, [`Which::Second`] for
    /// what it added.
    pub side: Which,
    /// The layer it is on.
    pub key: LayerKey,
    /// The piece as a finding, named by [`difference_rule`].
    pub finding: Finding,
    /// The piece as a region, for a reader that fills it rather than outlines it.
    pub region: Region,
}

/// The difference of two layouts as findings: one per connected piece per layer per side, named
/// by [`difference_rule`], so a findings reader takes a difference as it takes a check.
///
/// A piece is of one side: what only the first file covers, or what only the second does. Where
/// the two touch - a shape moved by its own width, or a cell swapped for one beside it - they are
/// two pieces, since the one question a reader asks of a change that a piece of both cannot
/// answer is whether it was added or removed.
///
/// A walk of the difference ([`crate::diff::walk`]) hands its answer over region by region, each
/// cut to its region, so a piece longer than a region arrives in parts. This is the fuse the
/// check's [`walk`] makes at its cuts: a part that reaches its region's edge is held, the parts
/// held are merged once the walk is over ([`DifferencePieces::finish`]), and everything else is
/// handed on as its region arrives. A piece comes out whole whatever the region side, and what is
/// held is only what lies along a cut.
#[derive(Debug, Default)]
pub struct DifferencePieces {
    carried: BTreeMap<(LayerKey, Which), Vec<Polygon>>,
}

impl DifferencePieces {
    /// Nothing held yet.
    pub fn new() -> DifferencePieces {
        DifferencePieces::default()
    }

    /// One region's difference: each piece clear of the region's edge goes to `each`, and the
    /// rest is held for [`DifferencePieces::finish`]. Gives back `Stop` when `each` did.
    pub fn add(
        &mut self,
        difference: &crate::diff::Difference,
        each: &mut dyn FnMut(DifferencePiece) -> Control,
    ) -> Control {
        let region = difference.region();
        for layer in difference.layers() {
            let rule = difference_rule(layer.key);
            for (side, part) in [
                (Which::First, &layer.first_only),
                (Which::Second, &layer.second_only),
            ] {
                for piece in part.components() {
                    let Some(b) = piece.bbox() else { continue };
                    let at_edge = b.min.x <= region.min.x
                        || b.min.y <= region.min.y
                        || b.max.x >= region.max.x
                        || b.max.y >= region.max.y;
                    if at_edge {
                        self.carried
                            .entry((layer.key, side))
                            .or_default()
                            .extend(piece.rects().iter().map(rect_polygon));
                    } else if each(sided(&rule, layer.key, side, piece)) == Control::Stop {
                        return Control::Stop;
                    }
                }
            }
        }
        Control::Continue
    }

    /// The pieces held at the cuts, merged layer by layer and side by side and handed to `each`:
    /// called once, when the walk is over.
    pub fn finish(
        self,
        each: &mut dyn FnMut(DifferencePiece) -> Control,
    ) -> Result<(), BooleanError> {
        for ((key, side), parts) in self.carried {
            let rule = difference_rule(key);
            for piece in merge(&parts)?.components() {
                if each(sided(&rule, key, side, piece)) == Control::Stop {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

/// The regions along the longer side of a window [`window_pieces`] cuts it into before any is
/// quartered: few enough that a small window is a few queries, enough that the workers have a
/// region each.
pub const WINDOW_REGIONS: u64 = 8;

/// The most points of the two files a region of [`window_pieces`] is compared with at once. Each
/// region costs its queries a fixed time, and its boolean a time that grows faster than its
/// points, as the sweep crosses more edges on longer scan lines. On a placed and routed block
/// this is about where the two balance, and a whole die is compared in less memory than one walk
/// of a coarser cut takes.
pub const REGION_POINTS: u64 = 1 << 18;

/// Why the difference over a window could not be cut into pieces.
#[derive(Debug)]
pub enum WindowError {
    /// The walk failed: a read, a cancel, or more geometry than the bound.
    Walk(DiffError),
    /// The pieces held at the cuts could not be merged.
    Merge(BooleanError),
}

impl std::fmt::Display for WindowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowError::Walk(e) => write!(f, "{e}"),
            WindowError::Merge(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WindowError {}

/// The difference of `a` and `b` over a window on screen or in a picture, as the pieces
/// [`DifferencePieces`] cuts it into, with what the walk found: what the viewer and `rectilis
/// render --view` draw, by one walk with one set of options.
///
/// Only the layers `layers` lets through are compared, so a picture that hides a layer is not
/// coloured by its difference. It reads at most `bytes` of geometry from the two files, when
/// given, and fails with [`IndexError::BudgetExceeded`] past that rather than answer for part of
/// the window, and stops at `cancel`. Neither shortcut of [`DiffOptions`] is taken: each answers a
/// whole layout at the price of reading every cell of both, and a window is answered again
/// whenever it moves.
///
/// The window is cut into [`WINDOW_REGIONS`] along its longer side, and a region holding more than
/// [`REGION_POINTS`] points of the two files between them is compared as its quarters instead, so
/// the cut follows the density of the layouts rather than the size of the window. `workers`
/// regions are compared at once.
pub fn window_pieces(
    a: &Side,
    b: &Side,
    window: Rect,
    layers: &LayerFilter,
    bytes: Option<u64>,
    cancel: Option<&CancelFlag>,
    workers: usize,
) -> Result<(Vec<DifferencePiece>, Summary), WindowError> {
    let options = DiffOptions {
        layers: layers.clone(),
        region_side: window
            .width()
            .max(window.height())
            .div_ceil(WINDOW_REGIONS)
            .max(1),
        skip_identical: false,
        skip_shared_hierarchy: false,
        ..DiffOptions::default()
    };
    let bounds = Bounds { cancel, bytes };
    let mut pieces = Vec::new();
    let mut cut = DifferencePieces::new();
    let summary = walk_in(
        a,
        b,
        window,
        &options,
        &Meter::new(bounds),
        Pace {
            workers,
            most_points: Some(REGION_POINTS),
        },
        &mut |d| {
            cut.add(d, &mut |p| {
                pieces.push(p);
                Control::Continue
            })
        },
    )
    .map_err(WindowError::Walk)?;
    cut.finish(&mut |p| {
        pieces.push(p);
        Control::Continue
    })
    .map_err(WindowError::Merge)?;
    Ok((pieces, summary))
}

fn sided(rule: &str, key: LayerKey, side: Which, piece: Region) -> DifferencePiece {
    DifferencePiece {
        side,
        key,
        finding: finding(rule, &piece),
        region: piece,
    }
}

// ---------------------------------------------------------------------------------------
// Waivers.
// ---------------------------------------------------------------------------------------

/// A decision that one violation may stand.
///
/// What the field asks of a waiver is three things, and all three are here because all three break
/// in practice: it applies to one violation at one place, it is reversible, and it records who
/// decided and why. The geometry is what matches - the same exact boolean engine that found the
/// violation - and the rest is carried through to the report so that a reader meeting a waived
/// violation can see the decision rather than guess at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiver {
    /// The rule this waives, or `None` for any rule.
    pub rule: Option<String>,
    /// The category and cell the rule is waived in, or `None` for any. A waiver read from a
    /// review names its finding whole, so it waives that finding and no other of the same rule
    /// name: the same name under another category, or in another cell's frame, is another rule
    /// at another place.
    pub scope: Option<Scope>,
    /// The geometry it covers, as a finding's piece is: rings in any order and either way round,
    /// a point covered when an odd number of them go round it.
    pub piece: Vec<Polygon>,
    /// How far outside that geometry a violation may still sit, in database units. The same
    /// measure the rules use, so a tolerance of `t` allows a violation anywhere a square of side
    /// `2t` centred in the waiver reaches.
    pub tolerance: u64,
    /// Who decided. A waiver is agreed by two parties in this field, so a name is not a courtesy.
    pub decider: Option<String>,
    /// Why.
    pub reason: Option<String>,
    /// When, as the file gave it.
    pub date: Option<String>,
}

/// Where a waiver applies: the category its rule is filed under and the cell its geometry is
/// drawn in, `None` for the top cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// The category, outermost first; empty for a rule filed under none.
    pub category: Vec<String>,
    /// The cell, `None` for the top. An empty name is the top as well.
    pub cell: Option<String>,
}

impl Scope {
    /// Whether `finding` is filed under this category and drawn in this cell.
    pub fn holds(&self, finding: &Finding) -> bool {
        self.category == finding.category && cell_of(&self.cell) == cell_of(&finding.cell)
    }
}

/// A finding's cell as every comparison reads it: `None` and an empty name are both the top.
pub fn cell_of(cell: &Option<String>) -> Option<&str> {
    cell.as_deref().filter(|c| !c.is_empty())
}

/// Why a set of waivers could not be prepared. `at` is the waiver's position in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaiverError {
    /// The waiver's geometry is not rectilinear.
    NotRectilinear {
        /// The waiver's position in the list.
        at: usize,
        /// What is wrong with its rings.
        error: BooleanError,
    },
    /// Two of the waiver's rings, by position in its piece, share area and neither holds the
    /// other, or they are the same ring.
    ///
    /// A ring inside another is a hole whichever comes first, and rings that share no area are
    /// separate parts, so every set of rings a finding is written with passes. Overlapping rings
    /// are not a boundary: read by parity their overlap is left out, which nobody drawing two
    /// boxes over one place means.
    Overlapping {
        /// The waiver's position in the list.
        at: usize,
        /// The two rings, by position in the waiver's piece.
        rings: [usize; 2],
    },
}

impl std::fmt::Display for WaiverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WaiverError::NotRectilinear { at, error } => {
                write!(f, "waiver {at}'s geometry is not rectilinear: {error}")
            }
            WaiverError::Overlapping {
                at,
                rings: [one, other],
            } => write!(
                f,
                "waiver {at}'s rings {one} and {other} overlap without one holding the other"
            ),
        }
    }
}

impl std::error::Error for WaiverError {}

/// The first two rings, by position, that share area without one holding the other, given each
/// ring's own inside.
///
/// Holding is decided by area alone, which is exact: the shared part is the whole of the smaller
/// ring exactly when that ring lies inside the other. Two rings of the same area that share all of
/// it are the same ring, which parity reads as nothing, and are refused as well.
fn overlapping_rings(filled: &[Region]) -> Option<[usize; 2]> {
    for (i, one) in filled.iter().enumerate() {
        for (j, other) in filled.iter().enumerate().skip(i + 1) {
            let shared = one.intersected(other).area();
            let (a, b) = (one.area(), other.area());
            if shared != 0 && (shared != a.min(b) || a == b) {
                return Some([i, j]);
            }
        }
    }
    None
}

/// A set of waivers, with the geometry prepared and a record of which ones were used.
///
/// The record is the point: a waiver that covered nothing in the run is **stale**, and without
/// somewhere to notice that, over-waiving is permanent and invisible - the waiver goes on
/// suppressing nothing for ever. Nobody in this field provides it.
#[derive(Clone, Debug)]
pub struct Waivers {
    waivers: Vec<Waiver>,
    /// Per waiver, the geometry it allows: its own, grown by its tolerance.
    allowed: Vec<Region>,
    /// Per waiver, how many findings it covered.
    used: Vec<u64>,
}

impl Waivers {
    /// Prepares a set, taking each waiver's geometry once rather than once per finding.
    ///
    /// Fails if a waiver's own geometry is not rectilinear, which is the same refusal the rules
    /// make: a waiver this engine cannot measure is not a waiver it can apply. Fails too if two
    /// rings of one waiver overlap without one holding the other, or are the same ring: the rings
    /// are read by parity, so the overlap would be left out, and a waiver covering less than it
    /// was drawn to cover is reported stale with nothing to say why.
    pub fn new(waivers: Vec<Waiver>) -> Result<Waivers, WaiverError> {
        let allowed = waivers
            .iter()
            .enumerate()
            .map(|(at, w)| {
                let not_rectilinear = |error| WaiverError::NotRectilinear { at, error };
                let filled = w
                    .piece
                    .iter()
                    .map(|ring| Region::from_rings(std::slice::from_ref(ring)))
                    .collect::<Result<Vec<Region>, BooleanError>>()
                    .map_err(not_rectilinear)?;
                if let Some(rings) = overlapping_rings(&filled) {
                    return Err(WaiverError::Overlapping { at, rings });
                }
                Ok(Region::from_rings(&w.piece)
                    .map_err(not_rectilinear)?
                    .grown(w.tolerance))
            })
            .collect::<Result<Vec<Region>, WaiverError>>()?;
        let used = vec![0; waivers.len()];
        Ok(Waivers {
            waivers,
            allowed,
            used,
        })
    }

    /// Which waiver covers `finding`, by position, or `None` when none does. Counts the use.
    ///
    /// A waiver covers a finding when the whole of the violation lies inside what the waiver
    /// allows. Part of a violation is not enough: a waiver that covers half of a real violation
    /// would otherwise hide the other half, which is the one thing a waiver must not do.
    ///
    /// By position rather than by reference so that a caller can go on using the set - asking
    /// about the next finding, and for the stale waivers at the end - while holding the answer.
    pub fn covering(&mut self, finding: &Finding) -> Result<Option<usize>, BooleanError> {
        let piece = Region::from_rings(&finding.piece)?;
        for (i, waiver) in self.waivers.iter().enumerate() {
            if waiver
                .rule
                .as_ref()
                .is_some_and(|rule| rule != &finding.rule)
                || waiver.scope.as_ref().is_some_and(|s| !s.holds(finding))
            {
                continue;
            }
            if piece.without(&self.allowed[i]).is_empty() {
                self.used[i] += 1;
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// One waiver by position, as [`Waivers::covering`] gives it.
    pub fn at(&self, i: usize) -> &Waiver {
        &self.waivers[i]
    }

    /// Every waiver that covered nothing, with the reason and the date it carries.
    pub fn stale(&self) -> impl Iterator<Item = &Waiver> {
        self.waivers
            .iter()
            .zip(&self.used)
            .filter(|(_, used)| **used == 0)
            .map(|(waiver, _)| waiver)
    }

    /// Every waiver, with how many findings it covered.
    pub fn used(&self) -> impl Iterator<Item = (&Waiver, u64)> {
        self.waivers.iter().zip(self.used.iter().copied())
    }

    /// How many waivers there are.
    pub fn len(&self) -> usize {
        self.waivers.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.waivers.is_empty()
    }
}

// ---------------------------------------------------------------------------------------
// The review: what a reader decided about each finding of a run.
// ---------------------------------------------------------------------------------------

/// How far a reader has got with one finding. One flag per finding, because each says more than
/// the one before it: a finding marked important or waived has been looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Flag {
    /// Looked at, and nothing decided.
    Visited,
    /// Looked at, and to be fixed before anything else.
    Important,
    /// Looked at, and allowed to stand. A waived line of a review is a waiver: the same record,
    /// read by the same reader, so `rectilis check --waivers` takes the review file as it is.
    Waived,
}

impl Flag {
    /// The word a review file holds.
    pub fn name(self) -> &'static str {
        match self {
            Flag::Visited => "visited",
            Flag::Important => "important",
            Flag::Waived => "waived",
        }
    }

    /// The flag a review file's word names, or `None` for any other word.
    pub fn from_name(word: &str) -> Option<Flag> {
        match word {
            "visited" => Some(Flag::Visited),
            "important" => Some(Flag::Important),
            "waived" => Some(Flag::Waived),
            _ => None,
        }
    }
}

/// One line of a review: a finding, what was decided about it, and by whom.
///
/// The review is a file of its own beside the findings rather than fields of them, so that a run
/// stays what the checker reported and a second reader's review of the same run is a second file.
/// The line carries the finding's rule and piece as well as its key, which is what makes a waived
/// line a waiver as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    /// The finding reviewed: its category, rule, cell and piece. Its source is not part of the
    /// record, since the same finding from a rerun is the same finding.
    pub finding: Finding,
    /// What was decided.
    pub flag: Flag,
    /// What the reader wrote about it. For a waived finding this is the reason the waiver gives.
    pub note: Option<String>,
    /// Who decided.
    pub decider: Option<String>,
    /// When, as the reader gave it.
    pub date: Option<String>,
}

impl Review {
    /// The key of the finding reviewed: see [`review_key`].
    pub fn key(&self) -> String {
        review_key(&self.finding)
    }
}

/// The key a review line is filed under: a hash of the finding's category, rule, cell and
/// geometry, as 32 hexadecimal digits.
///
/// A run numbers nothing that survives a rerun, so the key is taken from what the finding *is*.
/// The geometry is hashed in one written form whatever form it was given in - a vertex that
/// repeats the one before it, or lies on the straight run between its neighbours, dropped; each
/// ring started at its least point and run the way that reads least; the rings in order - so the
/// same rings written from another start, the other way round, in another order or with a
/// repeated or a collinear vertex have the same key. The rings are hashed and not the area they
/// cover, so a piece cut into rings another way - two boxes side by side for the one outline they
/// make - has another key. Its source is left out, since the same violation reported by a rerun is
/// the same finding to review, and no cell and a cell of no name are the same, the top.
pub fn review_key(finding: &Finding) -> String {
    fn text(bytes: &mut Vec<u8>, s: &str) {
        bytes.extend_from_slice(&(s.len() as u64).to_le_bytes());
        bytes.extend_from_slice(s.as_bytes());
    }
    let mut bytes = Vec::new();
    text(&mut bytes, "category");
    // The count first, so a group named like a field cannot pass for one.
    bytes.extend_from_slice(&(finding.category.len() as u64).to_le_bytes());
    for group in &finding.category {
        text(&mut bytes, group);
    }
    text(&mut bytes, "rule");
    text(&mut bytes, &finding.rule);
    text(&mut bytes, "cell");
    text(&mut bytes, cell_of(&finding.cell).unwrap_or(""));
    let mut rings: Vec<Vec<Point>> = finding.piece.iter().map(written_ring).collect();
    rings.sort_unstable_by(|a, b| {
        a.iter()
            .map(|p| (p.x, p.y))
            .cmp(b.iter().map(|p| (p.x, p.y)))
    });
    for ring in rings {
        bytes.extend_from_slice(&(ring.len() as u64).to_le_bytes());
        for p in ring {
            bytes.extend_from_slice(&p.x.to_le_bytes());
            bytes.extend_from_slice(&p.y.to_le_bytes());
        }
    }
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(&bytes))
}

/// One branch of the tree of a run's findings: a category, or a rule at its leaf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    /// The names from the root down: a finding's category, then its rule.
    pub path: Vec<String>,
    /// The findings filed at or under it.
    pub under: u64,
    /// The findings filed at exactly it, which only a rule has unless a results file put an item
    /// on a category that also has categories under it.
    pub here: u64,
}

/// The tree a reader browses a run by: every branch a finding is filed at or under, each parent
/// before its children and the children in the order the run first names them.
///
/// Each branch is found by its path in a hash map and knows its children, so the tree is built in
/// time in proportion to the findings and their depth, however many branches it has.
pub fn tree(findings: &[Finding]) -> Vec<Branch> {
    let mut flat: Vec<Branch> = Vec::new();
    // Per branch, its children in the order first met; and the roots.
    let mut children: Vec<Vec<usize>> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    let mut place: std::collections::HashMap<Vec<String>, usize> = std::collections::HashMap::new();
    for f in findings {
        let mut path = f.category.clone();
        path.push(f.rule.clone());
        let mut parent: Option<usize> = None;
        for depth in 1..=path.len() {
            let at = match place.get(&path[..depth]) {
                Some(&at) => at,
                None => {
                    let at = flat.len();
                    flat.push(Branch {
                        path: path[..depth].to_vec(),
                        under: 0,
                        here: 0,
                    });
                    children.push(Vec::new());
                    match parent {
                        Some(p) => children[p].push(at),
                        None => roots.push(at),
                    }
                    place.insert(path[..depth].to_vec(), at);
                    at
                }
            };
            flat[at].under += 1;
            if depth == path.len() {
                flat[at].here += 1;
            }
            parent = Some(at);
        }
    }
    // Parents before children: a walk from each root in the order first met.
    let mut out = Vec::with_capacity(flat.len());
    let mut stack: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(i) = stack.pop() {
        stack.extend(children[i].iter().rev());
        out.push(flat[i].clone());
    }
    out
}

/// Today's date in UTC, `YYYY-MM-DD`, for a review a reader makes now.
pub fn date_today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    date_of_day(i64::try_from(secs / 86_400).unwrap_or(0))
}

/// The civil date of day `days` after 1970-01-01, by the proleptic Gregorian calendar.
fn date_of_day(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// A ring in its one written form: with no repeated and no collinear vertex, started at its least
/// point, run whichever way gives the lesser sequence.
fn written_ring(ring: &Polygon) -> Vec<Point> {
    let mut points = simplified(&ring.points);
    let Some(start) = (0..points.len()).min_by_key(|&i| (points[i].x, points[i].y)) else {
        return points;
    };
    points.rotate_left(start);
    let mut back = points.clone();
    back[1..].reverse();
    let key = |ring: &[Point]| ring.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
    if key(&back) < key(&points) {
        back
    } else {
        points
    }
}

/// `ring` read round as a loop, with each vertex that repeats the one before it and each that lies
/// on the straight run between its neighbours dropped: a closing point that repeats the first,
/// a point in the middle of an edge, and the tip of a spike that runs out and back along a line.
fn simplified(ring: &[Point]) -> Vec<Point> {
    let collinear = |a: Point, b: Point, c: Point| {
        let d = |p: Point, q: Point| {
            (
                i128::from(q.x) - i128::from(p.x),
                i128::from(q.y) - i128::from(p.y),
            )
        };
        let ((ux, uy), (vx, vy)) = (d(a, b), d(a, c));
        ux * vy == uy * vx
    };
    let mut out: std::collections::VecDeque<Point> =
        std::collections::VecDeque::with_capacity(ring.len());
    for &p in ring {
        while out.len() >= 2 && collinear(out[out.len() - 2], out[out.len() - 1], p) {
            out.pop_back();
        }
        if out.back() != Some(&p) {
            out.push_back(p);
        }
    }
    // The seam, where the last vertices meet the first.
    loop {
        let n = out.len();
        if (n >= 2 && out[0] == out[n - 1]) || (n >= 3 && collinear(out[n - 2], out[n - 1], out[0]))
        {
            out.pop_back();
        } else if n >= 3 && collinear(out[n - 1], out[0], out[1]) {
            out.pop_front();
        } else {
            break;
        }
    }
    out.into()
}

/// What became of one place in the layout between two runs of the same rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Broken in both runs, and the violating geometry is identical.
    Unchanged,
    /// Broken in both runs, and the geometry differs: the place was worked on and is still broken.
    Changed,
    /// Broken in the first run and not the second.
    Fixed,
    /// Broken in the second run and not the first.
    New,
}

impl Change {
    /// The word a report prints, which is also what the JSON carries.
    pub fn name(self) -> &'static str {
        match self {
            Change::Unchanged => "unchanged",
            Change::Changed => "changed",
            Change::Fixed => "fixed",
            Change::New => "new",
        }
    }
}

/// One place in the layout, with the findings each run reported there.
///
/// Not a pair: an edit can split one violation into two or join two into one, so the two runs need
/// not even agree on how many violations a place holds. The group is what both runs said about one
/// place, and the counts on either side are part of the answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    /// The rule, which both sides share: a place can break two rules at once, and that is two
    /// groups.
    pub rule: String,
    /// The category the rule sits under, which both sides share as well: the same rule name filed
    /// under two groups is two rules.
    pub category: Vec<String>,
    /// The cell both sides' pieces are drawn in, `None` for the top: coordinates in two cells'
    /// frames are not one place however they overlap.
    pub cell: Option<String>,
    /// What became of the place.
    pub change: Change,
    /// The findings the first run reported here, as positions in the slice given, ascending.
    pub before: Vec<usize>,
    /// The findings the second run reported here, as positions in the slice given, ascending.
    pub after: Vec<usize>,
}

/// Compares two runs of findings, reporting what became of each place in the layout.
///
/// Two findings are the same place when they are of the same rule, filed under the same category
/// and drawn in the same cell, and their geometry overlaps - by area, so that two violations
/// sharing only an edge stay two places rather than chaining a whole layer into one group. Overlap is not a pairing, so the places are the connected
/// components of what overlaps what, and a group may hold one finding on one side and several on
/// the other.
///
/// Why geometry rather than an identity: this field has no identity for a violation that survives
/// an edit. A commercial checker numbers its findings per run, and the numbers move when anything
/// moves, so a reader given two runs' numbers learns nothing from the pair. Comparing the geometry
/// with the same exact engine that found the violations needs no identity at all, and answers the
/// question a reviewer actually asks: what did my edit fix, and what did it break.
///
/// `tolerance` is how far a violation may have moved and still count as the same place, in
/// database units - for a layout whose cells shifted between the runs. It decides what *matches*,
/// never what counts as unchanged: a group of two findings that matched only because of the
/// tolerance is [`Change::Changed`], because the geometry is not the same.
///
/// Fails only on a piece this engine cannot measure, which is the same refusal the rules make.
pub fn compare(
    before: &[Finding],
    after: &[Finding],
    tolerance: u64,
) -> Result<Vec<Group>, BooleanError> {
    // Each run's findings by what they must share, found by a hash map in one pass over each, so
    // a run of many rules is not walked once per rule.
    let mut sides: std::collections::HashMap<RuleKey<'_>, (Vec<usize>, Vec<usize>)> =
        std::collections::HashMap::new();
    for (i, f) in before.iter().enumerate() {
        sides.entry(rule_key(f)).or_default().0.push(i);
    }
    for (j, f) in after.iter().enumerate() {
        sides.entry(rule_key(f)).or_default().1.push(j);
    }
    let mut rules: Vec<RuleKey<'_>> = sides.keys().copied().collect();
    rules.sort_unstable();

    let mut groups = Vec::new();
    for key in rules {
        let (category, rule, cell) = key;
        let (mine, theirs) = sides.remove(&key).unwrap_or_default();
        let a = regions(before, &mine)?;
        let b = regions(after, &theirs)?;
        // The reach is the first run's geometry grown by the tolerance, and only the first run's:
        // growing both sides would let the tolerance be spent twice over.
        let reach: Vec<Region> = a
            .iter()
            .map(|region| match tolerance {
                0 => region.clone(),
                by => region.grown(by),
            })
            .collect();

        // A sweep rather than every pair against every pair. The second run's findings in order
        // of their left edge, so each of the first run's scans only the stretch that can reach
        // it; testing every pair is quadratic, and a run with tens of thousands of findings is
        // ordinary rather than extreme. The widest box is how far left of a finding another one
        // can start and still reach it, which is what makes the lower end of the stretch sound.
        let mut order: Vec<usize> = (0..b.len()).collect();
        let left = |region: &Region| region.bbox().map_or(i64::MAX, |seen| seen.min.x);
        order.sort_by_key(|&j| left(&b[j]));
        let widest = b
            .iter()
            .filter_map(Region::bbox)
            .map(|seen| seen.max.x.abs_diff(seen.min.x))
            .max()
            .unwrap_or(0);

        let mut place = Places::new(mine.len() + theirs.len());
        for (i, one) in reach.iter().enumerate() {
            let Some(near) = one.bbox() else { continue };
            // A box can be wider than `i64` says, and then nothing lies too far left of it.
            let from = near
                .min
                .x
                .checked_sub_unsigned(widest)
                .map_or(0, |floor| order.partition_point(|&j| left(&b[j]) < floor));
            for &j in &order[from..] {
                if left(&b[j]) > near.max.x {
                    break;
                }
                let other = &b[j];
                if other.bbox().is_some_and(|seen| seen.intersects(&near)) && overlaps(one, other) {
                    place.join(i, mine.len() + j);
                }
            }
        }

        let mut found: Vec<Group> = place
            .components(mine.len())
            .into_iter()
            .map(|(here, there)| {
                let change = match (here.is_empty(), there.is_empty()) {
                    (false, true) => Change::Fixed,
                    (true, false) => Change::New,
                    // Both sides exist, so the place is still broken; the question is whether
                    // anything about it moved. Measured on the geometry as given, with no
                    // tolerance.
                    _ => {
                        let was = union(&a, &here)?;
                        let is = union(&b, &there)?;
                        if was.without(&is).is_empty() && is.without(&was).is_empty() {
                            Change::Unchanged
                        } else {
                            Change::Changed
                        }
                    }
                };
                Ok(Group {
                    rule: rule.to_string(),
                    category: category.to_vec(),
                    cell: cell.map(str::to_string),
                    change,
                    before: here.iter().map(|&i| mine[i]).collect(),
                    after: there.iter().map(|&j| theirs[j]).collect(),
                })
            })
            .collect::<Result<Vec<Group>, BooleanError>>()?;
        // A deterministic order, which a report and a test both need: by where the place first
        // appears in the first run, and after those the places only the second run has.
        found.sort_by_key(|group| {
            (
                group.before.is_empty(),
                *group.before.first().or(group.after.first()).unwrap_or(&0),
            )
        });
        groups.extend(found);
    }
    Ok(groups)
}

/// What two findings must share to be compared at all: the category, the rule and the cell.
type RuleKey<'a> = (&'a [String], &'a str, Option<&'a str>);

fn rule_key(finding: &Finding) -> RuleKey<'_> {
    (&finding.category, &finding.rule, cell_of(&finding.cell))
}

/// The pieces at those positions, as regions.
fn regions(findings: &[Finding], at: &[usize]) -> Result<Vec<Region>, BooleanError> {
    at.iter()
        .map(|&i| Region::from_rings(&findings[i].piece))
        .collect::<Result<Vec<Region>, BooleanError>>()
}

/// Whether the two regions share area. A shared edge is not shared area.
fn overlaps(one: &Region, other: &Region) -> bool {
    one.without(other).area() != one.area()
}

/// Those regions as one.
fn union(regions: &[Region], at: &[usize]) -> Result<Region, BooleanError> {
    let polygons: Vec<Polygon> = at
        .iter()
        .flat_map(|&i| regions[i].rects().iter().map(rect_polygon))
        .collect();
    merge(&polygons)
}

/// Which findings belong to the same place, by union-find over both runs at once: the first run's
/// findings first, then the second run's.
struct Places {
    parent: Vec<usize>,
}

impl Places {
    fn new(n: usize) -> Places {
        Places {
            parent: (0..n).collect(),
        }
    }

    fn root(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            let up = self.parent[i];
            self.parent[i] = self.parent[up];
            i = self.parent[i];
        }
        i
    }

    fn join(&mut self, i: usize, j: usize) {
        let (i, j) = (self.root(i), self.root(j));
        if i != j {
            self.parent[j] = i;
        }
    }

    /// Each place as its members on either side of `split`, with the indices made local to their
    /// own run and ascending. In order of their lowest member, so the answer does not depend on a
    /// hash.
    fn components(&mut self, split: usize) -> Vec<(Vec<usize>, Vec<usize>)> {
        // Where each root's place landed, by root, rather than a scan of the places so far:
        // that scan is the other quadratic in a comparison of two large runs.
        let mut slot = vec![usize::MAX; self.parent.len()];
        let mut places: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
        for i in 0..self.parent.len() {
            let root = self.root(i);
            if slot[root] == usize::MAX {
                slot[root] = places.len();
                places.push((Vec::new(), Vec::new()));
            }
            let at = slot[root];
            if i < split {
                places[at].0.push(i);
            } else {
                places[at].1.push(i - split);
            }
        }
        places
    }
}

#[cfg(test)]
mod date_tests {
    use super::date_of_day;

    #[test]
    fn days_are_the_civil_dates() {
        assert_eq!(date_of_day(0), "1970-01-01");
        assert_eq!(date_of_day(59), "1970-03-01");
        assert_eq!(date_of_day(11_016), "2000-02-29");
        assert_eq!(date_of_day(20_785), "2026-11-28");
        assert_eq!(date_of_day(-1), "1969-12-31");
    }
}
