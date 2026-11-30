// SPDX-License-Identifier: MIT OR Apache-2.0
//! Layout versus layout: the exact difference between two indexed files over a region.
//!
//! One layer of one file is an area of the plane, the union of its polygons, so the difference on
//! that layer is the symmetric difference of two such areas: what one file covers and the other
//! does not, either way round. It is computed by [`rectilis_geom::boolean`] with [`BoolOp::Xor`] and
//! reported as the area it covers, exactly, in output units squared. A file against itself is
//! empty on every layer, which is the whole of what a gate in continuous integration asks.
//!
//! Exactly, with two results that say when it is not: a layer the boolean engine cannot take is a
//! [`Refusal`], and a cell whose geometry does not land on the database grid - anything under a
//! placement turned by other than a right angle - is a [`RoundedCell`]. A difference holding
//! either is not [complete](Difference::is_complete), and the area it reports is then a figure
//! with a stated limit rather than a measurement.
//!
//! There are two engines, and so two entry points: [`compare`] and [`walk`] take rectilinear
//! geometry and refuse the rest, and [`compare_oct`] and [`walk_oct`] take octilinear geometry -
//! edges at multiples of forty-five degrees - and answer in eighths of a square database unit,
//! which is the unit such an area is a whole number of. Which engine answered travels with the
//! number as an [`Area`], because a figure eight times the size of what a caller expected is the
//! one mistake a renamed field cannot make and a reused one can. Everything else about a walk -
//! how the area is cut into regions, which of them a fingerprint lets it skip, how a refusal is
//! recorded - is written once, over [`DiffRegion`].
//!
//! The comparison is of one region, so a caller with a die to cover walks it region by region and
//! adds the areas up. The queries are built here rather than taken from the caller, because a
//! query that summarised anything would drop geometry and answer "no difference" for a layout that
//! differs, and that is the one wrong answer a gate must never give.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use rayon::prelude::*;
use rectilis_geom::{
    BoolOp, BooleanError, OctRegion, Point, Polygon, Rect, Region, boolean, boolean_oct,
};

use crate::error::IndexError;
use crate::layer_map::LayerRules;
use crate::model::{CancelFlag, CellId, Control, LayerKey};
use crate::prune::{BothFingerprints, Budget, both_fingerprints, with_fingerprints};
use crate::query::{
    LayerFilter, Query, QueryContext, QueryEvent, QueryOptions, ResultForm, ShapeBatch,
};
use crate::reader::Index;

/// One side of a comparison: an index and the cell in it to compare.
pub struct Side<'a> {
    /// The index to read.
    pub index: &'a Index,
    /// The cell in it to compare, which is one of its top cells unless a caller asked
    /// for another.
    pub top: CellId,
}

/// Which side of a comparison something came from: where a refusal was met, or which file alone
/// covers a part of the difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Which {
    /// The first file given.
    First,
    /// The second.
    Second,
}

impl Which {
    /// The side as the reports name it: `first` or `second`.
    pub fn name(self) -> &'static str {
        match self {
            Which::First => "first",
            Which::Second => "second",
        }
    }
}

/// An exact area, in the unit the engine that measured it is exact in.
///
/// Two units rather than one because the two engines are exact in different ones: a rectilinear
/// region covers a whole number of square database units, and an octilinear one a whole number of
/// eighths of one. One number would have to be in the smaller unit everywhere, which multiplies by
/// eight every figure a caller already reads, or in the larger one, which could only round an
/// octilinear answer. So the unit travels with the number, and a caller has to look at it to get a
/// number out.
#[derive(Clone, Copy, Debug)]
pub enum Area {
    /// Square database units: what the rectilinear engine measures in.
    Units(u128),
    /// Eighths of a square database unit: what the octilinear engine measures in.
    Eighths(u128),
}

impl Area {
    /// The area in eighths of a square database unit, the unit both engines can state, or `None`
    /// when a whole-unit area is past expressing that way.
    ///
    /// Only a comparison of a rectilinear area with an octilinear one needs it, and `None` needs
    /// an area past an eighth of what `u128` holds, which is an eighth of the whole coordinate
    /// plane: a difference covering it is not a layout. It is `None` and not a saturated number
    /// because two saturated numbers would compare equal, and comparing is what this is for.
    pub fn eighths(self) -> Option<u128> {
        match self {
            Area::Units(n) => n.checked_mul(8),
            Area::Eighths(n) => Some(n),
        }
    }

    /// The area as a whole number of square database units, or `None` when it is not one.
    ///
    /// `None` is the honest answer and not a failure: half a square unit is an area, and a caller
    /// whose field is a count of whole units has to decide what to do about it rather than be
    /// handed a rounded number. An octilinear area that happens to be a whole number of units -
    /// which every rectilinear one is - comes back as that number.
    pub fn units(self) -> Option<u128> {
        match self {
            Area::Units(n) => Some(n),
            Area::Eighths(n) => (n % 8 == 0).then_some(n / 8),
        }
    }

    /// Whether the area is nothing. True of either unit, since nothing is nothing in both.
    pub fn is_zero(self) -> bool {
        match self {
            Area::Units(n) | Area::Eighths(n) => n == 0,
        }
    }

    /// Two areas added, in the unit they share, or in eighths when they do not share one.
    ///
    /// Saturating, as the areas a walk adds up are disjoint and bounded by the square of the
    /// coordinate range: reaching it needs a layout that `u128` could not hold the area of
    /// anyway. A mixed pair cannot arise from a walk, which uses one engine throughout.
    fn plus(self, other: Self) -> Self {
        match (self, other) {
            (Area::Units(a), Area::Units(b)) => Area::Units(a.saturating_add(b)),
            (Area::Eighths(a), Area::Eighths(b)) => Area::Eighths(a.saturating_add(b)),
            (a, b) => Area::Eighths(
                a.eighths()
                    .unwrap_or(u128::MAX)
                    .saturating_add(b.eighths().unwrap_or(u128::MAX)),
            ),
        }
    }
}

/// Equal when they are the same area, whichever unit each is held in. Derived equality would make
/// one square unit differ from eight eighths, which is the one thing a test comparing the two
/// engines must not be told.
impl PartialEq for Area {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for Area {}

impl PartialOrd for Area {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Ordered as areas, so one engine's answer can be weighed against the other's.
///
/// Without multiplying, which matters: converting the whole-unit side to eighths first would put
/// every area past an eighth of `u128` beyond conversion, and comparing two of those would have to
/// call them equal - so `Area::Units(1 << 125)` and `Area::Units(u128::MAX)` would have compared
/// *equal* while being different areas. One square unit is eight eighths, so `a` units against `b`
/// eighths is `a` against `b / 8` with the remainder breaking the tie, and that is exact for every
/// value of either.
impl Ord for Area {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (*self, *other) {
            (Area::Units(a), Area::Units(b)) | (Area::Eighths(a), Area::Eighths(b)) => a.cmp(&b),
            (Area::Units(a), Area::Eighths(b)) => a.cmp(&(b / 8)).then(0.cmp(&(b % 8))),
            (Area::Eighths(a), Area::Units(b)) => (a / 8).cmp(&b).then((a % 8).cmp(&0)),
        }
    }
}

impl std::fmt::Display for Area {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Area::Units(n) => write!(f, "{n} square database units"),
            Area::Eighths(n) => write!(f, "{n} eighths of a square database unit"),
        }
    }
}

/// A region a difference can be held as: what a boolean operation answers, in whichever engine
/// took the operands.
///
/// Two kinds and one walk. The two engines are separate types on purpose - a region whose
/// perimeter is one number and a region whose perimeter is a pair of numbers cannot be one type
/// without breaking the first - but how an area is cut into regions, which of them can be skipped
/// and how a refusal is recorded have nothing to do with either, so that is written once over
/// this. It is implemented for [`Region`] and [`OctRegion`] and is not meant to be implemented
/// elsewhere; it is public because the types a walk hands back name it.
pub trait DiffRegion: Sized + Send {
    /// The area of nothing, in this kind's unit. The two units agree about nothing, so this only
    /// decides which unit an empty answer is reported in - and an answer that named one unit when
    /// a layer differed and the other when none did would be a worse contract than one that is
    /// always the engine's own.
    const NO_AREA: Area;

    /// What the engine for this kind answers for `op` over the two operands.
    fn boolean(a: &[Polygon], b: &[Polygon], op: BoolOp) -> Result<Self, BooleanError>;

    /// The region cut to `to`, whose coordinates are whole database units.
    fn clipped(&self, to: &Rect) -> Self;

    /// True when the region covers no area.
    fn is_empty(&self) -> bool;

    /// The area the region covers, exactly, in the unit this kind is exact in.
    fn area(&self) -> Area;

    /// A box in whole database units that the region fits in, or `None` when it covers nothing.
    ///
    /// Not always the tight box: an octilinear region's tight box can have half-unit sides, and
    /// rounding those outward keeps it a box the region fits in, which is the whole of what a box
    /// claims. Rounding inward would not, and is why the rounding is named here rather than left
    /// to a caller.
    fn bbox(&self) -> Option<Rect>;

    /// The region shrunk by `by` on every side and grown back, which is what a
    /// [sliver rule](DiffOptions::sliver) means: what is more than `2 * by` across in both axes
    /// comes back and what is not is gone.
    ///
    /// Both engines can do this. The octilinear one could not until 2026-10-28, and while it
    /// could not, a walk of that kind had to refuse a sliver rule rather than silently compare
    /// without one. Now that it can, there is nothing left to refuse, and the error that said so
    /// is gone rather than kept as a case that cannot arise.
    fn opened(&self, by: u64) -> Self;

    /// The region with `other` taken out of it.
    fn without(&self, other: &Self) -> Self;
}

impl DiffRegion for Region {
    const NO_AREA: Area = Area::Units(0);

    fn boolean(a: &[Polygon], b: &[Polygon], op: BoolOp) -> Result<Self, BooleanError> {
        boolean(a, b, op)
    }

    fn clipped(&self, to: &Rect) -> Self {
        Region::clipped(self, to)
    }

    fn is_empty(&self) -> bool {
        Region::is_empty(self)
    }

    fn area(&self) -> Area {
        Area::Units(Region::area(self))
    }

    fn bbox(&self) -> Option<Rect> {
        Region::bbox(self)
    }

    fn opened(&self, by: u64) -> Self {
        Region::opened(self, by)
    }

    fn without(&self, other: &Self) -> Self {
        Region::without(self, other)
    }
}

impl DiffRegion for OctRegion {
    const NO_AREA: Area = Area::Eighths(0);

    fn boolean(a: &[Polygon], b: &[Polygon], op: BoolOp) -> Result<Self, BooleanError> {
        boolean_oct(a, b, op)
    }

    fn clipped(&self, to: &Rect) -> Self {
        OctRegion::clipped(self, to)
    }

    fn is_empty(&self) -> bool {
        OctRegion::is_empty(self)
    }

    fn area(&self) -> Area {
        Area::Eighths(self.area_eighths())
    }

    fn bbox(&self) -> Option<Rect> {
        // Outward on every side: down for the lower corner and up for the upper one, so what comes
        // back is a box the region fits in even where its own sides are at half units.
        self.bbox_halves().map(|b| Rect {
            min: Point::new(floor_half(b.min.x), floor_half(b.min.y)),
            max: Point::new(ceil_half(b.max.x), ceil_half(b.max.y)),
        })
    }

    fn opened(&self, by: u64) -> Self {
        OctRegion::opened(self, by)
    }

    fn without(&self, other: &Self) -> Self {
        OctRegion::without(self, other)
    }
}

/// `half` halved, rounded down, which is what the lower corner of a box wants.
fn floor_half(half: i64) -> i64 {
    half.div_euclid(2)
}

/// `half` halved, rounded up, which is what the upper corner of a box wants.
fn ceil_half(half: i64) -> i64 {
    half.div_euclid(2) + i64::from(half.rem_euclid(2) != 0)
}

/// A layer of a region the boolean engine could not take, with where to look for the shape that
/// stopped it. A refusal is a result and not an error: one polygon it cannot take should not stop
/// a die from being compared on every other layer, and a caller that is told which layers were
/// left out can decide what that is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// Which file the polygon came from.
    pub side: Which,
    /// Which layer it is on.
    pub key: LayerKey,
    /// The box the offending polygon fits in, when it had one.
    pub at: Option<Rect>,
}

/// A cell whose geometry one side had to round onto the grid, so the comparison of it is not
/// exact.
///
/// A placement whose transform does not move a database unit onto a database unit - anything but a
/// right angle, a mirror and whole numbers - cannot have its geometry delivered exactly. The
/// difference over such geometry is wrong by up to a unit on each coordinate, and it is reported
/// here rather than left to look exact. Like a [`Refusal`] it is a result and not an error: every
/// other layer and every other region is still compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundedCell {
    /// Which file the cell came from.
    pub side: Which,
    /// The cell whose placement could not be put on the grid.
    pub cell: CellId,
    /// Where it sits, in output coordinates, as a hint for a reader.
    pub at: Option<Rect>,
}

#[cfg(feature = "json")]
impl Summary {
    /// The layers that could not be compared, one row each as every surface reports them: the
    /// file it is in under `side`, `layer` and `datatype`, and the box of the shape that stopped
    /// it under `at` (`null` when it had none).
    pub fn refused_rows(&self) -> Vec<serde_json::Value> {
        self.refused()
            .iter()
            .map(|r| {
                serde_json::json!({
                    "side": r.side.name(),
                    "layer": r.key.layer,
                    "datatype": r.key.datatype,
                    "at": r.at.map(box_row),
                })
            })
            .collect()
    }

    /// The cells whose geometry had to be rounded, one row each as every surface reports them:
    /// the file it is in under `side`, the cell **by name** under `cell`, read from `a` for the
    /// first file and `b` for the second, and where it sits under `at`.
    pub fn rounded_rows(&self, a: &Side, b: &Side) -> Vec<serde_json::Value> {
        self.rounded()
            .iter()
            .map(|r| {
                let index = match r.side {
                    Which::First => a.index,
                    Which::Second => b.index,
                };
                serde_json::json!({
                    "side": r.side.name(),
                    "cell": index.cell(r.cell).map(|c| c.name.to_string()).unwrap_or_default(),
                    "at": r.at.map(box_row),
                })
            })
            .collect()
    }
}

/// A box as a row gives it: `[x1, y1, x2, y2]`.
#[cfg(feature = "json")]
fn box_row(b: Rect) -> [i64; 4] {
    [b.min.x, b.min.y, b.max.x, b.max.y]
}

/// What the comparison found on one layer.
///
/// `R` is the kind of region the difference is held as, and defaults to the rectilinear
/// [`Region`]: a comparison made by [`compare_oct`] holds an [`OctRegion`] instead, and nothing
/// else about it differs.
#[derive(Clone, Debug)]
pub struct LayerDifference<R = Region> {
    /// Which layer.
    pub key: LayerKey,
    /// What the two files do not share on it.
    pub region: R,
    /// The part of `region` the first file covers and the second does not: what the second
    /// removed, read as an edit from the first to the second.
    pub first_only: R,
    /// The part of `region` the second file covers and the first does not: what it added. The
    /// two parts never overlap and together are `region`.
    pub second_only: R,
}

/// What two files do not share over a region, layer by layer.
#[derive(Clone, Debug)]
pub struct Difference<R = Region> {
    region: Rect,
    layers: Vec<LayerDifference<R>>,
    refused: Vec<Refusal>,
    rounded: Vec<RoundedCell>,
}

impl<R> Difference<R> {
    /// The region compared.
    pub fn region(&self) -> Rect {
        self.region
    }

    /// The layers that differ, in key order; a layer the two files share is not listed.
    pub fn layers(&self) -> &[LayerDifference<R>] {
        &self.layers
    }

    /// The layers that could not be compared, in key order. A difference that holds any is not a
    /// verdict on the whole of what is there.
    pub fn refused(&self) -> &[Refusal] {
        &self.refused
    }

    /// The cells whose geometry had to be rounded onto the grid, in cell order per side. A
    /// difference that holds any is not exact where those cells reach.
    pub fn rounded(&self) -> &[RoundedCell] {
        &self.rounded
    }

    /// Whether the region was compared exactly and in full: nothing refused and nothing rounded.
    pub fn is_complete(&self) -> bool {
        self.refused.is_empty() && self.rounded.is_empty()
    }

    /// Whether the two files share everything the walk looked at.
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }
}

impl<R: DiffRegion> Difference<R> {
    /// The area the difference covers over every layer, exactly, in the engine's own unit.
    pub fn area(&self) -> Area {
        self.layers
            .iter()
            .fold(R::NO_AREA, |sum, l| sum.plus(l.region.area()))
    }
}

#[derive(Debug)]
/// Why a comparison could not be made.
pub enum DiffError {
    /// Reading one of the two indexes failed.
    Query(IndexError),
    /// The two files measure coordinates in database units of different physical size, so the
    /// same coordinate is a different distance in each. Refused rather than answered: the
    /// coordinates would compare equal and a gate would pass two layouts that differ.
    UnitMismatch {
        /// The first file's metres per database unit.
        first: f64,
        /// The second file's.
        second: f64,
    },
    /// The options name a list of layers to compare and the list is empty. Refused rather than
    /// answered: a comparison of no layers finds no difference, and a gate would pass two layouts
    /// that differ. "No layers" is also what a caller most easily writes when it means "every
    /// layer", which is [`LayerFilter::All`]. A picture of a window that shows no layers is not
    /// a verdict, so [`crate::findings::window_pieces`] draws nothing instead.
    NoLayers,
    /// A query answered with a summary instead of shapes. It cannot arise from the queries this
    /// module builds, and exists so that a later change to the query cannot make a comparison
    /// quietly compare less than the whole of what is there.
    Summarised,
}

impl DiffError {
    /// The machine code of this failure.
    pub fn code(&self) -> crate::error::ErrorCode {
        use crate::error::ErrorCode;
        match self {
            DiffError::Query(e) => e.code(),
            DiffError::UnitMismatch { .. } => ErrorCode::UnitMismatch,
            DiffError::NoLayers => ErrorCode::InvalidArgument,
            DiffError::Summarised => ErrorCode::AnswerSummarised,
        }
    }

    /// The limit this failure hit, when it is one.
    pub fn limit(&self) -> Option<crate::error::Limit> {
        match self {
            DiffError::Query(e) => e.limit(),
            DiffError::UnitMismatch { .. } | DiffError::NoLayers | DiffError::Summarised => None,
        }
    }
}

impl From<IndexError> for DiffError {
    fn from(e: IndexError) -> Self {
        DiffError::Query(e)
    }
}

impl std::fmt::Display for DiffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiffError::Query(e) => write!(f, "{e}"),
            DiffError::UnitMismatch { first, second } => write!(
                f,
                "the database unit of the first file is {first} m and of the second {second} m, \
                 so the two cannot be compared"
            ),
            DiffError::NoLayers => write!(
                f,
                "the list of layers to compare is empty, so nothing would be compared; leave it \
                 out to compare every layer"
            ),
            DiffError::Summarised => {
                write!(f, "the query answered with a summary instead of shapes")
            }
        }
    }
}

impl std::error::Error for DiffError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DiffError::Query(e) => Some(e),
            _ => None,
        }
    }
}

/// How an area is cut up to be compared, and which layers are read.
///
/// Not `Copy`: it carries a layer filter, which is a list.
#[derive(Clone, Debug)]
pub struct DiffOptions {
    /// Which layers to compare, or every one either file holds. An empty list is refused by the
    /// walks ([`DiffError::NoLayers`]).
    ///
    /// A comparison of metals alone is a different question from a comparison of the whole file,
    /// and the one a reviewer usually has: implants and fill change for reasons nobody is
    /// reviewing. Filtering is not a trim of the answer - the layers left out are never read - so
    /// it is what makes a comparison of one layer cost one layer.
    ///
    /// It does not interact with [`skip_identical`](Self::skip_identical): a fingerprint covers
    /// every layer, so a pair that fingerprints alike has no difference on any layer and
    /// therefore none on these.
    pub layers: LayerFilter,
    /// The side of the square regions the area is walked in, in database units, or 0 to have one
    /// chosen from the area. One region's geometry is held in memory at once, so this is what
    /// bounds a comparison of a whole die; how the area is cut does not change the answer, only
    /// the memory and the number of queries.
    ///
    /// A length cannot be right for every layout - a fixture is a thousand units across and a die
    /// is a billion - so 0 divides the area into [`REGIONS_PER_AXIS`] each way and the count stays
    /// bounded whatever the area. That trades the other way: a region of a dense die holds more
    /// geometry the bigger the die is. Sizing it from the memory budget and the shape count the
    /// index already holds is the better answer and is not done; until it is, a caller that knows
    /// its layout sets the side itself.
    pub region_side: u64,
    /// Drop a difference that vanishes when shrunk by this many database units on every side: a
    /// strip up to `2 * sliver` across is noise from a grid, however long it is and however much
    /// area it holds. 0 reports everything.
    ///
    /// The rule is not region-local - whether a piece is thin depends on what lies beside it,
    /// which may be in the next region - so it is applied by [`walk`], which compares a window
    /// wider than the region and cuts the answer back to the region afterwards. [`compare`] alone
    /// cannot apply it, and does not.
    ///
    /// Both engines take it. On octilinear geometry it keeps its meaning - what is more than
    /// `2 * sliver` across in both axes survives - which is not the same as "comes back
    /// unchanged": a rectangle does, because shrinking and growing a box are inverse, and a
    /// diamond does not, because its tips are genuinely thinner than the rule and the rule is
    /// there to remove what is.
    pub sliver: u64,
    /// Answer at once, without comparing anything, when the two cells
    /// [fingerprint](crate::fingerprint) alike: equal fingerprints mean the same content to the
    /// bottom of the hierarchy, so every region of any area is empty. This is the run a gate
    /// meets most, the one where nothing changed, and it turns a read of both layouts into a read
    /// of two numbers.
    ///
    /// It cannot change the difference, only the work: a fingerprint is equal only for content
    /// that is the same, and unequal means no more than "not shown to be the same", so the skip
    /// either fires on a pair that has no difference or does not fire at all. Turning it off is
    /// how that is checked, and costs a full comparison of a pair already known to agree. Like
    /// [`skip_shared_hierarchy`](Self::skip_shared_hierarchy) it can leave an answer complete
    /// that the comparison would have had to refuse.
    ///
    /// On by default. It is not free when it does not fire: fingerprinting reads each cell's
    /// stored content once, which a flat layout pays for twice over with nothing gained.
    pub skip_identical: bool,
    /// Read both hierarchies first and compare only the regions where they do not already agree.
    ///
    /// [`skip_identical`](Self::skip_identical) is all or nothing: two files that agree entirely
    /// are not compared, and two revisions that differ in one cell are compared in full. This is
    /// the same idea applied region by region - [`crate::prune::suspects`] cancels off every
    /// placement whose child has the same fingerprint in the same place, and what is left is the
    /// only geometry the two files do not share - so the work a comparison does follows what
    /// changed rather than how big the die is.
    ///
    /// Like the skip above it cannot change the difference, only the work it takes to find it:
    /// outside the boxes it keeps, both sides are a union of the same pieces in the same places.
    /// Turning it off is how that is checked.
    ///
    /// It does change [`Summary::refused`] and so [`Summary::is_complete`], and a caller that
    /// turns an incomplete answer into an exit code will see that code move. A shape the boolean
    /// engine cannot take makes its layer refused for the whole walk, but a region the two files
    /// share is never compared, so a forty-five degree layer that did not change costs nothing
    /// and the answer stays complete. The two runs do not disagree: the fingerprint answers what
    /// the geometry could not.
    ///
    /// On by default, and it pays for a read of both hierarchies when it does not fire.
    pub skip_shared_hierarchy: bool,
    /// The layer map the first file is read through: what it covers on a layer is what the map
    /// sends there ([`LayerRules`]). A layout written through a map is compared with its original
    /// through the same map, and layer A of one file with layer B of the other.
    /// [`layers`](Self::layers) names layers as they are after the map.
    ///
    /// A map that changes anything turns both skips above off for the walk: a fingerprint is
    /// taken of the file's own layers, so two cells that agree only through the map fingerprint
    /// apart, and two that agree as stored need not agree through it.
    pub first_layers: LayerRules,
}

impl Default for DiffOptions {
    fn default() -> Self {
        DiffOptions {
            layers: LayerFilter::All,
            region_side: 0,
            sliver: 0,
            skip_identical: true,
            skip_shared_hierarchy: true,
            first_layers: LayerRules::default(),
        }
    }
}

/// Regions along the longer side of an area when [`DiffOptions::region_side`] is 0, so at most
/// its square in all.
pub const REGIONS_PER_AXIS: u64 = 64;

/// Regions to each worker in a batch of a walk that compares several at once: enough that a dense
/// region does not leave the others idle until the batch is handed over.
const REGIONS_PER_WORKER: usize = 4;

/// The smallest region a chosen side comes to. Cutting is for bounding the memory one comparison
/// takes, and under this there is nothing to bound: a region of a few database units costs two
/// queries to answer nothing, so a small area is walked in one piece.
pub const SMALLEST_CHOSEN_SIDE: u64 = 1 << 12;

/// The region side to walk `over` with when none was given: its longer side cut into
/// [`REGIONS_PER_AXIS`], and never 0. Rounded up, so the count per axis is at most
/// `REGIONS_PER_AXIS` rather than one over it.
pub(crate) fn chosen_side(over: Rect) -> u64 {
    over.width()
        .max(over.height())
        .div_ceil(REGIONS_PER_AXIS)
        .max(SMALLEST_CHOSEN_SIDE)
}

/// What a walk found on one layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerSummary {
    /// Which layer.
    pub key: LayerKey,
    /// The area the difference covers on this layer, exactly, in the engine's own unit.
    pub area: Area,
    /// The box every difference on this layer fits in.
    pub bbox: Option<Rect>,
}

/// What a walk found over the area it covered.
///
/// It holds only what does not depend on how the area was cut into regions: the area each layer
/// differs by and the box that difference fits in. A count of separate places that differ is not
/// here on purpose - a shape cut by a region boundary arrives as two pieces, so any such count
/// would be an artefact of `region_side` rather than a fact about the layouts. A caller that wants
/// the geometry takes it from the callback, region by region, and never holds the die at once.
#[derive(Clone, Debug)]
pub struct Summary {
    over: Rect,
    region_side: u64,
    regions_compared: u64,
    regions_skipped: u64,
    stopped: bool,
    skipped_identical: bool,
    area: Area,
    layers: Vec<LayerSummary>,
    refused: Vec<Refusal>,
    rounded: Vec<RoundedCell>,
}

impl Summary {
    /// The area walked.
    pub fn over(&self) -> Rect {
        self.over
    }

    /// The region side the walk used, which is the one it chose when none was given.
    pub fn region_side(&self) -> u64 {
        self.region_side
    }

    /// Whether the two cells fingerprinted alike and so were not compared at all. The summary is
    /// then empty and complete, which is the verdict the comparison would have reached.
    pub fn skipped_identical(&self) -> bool {
        self.skipped_identical
    }

    /// Regions compared, those with no difference included.
    pub fn regions_compared(&self) -> u64 {
        self.regions_compared
    }

    /// Regions the two hierarchies were shown to share, so nothing in them was read. 0 when
    /// [`DiffOptions::skip_shared_hierarchy`] is off, and 0 when it is on and found nothing to
    /// skip; the two together are the regions the area came to.
    pub fn regions_skipped(&self) -> u64 {
        self.regions_skipped
    }

    /// Whether the caller stopped the walk before the area was covered. A summary of a stopped
    /// walk is of what was reached, not of the layouts.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// The layers that differ, in key order.
    pub fn layers(&self) -> &[LayerSummary] {
        &self.layers
    }

    /// The layers that could not be compared, one entry per side and layer however many regions
    /// met them, in key order.
    pub fn refused(&self) -> &[Refusal] {
        &self.refused
    }

    /// The cells whose geometry had to be rounded onto the grid, one entry per side and cell
    /// however many regions met them.
    pub fn rounded(&self) -> &[RoundedCell] {
        &self.rounded
    }

    /// Whether every layer of every region was compared, exactly. A summary that is not complete
    /// is not a verdict on the whole of what is there, however empty it is.
    pub fn is_complete(&self) -> bool {
        self.refused.is_empty() && self.rounded.is_empty()
    }

    /// Whether the two files share everything the walk looked at.
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// The area the difference covers over every layer, exactly, in the engine's own unit.
    ///
    /// Held rather than added up on demand, so that the unit of an empty answer is the engine's
    /// own and not whichever one an empty sum would have had to pick.
    pub fn area(&self) -> Area {
        self.area
    }
}

/// Compares `a` and `b` over `over`, region by region, and hands each region that differs to
/// `each`. Returns what the whole walk found.
///
/// `each` is called only for a region with a difference, and `Control::Stop` from it ends the walk
/// with what has been found so far, marked [`Summary::stopped`].
pub fn walk(
    a: &Side,
    b: &Side,
    over: Rect,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference) -> Control,
) -> Result<Summary, DiffError> {
    names_a_layer(&options.layers)?;
    walk_in(
        a,
        b,
        over,
        options,
        &Meter::new(Bounds::NONE),
        Pace::ONE,
        each,
    )
}

/// What may end a walk before its area is covered, for a caller that must not wait on it or hold
/// more than it can: a viewer comparing the window on screen.
#[derive(Clone, Copy, Debug)]
pub struct Bounds<'a> {
    /// Ends the walk, between regions and inside a region's queries, once cancelled. The walk then
    /// fails with [`IndexError::Cancelled`], since what it found is of part of the area.
    pub cancel: Option<&'a CancelFlag>,
    /// The most bytes of geometry the walk may read from the two files over the whole area. A walk
    /// that would read more fails with [`IndexError::BudgetExceeded`] as soon as it has, so a
    /// caller learns the area is too much to compare within what it can hold rather than holding
    /// it. A region read and then compared as its quarters is not counted, since its quarters
    /// are. `None` is no bound.
    pub bytes: Option<u64>,
}

impl Bounds<'_> {
    /// No bound: the walk covers its area.
    pub const NONE: Bounds<'static> = Bounds {
        cancel: None,
        bytes: None,
    };
}

/// The bytes a polygon of `points` points is counted as when a walk is bounded: its points and
/// the vector that holds them.
const POLYGON_OVERHEAD: u64 = 24;

/// What a bounded walk has read so far, against its bounds, by every region compared at once.
pub(crate) struct Meter<'a> {
    bounds: Bounds<'a>,
    read: AtomicU64,
}

impl<'a> Meter<'a> {
    pub(crate) fn new(bounds: Bounds<'a>) -> Meter<'a> {
        Meter {
            bounds,
            read: AtomicU64::new(0),
        }
    }

    fn cancelled(&self) -> bool {
        self.bounds.cancel.is_some_and(CancelFlag::is_cancelled)
    }

    /// Whether the regions compared so far and `more` bytes of the one in hand are within the
    /// bound. Only a compared region is counted, so the verdict is the same in whatever order the
    /// regions are compared: every region counted is one the whole walk reads.
    fn holds(&self, more: u64) -> bool {
        self.bounds
            .bytes
            .is_none_or(|limit| self.read.load(Ordering::Relaxed).saturating_add(more) <= limit)
    }

    /// Counts `bytes` of a region compared; whether the walk is still within its bound.
    fn take(&self, bytes: u64) -> bool {
        self.read.fetch_add(bytes, Ordering::Relaxed);
        self.holds(0)
    }
}

/// The bytes a polygon of `points` points is counted as.
fn polygon_bytes(points: usize) -> u64 {
    (points as u64)
        .saturating_mul(16)
        .saturating_add(POLYGON_OVERHEAD)
}

/// As [`walk`], ended early by `bounds`: by a cancel, or by reading more geometry than the bound
/// allows. Either is an error and not a summary, because a difference of part of the area drawn
/// as if it were the whole is the one answer a reviewer cannot tell from the truth.
pub fn walk_bounded(
    a: &Side,
    b: &Side,
    over: Rect,
    options: &DiffOptions,
    bounds: Bounds,
    each: &mut dyn FnMut(&Difference) -> Control,
) -> Result<Summary, DiffError> {
    names_a_layer(&options.layers)?;
    walk_in(a, b, over, options, &Meter::new(bounds), Pace::ONE, each)
}

/// As [`walk`], by the octilinear engine: a layer whose geometry runs at forty-five degrees is
/// compared instead of refused, and the areas come back in eighths of a square database unit.
///
/// Takes a [`sliver`](DiffOptions::sliver) rule like the rectilinear walk, since 2026-10-28. What
/// it means is not quite the same, and the difference is in the geometry rather than the rule: a
/// rectangle wider than the rule comes back exactly as it was, because shrinking and growing a box
/// are inverse, while a **diamond loses its tips** - they really are narrower than the rule.
pub fn walk_oct(
    a: &Side,
    b: &Side,
    over: Rect,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference<OctRegion>) -> Control,
) -> Result<Summary, DiffError> {
    names_a_layer(&options.layers)?;
    walk_in(
        a,
        b,
        over,
        options,
        &Meter::new(Bounds::NONE),
        Pace::ONE,
        each,
    )
}

/// A region of a walk in its queue: waiting to be compared, with how many times it was quartered
/// to get it, or compared and waiting for those before it to be handed over.
enum Queued<R: DiffRegion> {
    Waiting(Rect, u32),
    Compared(Difference<R>),
}

/// How many times a region of a walk is quartered before one still too dense is compared whole:
/// a region is cut to at most a 4,096th of its area. Geometry that crosses every quarter, as a
/// polygon larger than the region does, is read again by each, so past a few cuts quartering
/// costs reads and saves no work.
const MAX_CUTS: u32 = 6;

/// The four quarters of `region`, lower row first and left to right in each, as the grid is walked.
fn quarters(region: Rect) -> [Rect; 4] {
    let (x, y) = (
        region.min.x + (region.width() / 2) as i64,
        region.min.y + (region.height() / 2) as i64,
    );
    let (min, max) = (region.min, region.max);
    [
        Rect {
            min,
            max: Point::new(x, y),
        },
        Rect {
            min: Point::new(x, min.y),
            max: Point::new(max.x, y),
        },
        Rect {
            min: Point::new(min.x, y),
            max: Point::new(x, max.y),
        },
        Rect {
            min: Point::new(x, y),
            max,
        },
    ]
}

/// How a walk takes its regions: how many it compares at once, and the most points of the two
/// files a region is compared with before it is compared as its quarters instead.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    pub(crate) workers: usize,
    pub(crate) most_points: Option<u64>,
}

impl Pace {
    /// One region at a time, each compared whole.
    pub(crate) const ONE: Pace = Pace {
        workers: 1,
        most_points: None,
    };
}

/// The walk every other walk is: `over` cut into regions of `options.region_side` and taken at
/// `pace`.
pub(crate) fn walk_in<R: DiffRegion>(
    a: &Side,
    b: &Side,
    over: Rect,
    options: &DiffOptions,
    meter: &Meter,
    pace: Pace,
    each: &mut dyn FnMut(&Difference<R>) -> Control,
) -> Result<Summary, DiffError> {
    same_unit(a, b)?;
    // Chosen before the shortcut below, not after, so that `Summary::region_side` is true of every
    // summary rather than of the ones that walked: an identical pair reported `region_side: 0`,
    // which is the one number the field documents itself as never being.
    let side = if options.region_side == 0 {
        chosen_side(over)
    } else {
        options.region_side
    };
    // Both shortcuts below are built on the same fingerprints, and taking them reads every cell's
    // stored content, so they are taken once here and lent to each.
    let mapped = !options.first_layers.is_identity();
    let prints = if !mapped && (options.skip_identical || options.skip_shared_hierarchy) {
        both_fingerprints(a.index, b.index)?
    } else {
        None
    };
    if !mapped && options.skip_identical && identical(a, b, prints.as_ref()) {
        return Ok(Summary {
            over,
            region_side: side,
            regions_compared: 0,
            regions_skipped: 0,
            stopped: false,
            skipped_identical: true,
            area: R::NO_AREA,
            layers: vec![],
            refused: vec![],
            rounded: vec![],
        });
    }
    // Opening reaches `2 * sliver` from a point, so the window a region is compared over is that
    // much wider on every side; one more unit keeps the window's own edge out of the reckoning.
    let margin = options
        .sliver
        .saturating_mul(2)
        .saturating_add(1)
        .min(i64::MAX as u64);
    let mut found: BTreeMap<LayerKey, LayerSummary> = BTreeMap::new();
    let mut refused: BTreeMap<(Which, LayerKey), Refusal> = BTreeMap::new();
    let mut rounded: BTreeMap<(Which, CellId), RoundedCell> = BTreeMap::new();
    // Where the two hierarchies do not already agree. `None` when the option is off or when
    // nothing could be shown to agree, which is the walk as it was before this existed.
    let shared = match (options.skip_shared_hierarchy, &prints) {
        (true, Some((first, second))) => {
            with_fingerprints(a, b, over, &Budget::default(), first, second)?
                .boxes()
                .map(<[Rect]>::to_vec)
        }
        // Without fingerprints nothing can be shown to be shared, which is the walk as it was
        // before this existed.
        (true, None) | (false, _) => None,
    };
    let mut regions_compared = 0;
    let mut regions_skipped = 0;
    let mut stopped = false;
    let mut grid = steps(over.min.y, over.max.y, side).flat_map(|y| {
        steps(over.min.x, over.max.x, side).map(move |x| Rect {
            min: Point::new(x, y),
            max: Point::new(upper(x, side, over.max.x), upper(y, side, over.max.y)),
        })
    });
    // The region and not the window, although the answer for a region is taken from the window:
    // the sliver rule only ever takes area away, because an opening is contained in what it
    // opens, so a region whose geometry the two sides share reports nothing whatever lies beside
    // it. Testing the window instead would be sound and would skip fewer regions for no gain.
    let skipped = |region: &Rect| {
        shared
            .as_ref()
            .is_some_and(|boxes| !boxes.iter().any(|box_| box_.intersects(region)))
    };
    let one = |(region, cuts): (Rect, u32)| -> Result<Option<Difference<R>>, DiffError> {
        if meter.cancelled() {
            return Err(DiffError::Query(IndexError::Cancelled));
        }
        let most = pace
            .most_points
            .filter(|_| cuts < MAX_CUTS && region.width() > 1 && region.height() > 1);
        if options.sliver == 0 {
            compare_in(
                a,
                b,
                region,
                &options.layers,
                &options.first_layers,
                meter,
                most,
            )
        } else {
            let window = widened(region, margin);
            Ok(compare_in(
                a,
                b,
                window,
                &options.layers,
                &options.first_layers,
                meter,
                most,
            )?
            .map(|d| sieved(d, options.sliver, region)))
        }
    };
    // Regions are compared a batch at a time, a few to each worker so that one dense region does
    // not leave the rest idle. A region too dense to compare at once is replaced in the queue by
    // its quarters, and the queue is handed over from the front as far as it is compared, so the
    // order of the answer is that of the grid with each region's quarters in its place, however
    // many compare it.
    let pool = (pace.workers > 1)
        .then(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(pace.workers)
                .build()
                .ok()
        })
        .flatten();
    let batch = pool
        .as_ref()
        .map_or(1, |_| pace.workers * REGIONS_PER_WORKER);
    let mut queue: Vec<Queued<R>> = Vec::new();
    'walk: loop {
        let mut waiting = queue
            .iter()
            .filter(|q| matches!(q, Queued::Waiting(..)))
            .count();
        while waiting < batch {
            let Some(region) = grid.next() else { break };
            if skipped(&region) {
                regions_skipped += 1;
                continue;
            }
            queue.push(Queued::Waiting(region, 0));
            waiting += 1;
        }
        if queue.is_empty() {
            break;
        }
        let picked: Vec<(usize, (Rect, u32))> = queue
            .iter()
            .enumerate()
            .filter_map(|(i, q)| match *q {
                Queued::Waiting(region, cuts) => Some((i, (region, cuts))),
                Queued::Compared(_) => None,
            })
            .take(batch)
            .collect();
        let work: Vec<(Rect, u32)> = picked.iter().map(|&(_, w)| w).collect();
        let answers: Vec<Result<Option<Difference<R>>, DiffError>> = match &pool {
            Some(pool) => pool.install(|| work.into_par_iter().map(&one).collect()),
            None => work.into_iter().map(&one).collect(),
        };
        // From the back, so the places of the ones before are not moved by the quarters.
        for ((at, (region, cuts)), answer) in picked.into_iter().zip(answers).rev() {
            match answer? {
                Some(difference) => queue[at] = Queued::Compared(difference),
                None => {
                    queue.splice(
                        at..=at,
                        quarters(region).map(|q| Queued::Waiting(q, cuts + 1)),
                    );
                }
            }
        }
        let ready = queue
            .iter()
            .take_while(|q| matches!(q, Queued::Compared(_)))
            .count();
        for queued in queue.drain(..ready) {
            let Queued::Compared(difference) = queued else {
                continue;
            };
            regions_compared += 1;
            for r in difference.refused() {
                refused.entry((r.side, r.key)).or_insert(*r);
            }
            for r in difference.rounded() {
                rounded.entry((r.side, r.cell)).or_insert(*r);
            }
            if difference.is_empty() {
                continue;
            }
            for layer in difference.layers() {
                let into = found.entry(layer.key).or_insert(LayerSummary {
                    key: layer.key,
                    area: R::NO_AREA,
                    bbox: None,
                });
                into.area = into.area.plus(layer.region.area());
                into.bbox = match (into.bbox, layer.region.bbox()) {
                    (Some(held), Some(new)) => Some(held.union(&new)),
                    (held, new) => held.or(new),
                };
            }
            if each(&difference) == Control::Stop {
                stopped = true;
                break 'walk;
            }
        }
    }
    let layers: Vec<LayerSummary> = found.into_values().collect();
    Ok(Summary {
        over,
        region_side: side,
        regions_compared,
        regions_skipped,
        stopped,
        skipped_identical: false,
        area: layers.iter().fold(R::NO_AREA, |sum, l| sum.plus(l.area)),
        layers,
        refused: refused.into_values().collect(),
        rounded: rounded.into_values().collect(),
    })
}

/// As [`walk`], over the union of the two cells' boxes, so a difference anywhere in either file is
/// found without the caller having to say where to look.
pub fn walk_all(
    a: &Side,
    b: &Side,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference) -> Control,
) -> Result<Summary, DiffError> {
    walk_all_in(a, b, options, each)
}

/// As [`walk_all`], by the octilinear engine. [`walk_oct`] says what differs.
pub fn walk_all_oct(
    a: &Side,
    b: &Side,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference<OctRegion>) -> Control,
) -> Result<Summary, DiffError> {
    walk_all_in(a, b, options, each)
}

fn walk_all_in<R: DiffRegion>(
    a: &Side,
    b: &Side,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference<R>) -> Control,
) -> Result<Summary, DiffError> {
    names_a_layer(&options.layers)?;
    same_unit(a, b)?;
    let boxes = (a.index.cell(a.top)?.bbox, b.index.cell(b.top)?.bbox);
    let over = match boxes {
        (Some(x), Some(y)) => x.union(&y),
        (Some(x), None) | (None, Some(x)) => x,
        // Neither cell holds anything, so there is nothing to walk and nothing to differ.
        (None, None) => {
            let nowhere = Rect {
                min: Point::new(0, 0),
                max: Point::new(0, 0),
            };
            return Ok(Summary {
                over: nowhere,
                region_side: if options.region_side == 0 {
                    chosen_side(nowhere)
                } else {
                    options.region_side
                },
                regions_compared: 0,
                regions_skipped: 0,
                stopped: false,
                skipped_identical: false,
                area: R::NO_AREA,
                layers: vec![],
                refused: vec![],
                rounded: vec![],
            });
        }
    };
    walk_in(
        a,
        b,
        over,
        options,
        &Meter::new(Bounds::NONE),
        Pace::ONE,
        each,
    )
}

/// `region` with `by` added on every side.
fn widened(region: Rect, by: u64) -> Rect {
    let by = i64::try_from(by).unwrap_or(i64::MAX);
    Rect {
        min: Point::new(
            region.min.x.saturating_sub(by),
            region.min.y.saturating_sub(by),
        ),
        max: Point::new(
            region.max.x.saturating_add(by),
            region.max.y.saturating_add(by),
        ),
    }
}

/// Drops from each layer what vanishes when the difference is shrunk by `by`, then cuts what is
/// left back to `to`. The difference comes in over a window wider than `to`, which is what makes
/// the first step right: a piece of a wide difference that a region boundary left thin is still
/// part of a wide difference in the window, so it survives.
fn sieved<R: DiffRegion>(difference: Difference<R>, by: u64, to: Rect) -> Difference<R> {
    let refused = difference.refused;
    // Not sieved: a rounded cell is a fact about what was read, not a shape that can be thin.
    let rounded = difference.rounded;
    let layers = difference
        .layers
        .into_iter()
        .filter_map(|layer| {
            // Opened whole and only then split, so a wide piece that is half one side and half
            // the other is kept: each half alone could be thinner than the rule.
            let region = layer.region.opened(by).clipped(&to);
            (!region.is_empty()).then(|| LayerDifference {
                key: layer.key,
                first_only: region.without(&layer.second_only),
                second_only: region.without(&layer.first_only),
                region,
            })
        })
        .collect();
    Difference {
        region: to,
        layers,
        refused,
        rounded,
    }
}

/// The lower edge of each region covering `from..to`, in steps of `side`. Empty when `to` is not
/// above `from`.
pub(crate) fn steps(from: i64, to: i64, side: u64) -> impl Iterator<Item = i64> {
    let step = i64::try_from(side).unwrap_or(i64::MAX);
    std::iter::successors((from < to).then_some(from), move |&at| {
        let next = at.saturating_add(step);
        (next < to).then_some(next)
    })
}

/// Where a region starting at `at` ends: a step on, or the far edge of the area.
pub(crate) fn upper(at: i64, side: u64, limit: i64) -> i64 {
    let step = i64::try_from(side).unwrap_or(i64::MAX);
    at.saturating_add(step).min(limit)
}

/// Whether the two cells hold the same content to the bottom of the hierarchy, by fingerprint.
///
/// False whenever it cannot be shown, which includes `prints` being `None` for a hierarchy that
/// reaches itself: there is then no fingerprint, and the answer is to compare rather than to fail.
/// An index that opened cannot hold one - the build refuses it - so that arm is unreachable and is
/// here to keep a future change from turning an unopenable file into a wrong verdict.
fn identical(a: &Side, b: &Side, prints: Option<&BothFingerprints>) -> bool {
    let Some((first, second)) = prints else {
        return false;
    };
    match (first.get(&a.top), second.get(&b.top)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Refuses an empty list of layers; see [`DiffError::NoLayers`].
fn names_a_layer(layers: &LayerFilter) -> Result<(), DiffError> {
    match layers {
        LayerFilter::Only(keys) if keys.is_empty() => Err(DiffError::NoLayers),
        _ => Ok(()),
    }
}

/// Refuses two sides whose database units are of different physical size.
fn same_unit(a: &Side, b: &Side) -> Result<(), DiffError> {
    let (first, second) = (
        a.index.header().meters_per_dbu,
        b.index.header().meters_per_dbu,
    );
    if same_scale(first, second) {
        Ok(())
    } else {
        Err(DiffError::UnitMismatch { first, second })
    }
}

/// The difference between `a` and `b` over `region`, layer by layer.
///
/// `layers` names which layers to compare. [`LayerFilter::Only`] leaves the rest unread rather
/// than reading them and discarding the answer, so a comparison of one layer costs one layer.
///
/// # Examples
///
/// ```no_run
/// use std::path::Path;
///
/// use rectilis_geom::{Point, Rect};
/// use rectilis_index::build::IndexOptions;
/// use rectilis_index::diff::{Side, compare};
/// use rectilis_index::open_or_build;
/// use rectilis_index::query::LayerFilter;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let options = IndexOptions::default();
/// let (before, _) = open_or_build(Path::new("before.oas"), None, &options, &mut |_| {})?;
/// let (after, _) = open_or_build(Path::new("after.oas"), None, &options, &mut |_| {})?;
///
/// let difference = compare(
///     &Side { index: &before, top: before.top_cells()[0] },
///     &Side { index: &after, top: after.top_cells()[0] },
///     Rect { min: Point::new(0, 0), max: Point::new(1_000_000, 1_000_000) },
///     &LayerFilter::All,
/// )?;
///
/// if difference.is_empty() {
///     println!("the two agree over that region");
/// }
/// for layer in difference.layers() {
///     let key = layer.key;
///     println!("{}/{}: {} units squared", key.layer, key.datatype, layer.region.area());
/// }
/// # Ok(())
/// # }
/// ```
pub fn compare(
    a: &Side,
    b: &Side,
    region: Rect,
    layers: &LayerFilter,
) -> Result<Difference, DiffError> {
    whole(compare_in(
        a,
        b,
        region,
        layers,
        &LayerRules::default(),
        &Meter::new(Bounds::NONE),
        None,
    ))
}

/// As [`compare`], by the octilinear engine: a layer whose geometry runs at forty-five degrees is
/// compared instead of refused, and the area comes back in eighths of a square database unit.
///
/// The two are separate entry points and not one with a flag, because what they hand back are
/// different types: an octilinear region's area is in eighths and its outline is in half units,
/// and a caller has to know which it is holding. On rectilinear input the two agree, which is what
/// the tests hold them to.
pub fn compare_oct(
    a: &Side,
    b: &Side,
    region: Rect,
    layers: &LayerFilter,
) -> Result<Difference<OctRegion>, DiffError> {
    whole(compare_in(
        a,
        b,
        region,
        layers,
        &LayerRules::default(),
        &Meter::new(Bounds::NONE),
        None,
    ))
}

/// A comparison asked for with no limit on its points, which therefore always has an answer.
fn whole<R: DiffRegion>(
    compared: Result<Option<Difference<R>>, DiffError>,
) -> Result<Difference<R>, DiffError> {
    compared?.ok_or(DiffError::Query(IndexError::BudgetExceeded {
        what: "the points of a region compared whole",
    }))
}

/// The difference over `region`, or `None` when the two files hold more than `most` points in it
/// between them: what was read of it is let go and not counted by `meter`.
#[allow(clippy::too_many_arguments)]
fn compare_in<R: DiffRegion>(
    a: &Side,
    b: &Side,
    region: Rect,
    layers: &LayerFilter,
    first_layers: &LayerRules,
    meter: &Meter,
    most: Option<u64>,
) -> Result<Option<Difference<R>>, DiffError> {
    names_a_layer(layers)?;
    same_unit(a, b)?;
    let mut read = Read::default();
    let Some((first, mut rounded)) = (if first_layers.is_identity() {
        polygons(a, Which::First, region, layers, meter, most, &mut read)?
    } else {
        // Read the layers the map fills the ones asked for from, then send each where it goes.
        let read_from = match layers {
            LayerFilter::All => LayerFilter::All,
            LayerFilter::Only(keys) => {
                let mut from: Vec<LayerKey> = keys
                    .iter()
                    .flat_map(|k| first_layers.sources_of(*k))
                    .collect();
                from.sort_unstable();
                from.dedup();
                LayerFilter::Only(from)
            }
        };
        let nothing = matches!(&read_from, LayerFilter::Only(keys) if keys.is_empty());
        if nothing {
            Some((BTreeMap::new(), Vec::new()))
        } else {
            polygons(a, Which::First, region, &read_from, meter, most, &mut read)?
        }
        .map(|(stored, rounded)| {
            let mut mapped: ByLayer = BTreeMap::new();
            for (key, polygons) in stored {
                first_layers.each(key, |to| {
                    let wanted = match layers {
                        LayerFilter::All => true,
                        LayerFilter::Only(keys) => keys.contains(&to),
                    };
                    if wanted {
                        mapped
                            .entry(to)
                            .or_default()
                            .extend(polygons.iter().cloned());
                    }
                });
            }
            (mapped, rounded)
        })
    }) else {
        return Ok(None);
    };
    let Some((second, second_rounded)) =
        polygons(b, Which::Second, region, layers, meter, most, &mut read)?
    else {
        return Ok(None);
    };
    if !meter.take(read.bytes) {
        return Err(DiffError::Query(IndexError::BudgetExceeded {
            what: "the geometry of the area compared",
        }));
    }
    rounded.extend(second_rounded);
    let keys: BTreeSet<LayerKey> = first.keys().chain(second.keys()).copied().collect();
    let mut layers = Vec::new();
    let mut refused = Vec::new();
    for key in keys {
        let empty: &[Polygon] = &[];
        let ga = first.get(&key).map_or(empty, Vec::as_slice);
        let gb = second.get(&key).map_or(empty, Vec::as_slice);
        let split = R::boolean(ga, gb, BoolOp::Xor)
            .and_then(|whole| Ok((whole, R::boolean(ga, gb, BoolOp::Not)?)));
        match split {
            Ok((whole, removed)) => {
                let difference = whole.clipped(&region);
                if !difference.is_empty() {
                    let first_only = removed.clipped(&region);
                    layers.push(LayerDifference {
                        key,
                        second_only: difference.without(&first_only),
                        first_only,
                        region: difference,
                    });
                }
            }
            Err(e) => refused.push(refusal(e, key, ga, gb)),
        }
    }
    Ok(Some(Difference {
        region,
        layers,
        refused,
        rounded,
    }))
}

/// Whether two database units are the same physical size. The two files are read by different
/// paths - a GDSII header and an OASIS unit are not the same arithmetic - so the same unit can
/// arrive with its last bits apart; anything a comparison would actually be wrong about differs by
/// a factor, not by an ulp.
fn same_scale(x: f64, y: f64) -> bool {
    let largest = x.abs().max(y.abs());
    (x - y).abs() <= largest * 1e-9
}

/// Names the polygon the boolean engine refused, so a reader can find it in the file.
fn refusal(e: BooleanError, key: LayerKey, ga: &[Polygon], gb: &[Polygon]) -> Refusal {
    // Every variant names an operand and a polygon, and a reader wants the same thing of any of
    // them: where to look. What the engine could not take is the engine's business.
    let (BooleanError::NotManhattan { operand, polygon }
    | BooleanError::NotOctilinear { operand, polygon }
    | BooleanError::CoordinateOutOfRange { operand, polygon }) = e;
    let (side, from) = if operand == 0 {
        (Which::First, ga)
    } else {
        (Which::Second, gb)
    };
    Refusal {
        side,
        key,
        at: from.get(polygon).and_then(Polygon::bbox),
    }
}

/// Every polygon of `side` that meets `region`, by layer. The query is exact: no feature size, no
/// level of detail, the whole depth and no texts.
type ByLayer = BTreeMap<LayerKey, Vec<Polygon>>;

/// What the queries of one region have read, of both files.
#[derive(Default)]
struct Read {
    points: u64,
    polygons: u64,
    bytes: u64,
}

/// Every polygon of `side` that meets `region`, by layer, or `None` once `read` passes `most`
/// points in more than one polygon: quarters each read a lone polygon whole again, so cutting it
/// saves nothing.
fn polygons(
    side: &Side,
    which: Which,
    region: Rect,
    layers: &LayerFilter,
    meter: &Meter,
    most: Option<u64>,
    read: &mut Read,
) -> Result<Option<(ByLayer, Vec<RoundedCell>)>, DiffError> {
    let query = Query {
        region: Some(region),
        form: ResultForm::Flat,
        texts: false,
        layers: layers.clone(),
        ..Query::flat(side.top)
    };
    let mut out: ByLayer = BTreeMap::new();
    let mut rounded = Vec::new();
    let mut summarised = false;
    let mut over_bound = false;
    let mut dense = false;
    let ctx = QueryContext {
        cache: None,
        cancel: meter.bounds.cancel,
        hidden: None,
        context: None,
    };
    let stats = side.index.query_with(
        &query,
        &QueryOptions::default(),
        ctx,
        &mut |e: QueryEvent| {
            match e {
                QueryEvent::Shapes(ShapeBatch {
                    key,
                    starts,
                    points,
                }) => {
                    let into = out.entry(key).or_default();
                    for w in starts.windows(2) {
                        let count = (w[1] - w[0]) as usize;
                        read.points += count as u64;
                        read.bytes += polygon_bytes(count);
                        read.polygons += 1;
                        if most.is_some_and(|most| read.points > most) && read.polygons > 1 {
                            dense = true;
                            return Control::Stop;
                        }
                        if !meter.holds(read.bytes) {
                            over_bound = true;
                            return Control::Stop;
                        }
                        into.push(Polygon {
                            points: points[w[0] as usize..w[1] as usize].to_vec(),
                        });
                    }
                }
                QueryEvent::Texts(_) | QueryEvent::Instances(_) => {}
                QueryEvent::Rounded(cells) => {
                    rounded.extend(cells.into_iter().map(|r| RoundedCell {
                        side: which,
                        cell: r.cell,
                        at: r.at,
                    }))
                }
                QueryEvent::CellBoxes(_)
                | QueryEvent::Densities(_)
                | QueryEvent::Coverage(_)
                | QueryEvent::Repeated(_) => summarised = true,
            }
            Control::Continue
        },
    )?;
    if over_bound {
        return Err(DiffError::Query(IndexError::BudgetExceeded {
            what: "the geometry of the area compared",
        }));
    }
    if dense {
        return Ok(None);
    }
    if stats.cancelled {
        return Err(DiffError::Query(IndexError::Cancelled));
    }
    if summarised {
        return Err(DiffError::Summarised);
    }
    Ok(Some((out, rounded)))
}
