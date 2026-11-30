// SPDX-License-Identifier: MIT OR Apache-2.0
//! Go to: a place typed as text - a point, a box, a cell by name or a text label - and the places
//! under a top it names, with the window each is shown in. The viewer's Go to field and
//! `rectilis view --at` read the same text through [`Target::parse`] and answer it through
//! [`locate`], so a person and an agent typing the same thing see the same place.
//!
//! **What is typed.** `x,y` is a point and `x1,y1,x2,y2` a box. A coordinate is a whole number of
//! database units (`1200`, or `1200dbu`) or a length in nanometres or micrometres (`350nm`,
//! `12.5um`), read through [`crate::units`] as the command line's rules are. Anything else is a
//! name: a cell's exact name, and a text label's exact string or, ending in `*`, its prefix
//! (`VDD*`). Parsing never fails; a length that cannot be read against the file is refused when
//! it is answered.
//!
//! **What is found.** A point or a box is itself. A name is every placement of the cell of that
//! name under the top, in walk order ([`PlacementSearch`]), and every text label whose string
//! matches, in the order a query delivers them: both, because a name that is a cell and a label
//! is two places and a guess between them would be wrong half the time. Each kind lists at most
//! [`LocateLimits::matches`] and says when it stopped short ([`Located::truncated`]). The labels
//! come from a flat query of the whole depth with texts, asked only for the layers that hold
//! texts, so a part with no labels is skipped without being decoded; it is held to the options
//! it is given and the instances of the placement search to [`FindLimits`].
//!
//! **Where it is shown.** [`Found::window`]: a box as it is; a placement framed among its
//! neighbours as a finding is ([`framing`]); a point or a label in a square of
//! [`point_span`], ten micrometres on a side, which is a few standard cells across.
use rectilis_geom::{Point, Rect, Transform};

use crate::error::{ErrorCode, IndexError};
use crate::model::{CancelFlag, CellId, Control, LayerKey};
use crate::placements::{FindEnd, FindError, FindLimits, PlacementSearch};
use crate::query::{LayerFilter, Query, QueryContext, QueryEvent, QueryOptions, ResultForm};
use crate::reader::Index;
use crate::units::{FEMTOMETRES_PER_NM, FEMTOMETRES_PER_UM, femtometres_per_dbu, scaled};

/// How many of each kind a go-to lists by default: placements and labels.
pub const MATCH_LIMIT: usize = 100;

/// How many times a place's box the window it is framed in spans, each way.
pub const FRAME_CONTEXT: u64 = 3;

/// The side of the square a point or a label is shown in, in femtometres: ten micrometres.
pub const POINT_SPAN_FM: u128 = 10 * FEMTOMETRES_PER_UM;

/// One coordinate as it was typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coord {
    /// Database units.
    Dbu(i64),
    /// A physical length in femtometres, turned into database units once the file says how
    /// large one is.
    Femtometres(i128),
}

impl Coord {
    /// The coordinate in database units of a file whose unit is `meters_per_dbu`, to the nearest
    /// one: a place to look at needs no more, unlike a rule.
    pub fn in_dbu(self, meters_per_dbu: f64) -> Result<i64, LocateError> {
        let fm = match self {
            Coord::Dbu(n) => return Ok(n),
            Coord::Femtometres(fm) => fm,
        };
        let per = femtometres_per_dbu(meters_per_dbu).ok_or_else(|| {
            LocateError::Unit(format!(
                "a coordinate in nanometres or micrometres cannot be read against this file, \
                 whose database unit of {meters_per_dbu} metres is not a whole number of \
                 femtometres; give it in database units"
            ))
        })?;
        let per = i128::try_from(per).unwrap_or(i128::MAX);
        // To the nearest unit, halves away from zero.
        let n = (fm.abs() + per / 2) / per * fm.signum();
        i64::try_from(n).map_err(|_| {
            LocateError::Unit("the coordinate is outside what the engine holds".to_string())
        })
    }
}

/// A place as it was typed: see the module notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `x,y`.
    Point([Coord; 2]),
    /// `x1,y1,x2,y2`, corners in any order.
    Box([Coord; 4]),
    /// A cell's name or a text label's string; `*` at the end matches labels by prefix.
    Name(String),
}

impl Target {
    /// What `text` names. Never fails: what is not a point or a box is a name, trimmed.
    pub fn parse(text: &str) -> Target {
        let text = text.trim();
        let parts: Option<Vec<Coord>> = text.split(',').map(coord).collect();
        match parts.as_deref() {
            Some(&[x, y]) => Target::Point([x, y]),
            Some(&[x0, y0, x1, y1]) => Target::Box([x0, y0, x1, y1]),
            _ => Target::Name(text.to_string()),
        }
    }
}

impl Target {
    /// The point or the box typed, in database units of a file whose unit is `meters_per_dbu`;
    /// `None` for a name, which only [`locate`] can answer. Needs no index, so a preview can go to
    /// a point.
    pub fn place(&self, meters_per_dbu: f64) -> Result<Option<Found>, LocateError> {
        let m = meters_per_dbu;
        Ok(Some(match self {
            Target::Point([x, y]) => Found::Point(Point::new(x.in_dbu(m)?, y.in_dbu(m)?)),
            Target::Box([x0, y0, x1, y1]) => Found::Box(Rect::from_points(
                Point::new(x0.in_dbu(m)?, y0.in_dbu(m)?),
                Point::new(x1.in_dbu(m)?, y1.in_dbu(m)?),
            )),
            Target::Name(_) => return Ok(None),
        }))
    }
}

/// One coordinate: a signed whole number of database units, bare or with `dbu`, or a signed
/// decimal with `nm` or `um` (`µm` too).
fn coord(s: &str) -> Option<Coord> {
    let s = s.trim();
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let sign = |v: i128| if negative { -v } else { v };
    for (suffix, per) in [
        ("nm", FEMTOMETRES_PER_NM),
        ("um", FEMTOMETRES_PER_UM),
        ("\u{b5}m", FEMTOMETRES_PER_UM),
        ("\u{3bc}m", FEMTOMETRES_PER_UM),
    ] {
        if let Some(number) = digits.strip_suffix(suffix) {
            let fm = i128::try_from(scaled(number.trim_end(), per)?).ok()?;
            return Some(Coord::Femtometres(sign(fm)));
        }
    }
    let number = digits.strip_suffix("dbu").unwrap_or(digits).trim_end();
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = i64::try_from(sign(number.parse::<i128>().ok()?)).ok()?;
    Some(Coord::Dbu(n))
}

/// Why a go-to could not be answered.
#[derive(Debug, thiserror::Error)]
pub enum LocateError {
    /// The placement search failed.
    #[error("{0}")]
    Find(#[from] FindError),
    /// The query for the labels failed.
    #[error("the label search failed: {0}")]
    Query(IndexError),
    /// A coordinate could not be read against the file.
    #[error("{0}")]
    Unit(String),
    /// The cancel flag ended it.
    #[error("go to was cancelled")]
    Cancelled,
    /// The queries could not be sized for the top within the memory budget ([`go_to`]).
    #[error("{0}")]
    Sizing(IndexError),
}

impl LocateError {
    /// The machine code of this failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            LocateError::Find(e) => e.code(),
            LocateError::Query(e) => e.code(),
            LocateError::Unit(_) => ErrorCode::InvalidArgument,
            LocateError::Cancelled => ErrorCode::Cancelled,
            LocateError::Sizing(e) => e.code(),
        }
    }

    /// The limit that was passed, when the failure is one, with its numbers.
    pub fn limit(&self) -> Option<crate::error::Limit> {
        match self {
            LocateError::Query(e) | LocateError::Sizing(e) => e.limit(),
            LocateError::Find(e) => e.limit(),
            LocateError::Unit(_) | LocateError::Cancelled => None,
        }
    }
}

/// One place a target names, in the top's coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// The point typed.
    Point(Point),
    /// The box typed.
    Box(Rect),
    /// A placement of the cell named.
    Placement {
        /// The cell placed.
        cell: CellId,
        /// Its name.
        name: String,
        /// From the cell's coordinates to the top's.
        transform: Transform,
        /// The cell's box there.
        bbox: Rect,
    },
    /// A text label whose string matched.
    Text {
        /// Its layer and texttype.
        key: LayerKey,
        /// The text itself.
        string: String,
        /// Where it sits.
        at: Point,
    },
}

impl Found {
    /// The place itself: the box typed or placed, or a point as a box with no area.
    pub fn bbox(&self) -> Rect {
        match self {
            Found::Point(p) | Found::Text { at: p, .. } => Rect { min: *p, max: *p },
            Found::Box(b) | Found::Placement { bbox: b, .. } => *b,
        }
    }

    /// The window it is shown in, within a top whose box is `layout`: a box typed as it is (one
    /// with no area as a point is), a placement framed among its neighbours ([`framing`]), and a
    /// point or a label in a square `point_span` on a side, no wider or higher than the layout.
    pub fn window(&self, layout: Option<Rect>, point_span: u64) -> Rect {
        match self {
            Found::Box(b) if b.width() > 0 && b.height() > 0 => *b,
            other => place_window(other.bbox(), layout, point_span),
        }
    }
}

/// The window a place found by some other means is shown in - a finding, a placement, a label, a
/// shape picked - as a go-to shows one: a place with area framed among its neighbours
/// ([`framing`]), and one with none, a point or a line, in a square `point_span` on a side
/// ([`point_span`]), within a top whose box is `layout`. Every library surface frames a place
/// through this, so a script and the viewer show the same place alike.
pub fn place_window(place: Rect, layout: Option<Rect>, point_span: u64) -> Rect {
    let floor = if place.width() > 0 && place.height() > 0 {
        0
    } else {
        point_span
    };
    framing(place, layout, floor)
}

/// What it is and where, as a list of places shows it: `cell LEAF at (0, 0) to (100, 50)`,
/// `text "VDD" on 5/0 at (100, 100)`.
impl std::fmt::Display for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let corners =
            |b: &Rect| format!("({}, {}) to ({}, {})", b.min.x, b.min.y, b.max.x, b.max.y);
        match self {
            Found::Point(p) => write!(f, "point ({}, {})", p.x, p.y),
            Found::Box(b) => write!(f, "box {}", corners(b)),
            Found::Placement { name, bbox, .. } => write!(f, "cell {name} at {}", corners(bbox)),
            Found::Text { key, string, at } => write!(
                f,
                "text {string:?} on {}/{} at ({}, {})",
                key.layer, key.datatype, at.x, at.y
            ),
        }
    }
}

/// What a target named under a top.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Located {
    /// The places, placements before labels.
    pub found: Vec<Found>,
    /// Some kind had more than [`LocateLimits::matches`], or the placement search reached its
    /// limit of instances, so there may be places not listed.
    pub truncated: bool,
}

impl Located {
    /// The place to go to without asking: the only one found by a search that was not cut short.
    /// One place found by a search that stopped early may be one of several, which is not a guess
    /// to make for the caller.
    pub fn only(&self) -> Option<&Found> {
        match self.found.as_slice() {
            [one] if !self.truncated => Some(one),
            _ => None,
        }
    }
}

/// What a go-to is held to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocateLimits {
    /// The most placements listed, and the most labels.
    pub matches: usize,
    /// What the placement search may hold and visit; its page is set from `matches`.
    pub find: FindLimits,
}

/// The places `target` names under `top`. The label query runs with `opts` and `ctx`; a cancel
/// in `ctx` ends the placement search too, and the cells it hides are hidden from both: neither a
/// placement in one or of one nor a label in one is found. A name nobody has is `Ok` with nothing
/// found.
pub fn locate(
    index: &Index,
    top: CellId,
    target: &Target,
    limits: &LocateLimits,
    opts: &QueryOptions,
    ctx: QueryContext<'_>,
) -> Result<Located, LocateError> {
    match target {
        Target::Name(name) => by_name(index, top, name, limits, opts, ctx),
        _ => Ok(Located {
            found: target
                .place(index.header().meters_per_dbu)?
                .into_iter()
                .collect(),
            truncated: false,
        }),
    }
}

/// The places `typed` names under `top`, asked as `rectilis view --at` and the libraries ask:
/// queries sized for the top within `memory_budget` ([`QueryOptions::sized`]), at most
/// [`MATCH_LIMIT`] of each kind, and the placement search held to a sixteenth of the budget.
pub fn go_to(
    index: &Index,
    top: CellId,
    typed: &str,
    memory_budget: u64,
) -> Result<Located, LocateError> {
    let sizing = QueryOptions::sized(index, top, memory_budget).map_err(LocateError::Sizing)?;
    let limits = LocateLimits {
        matches: MATCH_LIMIT,
        find: FindLimits::new(memory_budget / 16),
    };
    locate(
        index,
        top,
        &Target::parse(typed),
        &limits,
        &sizing.options,
        QueryContext::default(),
    )
}

fn by_name(
    index: &Index,
    top: CellId,
    name: &str,
    limits: &LocateLimits,
    opts: &QueryOptions,
    ctx: QueryContext<'_>,
) -> Result<Located, LocateError> {
    let mut out = Located::default();
    if name.is_empty() {
        return Ok(out);
    }
    let fresh = CancelFlag::new();
    let cancel = ctx.cancel.unwrap_or(&fresh);
    if let Some(cell) = index.cell_by_name(name) {
        let found = &mut out.found;
        out.truncated |= placements(index, top, cell, name, limits, ctx, cancel, found)?;
    }
    out.truncated |= labels(index, top, name, limits.matches, opts, ctx, &mut out.found)?;
    Ok(out)
}

/// The placements of `cell` under `top` that have a box, at most `limits.matches` of them;
/// whether there were more, or may be. None inside a cell `ctx` hides.
#[allow(clippy::too_many_arguments)]
fn placements(
    index: &Index,
    top: CellId,
    cell: CellId,
    name: &str,
    limits: &LocateLimits,
    ctx: QueryContext<'_>,
    cancel: &CancelFlag,
    found: &mut Vec<Found>,
) -> Result<bool, LocateError> {
    let find = FindLimits {
        page: limits.matches.saturating_add(1),
        ..limits.find
    };
    let mut search = PlacementSearch::new(index, top, cell, find, cancel)?;
    if let Some(hidden) = ctx.hidden {
        search = search.leaving_out(hidden);
    }
    let mut listed = 0usize;
    loop {
        let page = search.next_page(index, cancel)?;
        for p in page.found {
            let Some(bbox) = p.bbox else { continue };
            if listed == limits.matches {
                return Ok(true);
            }
            listed += 1;
            found.push(Found::Placement {
                cell,
                name: name.to_string(),
                transform: p.transform,
                bbox,
            });
        }
        match page.end {
            FindEnd::Page => {}
            FindEnd::Done => return Ok(false),
            FindEnd::InstanceLimit => return Ok(true),
            FindEnd::Cancelled => return Err(LocateError::Cancelled),
        }
    }
}

/// The labels under `top` whose string is `name`, or starts with it less a final `*`, at most
/// `limit` of them; whether there were more.
fn labels(
    index: &Index,
    top: CellId,
    name: &str,
    limit: usize,
    opts: &QueryOptions,
    ctx: QueryContext<'_>,
    found: &mut Vec<Found>,
) -> Result<bool, LocateError> {
    let matches = |s: &str| match name.strip_suffix('*') {
        Some(prefix) => s.starts_with(prefix),
        None => s == name,
    };
    let keys = text_keys(index).map_err(LocateError::Query)?;
    if keys.is_empty() {
        return Ok(false);
    }
    let q = Query {
        top,
        transform: Transform::IDENTITY,
        region: None,
        layers: LayerFilter::Only(keys),
        depth: u32::MAX,
        min_feature: 0,
        form: ResultForm::Flat,
        texts: true,
    };
    let mut listed = 0usize;
    let mut more = false;
    let stats = index
        .query_with(&q, opts, ctx, &mut |e: QueryEvent| {
            if let QueryEvent::Texts(hits) = e {
                for h in hits.into_iter().filter(|h| matches(&h.string)) {
                    if listed == limit {
                        more = true;
                        return Control::Stop;
                    }
                    listed += 1;
                    found.push(Found::Text {
                        key: h.key,
                        string: h.string,
                        at: h.at,
                    });
                }
            }
            Control::Continue
        })
        .map_err(LocateError::Query)?;
    if stats.cancelled {
        return Err(LocateError::Cancelled);
    }
    Ok(more)
}

/// Every layer and texttype any cell holds texts on.
fn text_keys(index: &Index) -> Result<Vec<LayerKey>, IndexError> {
    let mut keys = Vec::new();
    for cell in index.cells() {
        for c in index.layer_counts(cell)? {
            if c.text && !keys.contains(&c.key) {
                keys.push(c.key);
            }
        }
    }
    keys.sort_unstable();
    Ok(keys)
}

/// The side of the square a point or a label is shown in, in database units of a file whose unit
/// is `meters_per_dbu`: [`POINT_SPAN_FM`], and ten thousand units when the unit is not a whole
/// number of femtometres.
pub fn point_span(meters_per_dbu: f64) -> u64 {
    femtometres_per_dbu(meters_per_dbu).map_or(10_000, |per| {
        u64::try_from(POINT_SPAN_FM / per)
            .unwrap_or(u64::MAX)
            .max(1)
    })
}

/// The window a place whose box is `place` is framed in: centred on it and [`FRAME_CONTEXT`]
/// times as wide and as high, so the box takes a third of the view on the side that fills first
/// and the shapes round it are in sight, and never less than `floor` each way. Each way it spans
/// no more than `layout` (the top cell's box) does, since past the layout there is nothing to
/// see, but never less than the place itself. The viewer frames a finding the same way, with no
/// floor, so going to a place and going to a finding look alike.
pub fn framing(place: Rect, layout: Option<Rect>, floor: u64) -> Rect {
    let span = |own: u64, room: Option<u64>| {
        let wide = (u128::from(own) * u128::from(FRAME_CONTEXT)).max(u128::from(floor));
        room.map_or(wide, |r| wide.min(u128::from(r.max(own))))
    };
    let around = |lo: i64, hi: i64, span: u128| {
        // Twice the middle less the span, halved, is the low edge; both fit an i128.
        let low = (i128::from(lo) + i128::from(hi) - span as i128).div_euclid(2);
        let edge = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        (edge(low), edge(low + span as i128))
    };
    let (x0, x1) = around(
        place.min.x,
        place.max.x,
        span(place.width(), layout.map(|l| l.width())),
    );
    let (y0, y1) = around(
        place.min.y,
        place.max.y,
        span(place.height(), layout.map(|l| l.height())),
    );
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: i64, y0: i64, x1: i64, y1: i64) -> Rect {
        Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
    }

    #[test]
    fn what_is_typed_is_a_point_a_box_or_a_name() {
        use Coord::{Dbu, Femtometres as Fm};
        assert_eq!(
            Target::parse("100,-200"),
            Target::Point([Dbu(100), Dbu(-200)])
        );
        assert_eq!(
            Target::parse(" 12.5um , 3um "),
            Target::Point([Fm(12_500_000_000), Fm(3_000_000_000)])
        );
        assert_eq!(
            Target::parse("0,0,350nm,-1.5µm"),
            Target::Box([Dbu(0), Dbu(0), Fm(350_000_000), Fm(-1_500_000_000)])
        );
        assert_eq!(Target::parse("7dbu,+8"), Target::Point([Dbu(7), Dbu(8)]));
        for name in ["VDD", "VDD*", "1,2,3", "a,b", "1.5,2", "", "12", "x1,y1"] {
            assert_eq!(
                Target::parse(name),
                Target::Name(name.to_string()),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_length_is_read_to_the_nearest_unit() {
        let nm = 1e-9;
        assert_eq!(
            Coord::Femtometres(12_500_000_000).in_dbu(nm).unwrap(),
            12_500
        );
        assert_eq!(Coord::Femtometres(-1_500_000).in_dbu(nm).unwrap(), -2);
        assert_eq!(Coord::Femtometres(1_400_000).in_dbu(nm).unwrap(), 1);
        assert_eq!(Coord::Dbu(-3).in_dbu(f64::NAN).unwrap(), -3);
        let odd = Coord::Femtometres(1).in_dbu(1.234_567_890_123e-9);
        assert_eq!(odd.unwrap_err().code(), ErrorCode::InvalidArgument);
    }

    #[test]
    fn a_place_is_framed_at_a_third_of_the_view_within_the_layout() {
        let layout = Some(rect(0, 0, 10_000, 10_000));
        // Small: three times its box each way, about the same middle.
        assert_eq!(
            framing(rect(1000, 2000, 1320, 2140), layout, 0),
            rect(680, 1860, 1640, 2280)
        );
        // Wider than a third of the layout: as wide as the layout, still centred on the place.
        assert_eq!(
            framing(rect(0, 0, 6000, 100), layout, 0),
            rect(-2000, -100, 8000, 200)
        );
        // Larger than the layout: the place itself, all of it.
        let big = rect(-5000, -5000, 15_000, 15_000);
        assert_eq!(framing(big, layout, 0), big);
        // With no layout to bound it, three times.
        assert_eq!(framing(rect(0, 0, 10, 10), None, 0), rect(-10, -10, 20, 20));
        // At the end of the coordinate range the window stops there rather than wrapping.
        let edge = rect(i64::MAX - 10, i64::MIN, i64::MAX, i64::MIN + 10);
        assert_eq!(
            framing(edge, None, 0),
            rect(i64::MAX - 20, i64::MIN, i64::MAX, i64::MIN + 20)
        );
        // A point is shown in a square of the floor, and the layout still bounds it.
        assert_eq!(
            framing(rect(500, 500, 500, 500), layout, 100),
            rect(450, 450, 550, 550)
        );
        assert_eq!(
            framing(rect(500, 500, 500, 500), Some(rect(0, 0, 40, 10_000)), 100),
            rect(480, 450, 520, 550)
        );
    }

    #[test]
    fn a_point_is_shown_ten_micrometres_across() {
        assert_eq!(point_span(1e-9), 10_000);
        assert_eq!(point_span(1e-6), 10);
        assert_eq!(point_span(1e-3), 1);
        assert_eq!(point_span(f64::NAN), 10_000);
    }
}
