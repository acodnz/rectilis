// SPDX-License-Identifier: MIT OR Apache-2.0
//! The command line: the whole clap tree, and the parsers for layer lists and boxes.
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use rectilis_geom::{Point, Rect};
use rectilis_index::Index;
use rectilis_index::model::LayerKey;
use rectilis_index::units::{femtometres_per_dbu, scaled};
use rectilis_index::view::{Depth, Show};

#[derive(Parser, Debug)]
#[command(
    name = "rectilis",
    version,
    about = "Index and query GDSII and OASIS layouts"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

/// Options every subcommand accepts, before or after its name.
#[derive(Args, Clone, Debug)]
pub struct Global {
    /// Print one JSON object on stdout instead of text.
    #[arg(long, global = true)]
    pub json: bool,
    /// Use this index file instead of the default location.
    #[arg(long = "index", global = true, value_name = "PATH")]
    pub index: Option<PathBuf>,
    /// Keep the index of every layout the command reads in DIR, named from the layout's path, and
    /// write nothing beside a layout (default: `$RECTILIS_INDEX_DIR`, else beside the layout).
    #[arg(
        long = "index-dir",
        global = true,
        value_name = "DIR",
        conflicts_with = "index"
    )]
    pub index_dir: Option<PathBuf>,
    /// Print no progress or warnings on stderr.
    #[arg(long, global = true)]
    pub quiet: bool,
    /// Let a layout output (`--out` of clip, filter, rewrite and diff, and `--out-inner`) replace a
    /// layout already at its path, which it is otherwise refused.
    #[arg(long, global = true)]
    pub overwrite: bool,
    /// Worker threads (default: one per core).
    #[arg(long, global = true, value_name = "N")]
    pub threads: Option<usize>,
    /// Memory the index build, clip, filter, rewrite and render keep within, in bytes (default: 2 GiB).
    #[arg(long, global = true, value_name = "BYTES")]
    pub memory_budget: Option<u64>,
    /// Names for layers, one `NAME LAYER/DATATYPE` per line, `#` starting a comment. Needed for
    /// GDSII, which holds no layer names; an OASIS file's own LAYERNAME records are read without
    /// it, and a name in this file wins over one in the layout.
    #[arg(long = "layer-map", global = true, value_name = "PATH")]
    pub layer_map: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Build the index for a layout, or confirm that it is fresh.
    Index(IndexArgs),
    /// Describe a layout file and its index without building one.
    Info(InfoArgs),
    /// Cell, instance and per-layer statistics.
    Stats(StatsArgs),
    /// Write the part of a layout inside a box.
    Clip(ClipArgs),
    /// Write a layout restricted to some layers.
    Filter(FilterArgs),
    /// Rewrite a layout in another form (strict OASIS).
    Rewrite(RewriteArgs),
    /// Run a recipe: read layouts, merge, flatten, rename, map layers, transform, prune or clip
    /// them, and write one layout.
    Apply(ApplyArgs),
    /// Draw a layout, or a part of it, as a PNG.
    Render(RenderArgs),
    /// Write a view document: a place in a layout that the viewer and `render --view` reopen.
    View(ViewArgs),
    /// The width or the gap at a point, with the two edges facing across it.
    Measure(MeasureArgs),
    /// What two layouts do not share, by layer, with the area it covers.
    Diff(DiffArgs),
    /// Check a layout against geometric rules and report what breaks them.
    Check(CheckArgs),
    /// What two runs of the checks do not share: what an edit fixed, and what it broke.
    Compare(CompareArgs),
    /// Run every call a session recorded again and say whether the same bytes came out.
    Replay(ReplayArgs),
    /// Read another tool's check results as findings, or write findings for another tool.
    Results(ResultsArgs),
}

#[derive(Args, Debug)]
pub struct ResultsArgs {
    #[command(subcommand)]
    pub action: ResultsAction,
}

#[derive(Subcommand, Debug)]
pub enum ResultsAction {
    /// Read a report database (the open XML results format) as a findings file, with the review
    /// a reader made of it beside it.
    Import(ResultsImportArgs),
    /// Write a findings file, and the review beside it, as a report database.
    Export(ResultsExportArgs),
}

#[derive(Args, Debug)]
#[command(
    after_help = "Each item becomes one finding: the last name of its category path is the rule, the names above it the finding's category, and its geometry the piece. An item in the top cell is a finding with no cell. An item the database tags waived or important, or marks visited, is written to the review file beside the findings (run.jsonl is reviewed in run.review.jsonl), whose waived lines `check --waivers` reads as they stand. The report gives each category's count, so it can be held against the database's own."
)]
pub struct ResultsImportArgs {
    /// The report database to read.
    pub file: PathBuf,
    /// Where to write the findings, as JSON Lines.
    #[arg(long, value_name = "PATH")]
    pub out: PathBuf,
    /// How large one database unit of the layout is, `1nm` or `0.001um`: the database is in
    /// micrometres and a finding in database units, and a coordinate off that grid is refused.
    #[arg(long, value_name = "LENGTH", value_parser = parse_unit_size)]
    pub dbu: f64,
}

#[derive(Args, Debug)]
#[command(
    after_help = "The review beside the findings (run.jsonl is reviewed in run.review.jsonl) is written onto the items when it is there: a flag as the item's tag and visited mark, a note as its comment. Who decided and when has no place in the format and is left out."
)]
pub struct ResultsExportArgs {
    /// The findings to write, as `check --findings` or `results import` wrote them.
    pub findings: PathBuf,
    /// Where to write the report database.
    #[arg(long, value_name = "PATH")]
    pub out: PathBuf,
    /// How large one database unit of the layout is, `1nm` or `0.001um`.
    #[arg(long, value_name = "LENGTH", value_parser = parse_unit_size)]
    pub dbu: f64,
    /// The top cell the findings were made over, which a finding with no cell is written in.
    #[arg(long, value_name = "CELL")]
    pub top: String,
    /// The database's description of the run (default: the findings file's name).
    #[arg(long, value_name = "TEXT")]
    pub description: Option<String>,
}

/// One database unit's size, `1nm` or `0.001um`, as micrometres.
pub fn parse_unit_size(s: &str) -> Result<f64, String> {
    let t = s.trim();
    let (digits, per_um) = if let Some(d) = t.strip_suffix("nm") {
        (d, 1e-3)
    } else if let Some(d) = t.strip_suffix("um") {
        (d, 1.0)
    } else {
        return Err(format!(
            "invalid database unit {s:?}: write it as a length, such as 1nm or 0.001um"
        ));
    };
    match digits.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => Ok(v * per_um),
        _ => Err(format!(
            "invalid database unit {s:?}: the length is a positive number, such as 1nm"
        )),
    }
}

#[derive(Args, Debug)]
#[command(
    after_help = "A session is recorded by setting RECTILIS_RECORD to its path: every call after that is appended to it as one line, with what it read, printed and wrote named by content. Exits 0 when every call reproduced and 4 when one did not; the report names the first such call and how it differed, and a file a call read that has changed since is reported as that, not as a difference in its output. The calls run in a fresh folder laid out as the session's folder is, so nothing recorded is written over."
)]
pub struct ReplayArgs {
    /// The session, as `RECTILIS_RECORD` wrote it.
    pub session: PathBuf,
    /// The folder to run the calls in and keep what they wrote, which must be empty or not there
    /// (default: a temporary folder, removed afterwards).
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
}

#[derive(Args, Debug)]
#[command(
    after_help = "Exits 0 when the later run introduced nothing and 4 when it did, so a gate reads the exit code. A place that was already broken and is still broken is reported as changed rather than as new: the edit did not introduce it. Two findings are the same place when they are of the same rule and their geometry overlaps, so a violation that an edit split in two, or joined into one, is still one place."
)]
pub struct CompareArgs {
    /// The findings of the earlier run, as `check --findings` wrote them.
    pub before: PathBuf,
    /// The findings of the later run.
    pub after: PathBuf,
    /// How far a violation may have moved between the runs and still count as the same place, in
    /// database units, for a layout whose cells were shifted. It decides what matches, never what
    /// counts as unchanged.
    #[arg(long, value_name = "UNITS", default_value_t = 0)]
    pub tolerance: u64,
    /// Write every place to this file as JSON Lines: one object per line with its category, rule
    /// and cell, what became of the place, and each run's count, area and box there.
    #[arg(long, value_name = "PATH")]
    pub groups: Option<PathBuf>,
    /// Print every place, rather than only what the later run introduced.
    #[arg(long)]
    pub all: bool,
}

#[derive(Args, Debug)]
#[command(
    after_help = "Exits 0 when every rule is kept over the area checked and 4 when one is broken, so a gate reads the exit code; an input that cannot be read, or that holds a shape the boolean engine refuses, exits 2. A violation is reported once however the area was cut, and carries the whole of itself even where it is longer than a region."
)]
pub struct CheckArgs {
    /// The layout to check.
    pub file: PathBuf,
    /// A spacing rule, `LAYER:LENGTH` such as `1/0:50nm`; repeat for more. `1:50nm` is the rule
    /// on every datatype of layer 1, each checked on its own. A length is written `50dbu` for
    /// database units or `50nm` or `0.05um` for a physical one; a bare number is refused.
    #[arg(long, value_name = "LAYER:LENGTH", value_parser = parse_space)]
    pub space: Vec<LayerRule<Length>>,
    /// A width rule, `LAYER:LENGTH` such as `1/0:60nm`: where the layer's shapes are narrower
    /// than that. Repeat for more, and `1:60nm` is the rule on every datatype of layer 1.
    #[arg(long, value_name = "LAYER:LENGTH", value_parser = parse_width)]
    pub width: Vec<LayerRule<Length>>,
    /// An enclosure rule, `INNER:OUTER:LENGTH` such as `1/0:2/0:30nm`: where the inner layer is
    /// not that far inside the outer one. Repeat for more; each layer needs its datatype.
    #[arg(long, value_name = "INNER:OUTER:LENGTH", value_parser = parse_enclosure)]
    pub enclosure: Vec<EnclosureRule>,
    /// An area rule, `LAYER:AREA` such as `1/0:1000dbu2`: where a merged shape on the layer holds
    /// less than that. An area is written `1000dbu2`, `1000nm2` or `0.001um2`. Repeat for more,
    /// and `1:1000dbu2` is the rule on every datatype of layer 1. Measured on the merged layer,
    /// so abutting shapes are one shape, and a hole does not count towards the area.
    #[arg(long, value_name = "LAYER:AREA", value_parser = parse_area)]
    pub area: Vec<LayerRule<Area>>,
    /// An enclosed-area rule, `LAYER:AREA` such as `1/0:4000dbu2`: where a **hole** in the merged
    /// layer holds less than that. Repeat for more, and `1:4000dbu2` is the rule on every
    /// datatype of layer 1. A hole is a void the layer encloses, so an island inside one does not
    /// count towards its area and a notch open to the outside is not a hole.
    #[arg(long = "enclosed-area", value_name = "LAYER:AREA", value_parser = parse_area)]
    pub enclosed_area: Vec<LayerRule<Area>>,
    /// A perimeter rule, `LAYER:LENGTH` such as `1/0:200dbu`: where a merged shape's boundary,
    /// holes included, is shorter than that. Repeat for more, and `1:200dbu` is the rule on every
    /// datatype of layer 1. Not the area rule in other units - a boundary goes by a shape's
    /// extent where an area goes by extent times width, so this clears a long thin sliver and
    /// reports a short stub however wide.
    #[arg(long, value_name = "LAYER:LENGTH", value_parser = parse_perimeter)]
    pub perimeter: Vec<LayerRule<Length>>,
    /// Check only inside this box, `x1,y1,x2,y2` in database units (default: the top cell's box).
    #[arg(long = "box", value_name = "X1,Y1,X2,Y2", value_parser = parse_box, allow_hyphen_values = true)]
    pub check_box: Option<Rect>,
    /// The side of the square regions the area is walked in, in database units. It sets the
    /// memory one check takes, not the answer. The default divides the area into 64 regions each
    /// way, and the report says which side that came to.
    #[arg(long, value_name = "UNITS")]
    pub region_side: Option<u64>,
    /// The cell to check (default: the only top cell).
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    /// Write every finding that stands to this file as JSON Lines: one object per line, with the
    /// rule's name and the violating piece's rings in database units.
    #[arg(long, value_name = "PATH")]
    pub findings: Option<PathBuf>,
    /// Waivers to apply, as JSON Lines: one object per line with the same `piece` a finding
    /// carries, and `rule`, `tolerance`, `decider`, `reason` and `date` beside it. A waiver that
    /// covered nothing is reported as stale.
    #[arg(long, value_name = "PATH")]
    pub waivers: Option<PathBuf>,
}

/// One rule about a single layer: which layer, the number as it was written, and the text that
/// produced it.
///
/// The number is kept as written because only the file can turn a physical length into database
/// units, and the file is not open when the command line is read. `written` is carried for the
/// report: a rule resolved against a grid is not the text a caller typed, and somebody auditing a
/// run needs both halves to tell a converted rule from a mistyped one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRule<M> {
    /// The layer, or every datatype of one layer.
    pub layers: LayerSpec,
    /// The number as written.
    pub measure: M,
    /// The whole rule as the caller typed it, such as `1/0:50nm`.
    pub written: String,
}

/// One `--enclosure` rule: which layer must be inside which, and by how much.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnclosureRule {
    pub inner: LayerSpec,
    pub outer: LayerSpec,
    /// How much to spare, as written.
    pub measure: Length,
    pub written: String,
}

/// A length a rule is written with, before the file has said how large a database unit is.
///
/// Two forms and no third, because a number whose unit is guessed from its shape is the mistake
/// this type exists to stop: a whole number meaning database units and a decimal meaning microns
/// changes unit when a value gains a decimal point on its way to the command line, and nothing
/// reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    /// Database units, as written: the file's own grid, whatever that is.
    Dbu(u64),
    /// A physical length in femtometres, to be turned into database units once the file says how
    /// large one is.
    Femtometres(u128),
}

/// An area a rule is written with. The same two forms, in square units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    /// Square database units, as written.
    Dbu(u64),
    /// A physical area in square femtometres.
    SquareFemtometres(u128),
}

/// How large one database unit of this file is, for a message a caller can work from.
fn one_unit_in_words(meters_per_dbu: f64) -> String {
    // Six decimal places of a nanometre, which is a femtometre: fine enough to name any grid in
    // use, and short enough that the double's own noise stays off the page. The header's figure
    // is derived from the source's declaration by a division, so a nanometre grid can arrive as
    // 1.0000000000000002 and a message that printed that would read like a defect.
    let nm = meters_per_dbu * 1e9;
    format!("one database unit of this file is {nm:.6} nanometres")
}

impl Length {
    /// The length in database units of a file whose unit is `meters_per_dbu`.
    ///
    /// Refused rather than rounded when it is not a whole number of them: rounding would answer a
    /// rule nobody wrote, and the report would then name a length the file cannot hold.
    pub fn in_dbu(self, meters_per_dbu: f64) -> Result<u64, String> {
        let fm = match self {
            Length::Dbu(n) => return Ok(n),
            Length::Femtometres(fm) => fm,
        };
        let per = femtometres_per_dbu(meters_per_dbu).ok_or_else(|| {
            format!(
                "a length in nanometres or microns cannot be read against this file: {}, which is \
                 not a whole number of femtometres, so write the rule in database units instead",
                one_unit_in_words(meters_per_dbu)
            )
        })?;
        if fm % per != 0 {
            return Err(format!(
                "{} and the rule is not a whole number of them, so it cannot be checked; it is \
                 refused rather than rounded, because a rounded rule is not the rule that was \
                 written",
                one_unit_in_words(meters_per_dbu)
            ));
        }
        u64::try_from(fm / per)
            .map_err(|_| "the rule is longer than this grid can hold".to_string())
    }
}

impl Area {
    /// The area in square database units of a file whose unit is `meters_per_dbu`.
    pub fn in_dbu(self, meters_per_dbu: f64) -> Result<u64, String> {
        let fm2 = match self {
            Area::Dbu(n) => return Ok(n),
            Area::SquareFemtometres(fm2) => fm2,
        };
        let per = femtometres_per_dbu(meters_per_dbu).ok_or_else(|| {
            format!(
                "an area in square nanometres or square microns cannot be read against this file: \
                 {}, which is not a whole number of femtometres, so write the rule in square \
                 database units instead",
                one_unit_in_words(meters_per_dbu)
            )
        })?;
        let per2 = per
            .checked_mul(per)
            .ok_or_else(|| "this file's database unit is too large to square".to_string())?;
        if fm2 % per2 != 0 {
            return Err(format!(
                "{} and the rule is not a whole number of square ones, so it cannot be checked; \
                 it is refused rather than rounded, because a rounded rule is not the rule that \
                 was written",
                one_unit_in_words(meters_per_dbu)
            ));
        }
        u64::try_from(fm2 / per2)
            .map_err(|_| "the rule is larger than this grid can hold".to_string())
    }
}

/// A length as written: `50dbu`, `140nm`, `0.14um`.
fn length(s: &str, number: &str, what: &str) -> Result<Length, String> {
    let number = number.trim();
    let bad = || {
        format!(
            "invalid rule {s:?}: say what {number:?} is - {number}dbu for database units, or a \
             length such as 140nm or 0.14um. A bare number is refused because a deck is written \
             in microns and this grid is not, and {what} read in the wrong one passes quietly"
        )
    };
    for (suffix, per_unit) in [("dbu", 0u128), ("nm", 1_000_000), ("um", 1_000_000_000)] {
        let Some(digits) = number.strip_suffix(suffix) else {
            continue;
        };
        if per_unit == 0 {
            let n = digits.parse::<u64>().map_err(|_| bad())?;
            return Ok(Length::Dbu(n));
        }
        return scaled(digits, per_unit)
            .map(Length::Femtometres)
            .ok_or_else(|| {
                format!(
                    "invalid rule {s:?}: {number:?} is not a length this engine can hold exactly; \
                     write it with fewer decimal places, or in database units"
                )
            });
    }
    Err(bad())
}

/// An area as written: `1000dbu2`, `1000nm2`, `0.001um2`.
fn area(s: &str, number: &str) -> Result<Area, String> {
    let number = number.trim();
    let bad = || {
        format!(
            "invalid rule {s:?}: say what {number:?} is - {number}dbu2 for square database units, \
             or an area such as 1000nm2 or 0.001um2. An area is refused in a length's unit, since \
             squaring it for the caller would answer a rule they did not write"
        )
    };
    for (suffix, per_unit) in [("dbu2", 0u128), ("nm2", 1_000_000), ("um2", 1_000_000_000)] {
        let Some(digits) = number.strip_suffix(suffix) else {
            continue;
        };
        if per_unit == 0 {
            let n = digits.parse::<u64>().map_err(|_| bad())?;
            return Ok(Area::Dbu(n));
        }
        let per2 = per_unit * per_unit;
        return scaled(digits, per2).map(Area::SquareFemtometres).ok_or_else(|| {
            format!(
                "invalid rule {s:?}: {number:?} is not an area this engine can hold exactly; write \
                 it with fewer decimal places, or in square database units"
            )
        });
    }
    Err(bad())
}

/// How far a measure looks: `2000dbu`, `500nm` or `2um`.
pub fn parse_reach(s: &str) -> Result<Length, String> {
    length(s, s, "a reach").map_err(|e| e.replacen("invalid rule", "invalid --reach", 1))
}

/// `1/0:50nm`, `1/0:50dbu` or `1:0.05um` for every datatype of layer 1.
pub fn parse_space(s: &str) -> Result<LayerRule<Length>, String> {
    one_layer(s, "a clearance")
}

/// `1/0:60nm`, or `1:60dbu` for every datatype of layer 1.
pub fn parse_width(s: &str) -> Result<LayerRule<Length>, String> {
    one_layer(s, "a width")
}

/// A perimeter rule, `LAYER:LENGTH`.
pub fn parse_perimeter(s: &str) -> Result<LayerRule<Length>, String> {
    one_layer(s, "a boundary")
}

/// An area rule, `LAYER:AREA`, such as `1/0:1000dbu2` or `1/0:0.001um2`.
pub fn parse_area(s: &str) -> Result<LayerRule<Area>, String> {
    let (layers, number) = s.rsplit_once(':').ok_or_else(|| {
        format!("invalid rule {s:?}: write it as LAYER:AREA, such as 1/0:1000dbu2")
    })?;
    let measure = area(s, number)?;
    match parse_layers(layers)?.as_slice() {
        [one] => Ok(LayerRule {
            layers: one.clone(),
            measure,
            written: s.to_string(),
        }),
        _ => Err(format!(
            "invalid rule {s:?}: one rule is about one layer, so write a rule for each"
        )),
    }
}

/// `LAYER:LENGTH` with the layer naming exactly one layer. `what` names the measure in a message,
/// because a reader who wrote a width rule should not be told about clearances.
fn one_layer(s: &str, what: &str) -> Result<LayerRule<Length>, String> {
    let (layers, number) = s
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid rule {s:?}: write it as LAYER:LENGTH, such as 1/0:50nm"))?;
    let measure = length(s, number, what)?;
    match parse_layers(layers)?.as_slice() {
        [one] => Ok(LayerRule {
            layers: one.clone(),
            measure,
            written: s.to_string(),
        }),
        _ => Err(format!(
            "invalid rule {s:?}: one rule is about one layer, so write a rule for each"
        )),
    }
}

/// `INNER:OUTER:LENGTH`.
pub fn parse_enclosure(s: &str) -> Result<EnclosureRule, String> {
    let parts: Vec<&str> = s.split(':').collect();
    let [inner, outer, number] = parts.as_slice() else {
        return Err(format!(
            "invalid rule {s:?}: write it as INNER:OUTER:LENGTH, such as 1/0:2/0:30nm"
        ));
    };
    let measure = length(s, number, "an enclosure")?;
    // A number must name its datatype, because expanding a bare layer over its datatypes would
    // multiply out into rules the caller never wrote and could not tell apart in the report. A
    // name is allowed through and held to the same thing once the file is open, where the names
    // are known: a name standing for more than one layer is refused there.
    let one = |spec: &str| -> Result<LayerSpec, String> {
        match parse_layers(spec)?.as_slice() {
            [one @ (LayerSpec::Exact(_) | LayerSpec::Named(_))] => Ok(one.clone()),
            _ => Err(format!(
                "invalid rule {s:?}: {spec:?} must name one layer and its datatype, such as 1/0, \
                 or be a layer name"
            )),
        }
    };
    Ok(EnclosureRule {
        inner: one(inner)?,
        outer: one(outer)?,
        measure,
        written: s.to_string(),
    })
}

#[derive(Args, Debug)]
#[command(
    after_help = "Exits 0 when the two layouts agree over the area compared and 4 when they \
differ, so a gate reads the exit code; an input that cannot be read or holds a shape the boolean \
engine refuses exits 2. The comparison is of the layouts: the same geometry written with a \
different hierarchy is no difference."
)]
pub struct DiffArgs {
    /// The first layout.
    pub first: PathBuf,
    /// The second layout.
    pub second: PathBuf,
    /// Compare only inside this box, `x1,y1,x2,y2` in database units (default: all of both).
    #[arg(long = "box", value_name = "X1,Y1,X2,Y2", value_parser = parse_box, allow_hyphen_values = true)]
    pub diff_box: Option<Rect>,
    /// Compare only these layers, `1/0,met1` (`1` is every datatype of layer 1). The layers left
    /// out are never read, so comparing the metals costs the metals. Default: every layer either
    /// file holds.
    #[arg(long, value_name = "LAYERS", value_delimiter = ',', value_parser = parse_layer)]
    pub layers: Option<Vec<LayerSpec>>,
    /// Read the first layout through this layer map, which renumbers, drops and copies layers:
    /// a file holding the JSON a recipe's `layers` holds, or that JSON itself when it starts with
    /// `{`, such as `{"map": {"68/20": "168/20"}}`. A layout written through a map then compares
    /// empty with its original read through the same map. `--layers` names layers after the map.
    #[arg(long, value_name = "MAP")]
    pub first_map: Option<String>,
    /// The side of the square regions the area is walked in, in database units. It sets the
    /// memory one comparison takes, not the answer. The default divides the area into 64 regions
    /// each way, and the report says which side that came to.
    #[arg(long, value_name = "UNITS")]
    pub region_side: Option<u64>,
    /// Ignore a difference that vanishes when shrunk by this many database units on every side:
    /// a strip up to twice this across is grid noise, however long it is. 0 reports everything.
    #[arg(long, value_name = "UNITS")]
    pub sliver: Option<u64>,
    /// Compare with the octilinear engine, which takes edges at forty-five degrees exactly
    /// instead of refusing them. The area is then reported as `area_eighths`, in eighths of a
    /// square database unit, because such an area need not be a whole number of square units.
    #[arg(long)]
    pub octilinear: bool,
    /// The top cell, in both files (default: the one top cell of each).
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    /// Also write the difference geometry here, as OASIS or GDSII by the extension, so it can be
    /// opened beside the originals.
    #[arg(short = 'o', long = "out", value_name = "PATH")]
    pub out: Option<PathBuf>,
    /// Also write the difference's **inner** rounding here. An octilinear difference can have a
    /// corner on a half database unit, which no file can hold, so `--out` writes the outward
    /// rounding - a superset, missing nothing - and this writes the inward one, a subset. Opened
    /// together they bracket the exact difference, and where they are identical the rounding
    /// changed nothing. Needs `--out`, and needs `--octilinear`, there being nothing to bracket
    /// when the geometry is already on whole units.
    #[arg(long = "out-inner", value_name = "PATH")]
    pub out_inner: Option<PathBuf>,
    /// Also write the difference as findings here, in the JSON Lines `check --findings`
    /// writes: one line per connected piece per layer, under the rule `diff LAYER/DATATYPE`, so
    /// the viewer's findings panel, `render --annotate` and `compare` take it as they take a check.
    /// Rectilinear only.
    #[arg(long, value_name = "PATH")]
    pub findings: Option<PathBuf>,
    /// Compare the layers that can be compared and report the rest, instead of exiting 2 because
    /// the comparison is not of the whole layout. The refusals are reported either way.
    #[arg(long)]
    pub skip_unsupported: bool,
    /// Compare region by region even when the two cells fingerprint alike. The answer is the
    /// same; this is how that is checked, and it costs a full comparison of a pair already known
    /// to agree.
    #[arg(long)]
    pub no_skip_identical: bool,
    /// Compare every region, instead of reading both hierarchies first and comparing only the
    /// regions where they do not already agree. The answer is the same; this is how that is
    /// checked, and on two revisions of one layout it costs a comparison of the whole die.
    #[arg(long)]
    pub no_skip_shared: bool,
}

#[derive(Args, Debug)]
#[command(
    after_help = "A recipe is JSON: {\"inputs\": [{\"path\", \"top\", \"layers\", \"cell_prefix\"}], \"ops\": [{\"op\": \"flatten\" | \"rename_cells\" | \"map_layers\" | \"transform\" | \"prune\" | \"clip\", ...}], \"output\": {\"path\", \"format\", \"dbu\", \"overwrite\"}}. docs/recipe.md describes every field. Paths are taken from the recipe's folder. Two inputs that define one name with the same content give one cell; with different content the later one is renamed, and the report lists both kinds."
)]
pub struct ApplyArgs {
    /// The recipe file.
    pub recipe: PathBuf,
}

#[derive(Args, Debug)]
pub struct IndexArgs {
    pub file: PathBuf,
    /// Build even if the index is fresh.
    #[arg(long)]
    pub force: bool,
    /// Tile every cell, however few shapes it has.
    #[arg(long)]
    pub tile_all: bool,
}

#[derive(Args, Debug)]
pub struct InfoArgs {
    pub file: PathBuf,
}

#[derive(Args, Debug)]
#[command(
    after_help = "The report is written as it is computed. A failure part-way exits \
non-zero and may leave partial output on stdout."
)]
pub struct StatsArgs {
    pub file: PathBuf,
    /// Report only this top cell.
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
}

#[derive(Args, Debug)]
pub struct ClipArgs {
    pub file: PathBuf,
    /// The clip box `x1,y1,x2,y2` in database units.
    #[arg(long = "box", value_name = "X1,Y1,X2,Y2", value_parser = parse_box, allow_hyphen_values = true)]
    pub clip_box: Rect,
    /// Layers to keep, `1/0,2/0` (`1` is every datatype of layer 1).
    #[arg(long, value_name = "LAYERS", value_delimiter = ',', value_parser = parse_layer)]
    pub layers: Option<Vec<LayerSpec>>,
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    #[arg(short = 'o', long = "out", value_name = "PATH")]
    pub out: PathBuf,
}

#[derive(Args, Debug)]
pub struct FilterArgs {
    pub file: PathBuf,
    /// Layers to keep, `1/0,2/0` (`1` is every datatype of layer 1).
    #[arg(long, value_name = "LAYERS", value_delimiter = ',', value_parser = parse_layer)]
    pub layers: Option<Vec<LayerSpec>>,
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    #[arg(short = 'o', long = "out", value_name = "PATH")]
    pub out: PathBuf,
}

#[derive(Args, Debug)]
pub struct RewriteArgs {
    pub file: PathBuf,
    #[arg(short = 'o', long = "out", value_name = "PATH")]
    pub out: PathBuf,
    /// Write strict-mode OASIS (random access to cells).
    #[arg(long)]
    pub strict: bool,
    /// Write without CBLOCK compression.
    #[arg(long)]
    pub no_cblock: bool,
    /// Give each cell an S_BOUNDING_BOX from the input's index (built first if there is none).
    #[arg(long)]
    pub bounding_boxes: bool,
}

#[derive(Args, Debug)]
#[command(
    after_help = "The document names the file by its content as well as its path, so a view opened on another revision says so. It holds no geometry. Without --out it is printed; the same arguments always give the same bytes. --at names a place as the viewer's Go to field does; when it names several, the command fails with several_places and --json lists them for --pick."
)]
pub struct ViewArgs {
    pub file: PathBuf,
    /// What must be visible, `x1,y1,x2,y2` in database units; the top cell's box when left out.
    /// With `--at`, only its size is used: the view is that size, centred on the place.
    #[arg(long = "box", value_name = "X1,Y1,X2,Y2", value_parser = parse_box, allow_hyphen_values = true)]
    pub window: Option<Rect>,
    /// Go to a place: `x,y` or `x1,y1,x2,y2`, in database units or with `nm` or `um`, a cell's
    /// name (every placement of it under the top), or a text label (`VDD`, or `VDD*` for every
    /// label that starts so).
    #[arg(long, value_name = "PLACE", allow_hyphen_values = true)]
    pub at: Option<String>,
    /// Which of the places `--at` names to show, counted from 1 as `--json` lists them.
    #[arg(long, value_name = "N", requires = "at")]
    pub pick: Option<usize>,
    /// The top cell to show, when the layout has more than one.
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    /// Levels below the top to open, or `all`.
    #[arg(long, value_name = "N|all", default_value = "all")]
    pub depth: Depth,
    /// Layers to hide, `1/0,2/0` (`1` is every datatype of layer 1).
    #[arg(long, value_name = "LAYERS", value_delimiter = ',', value_parser = parse_layer)]
    pub hide: Option<Vec<LayerSpec>>,
    /// A second layout to compare FILE against: the document names it beside FILE, and the
    /// viewer and `render --view` draw the difference of the two over the view.
    #[arg(long, value_name = "FILE")]
    pub against: Option<PathBuf>,
    /// How the two are shown: `both` at once (the layout dimmed, what only FILE covers in orange
    /// and what only the second covers in blue) or `one` at a time, the difference outlined in
    /// red.
    #[arg(long, value_name = "both|one", value_parser = parse_show, requires = "against", default_value = "both")]
    pub show: Show,
    /// The layer properties file the view is drawn from: the document names it by its path and
    /// its bytes, as it names FILE, and the viewer and `render --view` draw its look.
    #[arg(long, value_name = "FILE.lyp")]
    pub lyp: Option<PathBuf>,
    /// Where to write the document.
    #[arg(long, value_name = "PATH")]
    pub out: Option<PathBuf>,
    /// Add the view to the end of a list of views (`docs/view.md`), making the list when there is
    /// none; its paths are written relative to the list's folder.
    #[arg(long, value_name = "VIEWS.json")]
    pub add: Option<PathBuf>,
    /// The name the view is listed by: one line, the `--at` place when left out.
    #[arg(long, value_name = "TEXT", requires = "add")]
    pub name: Option<String>,
    /// A line of note for the view in the list.
    #[arg(long, value_name = "TEXT", requires = "add")]
    pub note: Option<String>,
}

#[derive(Args, Debug)]
#[command(
    after_help = "What is measured is the unit square up and right of the point, in the metric the width and spacing rules of `check` use: a width d is where `check --width` of d + 1 reports the point and of d does not, and a gap the same with `--space`. One pair per layer, widths first; a layer whose shapes near the point have a slanted edge, or whose width or gap is past --reach, is listed under `unmeasured` with why."
)]
pub struct MeasureArgs {
    pub file: PathBuf,
    /// The point, `x,y` in database units or with `nm` or `um`.
    #[arg(long, value_name = "X,Y", allow_hyphen_values = true)]
    pub at: String,
    /// Layers to measure, `68/20,69/20` (`68` is every datatype of layer 68); every layer with a
    /// shape within 1,024 database units of the point when left out.
    #[arg(long, value_name = "LAYERS", value_delimiter = ',', value_parser = parse_layer)]
    pub layers: Option<Vec<LayerSpec>>,
    /// The top cell, when the layout has more than one.
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    /// Levels below the top whose shapes count, or `all`.
    #[arg(long, value_name = "N|all", default_value = "all")]
    pub depth: Depth,
    /// The widest width or gap looked for: `2000dbu`, `500nm` or `2um` (default 131072 dbu).
    #[arg(long, value_name = "LENGTH", value_parser = parse_reach)]
    pub reach: Option<Length>,
}

#[derive(Args, Debug)]
pub struct RenderArgs {
    /// The layout; with `--view`, the file the view names when this is left out.
    #[arg(required_unless_present_any = ["view", "views"])]
    pub file: Option<PathBuf>,
    /// Draw what a view document (`docs/view.md`) shows: its box, cell and hidden layers, refusing
    /// a file whose content is not the one the view was taken of.
    #[arg(long, value_name = "VIEW.json", conflicts_with_all = ["window", "layers", "top", "height"])]
    pub view: Option<PathBuf>,
    /// Draw every view of a list of views, one PNG each in `--out`, named by its place in the list
    /// and its name, as `--view` draws one.
    #[arg(long, value_name = "VIEWS.json", requires = "out", conflicts_with_all = ["file", "view", "window", "layers", "top", "height", "png"])]
    pub views: Option<PathBuf>,
    /// The folder `--views` writes its pictures to, made when there is none.
    #[arg(long, value_name = "DIR", requires = "views")]
    pub out: Option<PathBuf>,
    /// The window `x1,y1,x2,y2` in database units (required without `--view`).
    #[arg(long = "box", value_name = "X1,Y1,X2,Y2", value_parser = parse_box, allow_hyphen_values = true)]
    pub window: Option<Rect>,
    /// Layers to draw, `1/0,2/0` (`1` is every datatype of layer 1).
    #[arg(long, value_name = "LAYERS", value_delimiter = ',', value_parser = parse_layer)]
    pub layers: Option<Vec<LayerSpec>>,
    #[arg(long, value_name = "NAME")]
    pub top: Option<String>,
    /// Where to write the PNG.
    #[arg(long, value_name = "PATH")]
    pub png: Option<PathBuf>,
    #[arg(long, value_name = "PIXELS")]
    pub width: Option<u32>,
    #[arg(long, value_name = "PIXELS")]
    pub height: Option<u32>,
    /// Background colour, `rrggbb` or `#rrggbb` (stored as `rrggbb`).
    #[arg(long, value_name = "COLOUR", value_parser = parse_background)]
    pub background: Option<String>,
    /// Outline the findings of a `check --findings` file over the picture.
    #[arg(long, value_name = "FINDINGS.jsonl")]
    pub annotate: Option<PathBuf>,
    /// Draw from a layer properties file: its colours, stipples, outlines and hidden layers. With
    /// `--view` or `--views` it is drawn from in place of the layer file a view names, or over the
    /// defaults when it names none, and the view's own changes to its layers apply over it.
    #[arg(long, value_name = "FILE.lyp")]
    pub lyp: Option<PathBuf>,
    /// Draw every shape as itself, with no summary of what is smaller than a pixel, whatever the
    /// picture's size: `shapes` is then every shape in the box. Slow on a large layout.
    #[arg(long)]
    pub exact: bool,
}

/// One entry of a `--layers` list.
///
/// Not `Copy`: a name is held as written, because the names a layer may be called by are not
/// known until the file is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayerSpec {
    Exact(LayerKey),
    /// Every datatype of this layer.
    Layer(u64),
    /// A name, resolved against `--layer-map` and then the layout's own layer names. Kept as
    /// written because the names are not known until the file is open, which is the same reason
    /// a rule's physical length is kept as written.
    Named(String),
}

fn number(s: &str, whole: &str) -> Result<u64, String> {
    s.trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid layer {whole:?}: {s:?} is not a non-negative number"))
}

fn parse_show(s: &str) -> Result<Show, String> {
    match s {
        "both" => Ok(Show::Both),
        "one" => Ok(Show::One),
        _ => Err(format!(
            "`{s}` is not how two layouts are shown: give both or one"
        )),
    }
}

/// `"1/0,2/0"`; `"1"` alone is every datatype of layer 1, and a word beginning with a letter is a
/// layer name. Whitespace is tolerated.
///
/// A name starts with a letter or an underscore and holds letters, digits, underscores, dots and
/// hyphens, so a layer *called* `12` cannot be named here - which is the right way round: a file
/// that names one layer after another layer's number is a file whose names cannot be trusted, and
/// the numbers always work. Nothing else is either, which is what keeps a mistyped number from
/// becoming a name that is merely unknown: `a/0` and `-1` are refused for what they are rather
/// than looked up and reported missing.
pub fn parse_layers(s: &str) -> Result<Vec<LayerSpec>, String> {
    let mut out = Vec::new();
    for item in s.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return Err(format!("empty entry in layer list {s:?}"));
        }
        if item.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            if let Some(bad) = item
                .chars()
                .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
            {
                return Err(format!(
                    "invalid layer {item:?}: a layer name holds letters, digits, underscores, \
                     dots and hyphens, and {bad:?} is none of those"
                ));
            }
            out.push(LayerSpec::Named(item.to_string()));
            continue;
        }
        out.push(match item.split_once('/') {
            None => LayerSpec::Layer(number(item, item)?),
            Some((layer, datatype)) => LayerSpec::Exact(LayerKey {
                layer: number(layer, item)?,
                datatype: number(datatype, item)?,
            }),
        });
    }
    Ok(out)
}

/// Names for layers, read from `--layer-map`: one `NAME LAYER/DATATYPE` per line.
///
/// This engine's own format, because a layer map has no open one - each tool carries its own and a
/// PDK ships the file for the tool it was written for. A format of this engine's own leaves a
/// caller converting theirs once, with a line of `awk`; reading a widely used one instead is a
/// question about what this repository may name, and it is recorded beside the other one of those
/// rather than settled here.
#[derive(Clone, Debug, Default)]
pub struct LayerMap {
    named: Vec<(String, LayerKey)>,
}

impl LayerMap {
    /// The map in `text`, or the first line that cannot be read.
    pub fn parse(text: &str) -> Result<LayerMap, String> {
        let mut named = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut words = line.split_whitespace();
            let (Some(name), Some(key), None) = (words.next(), words.next(), words.next()) else {
                return Err(format!(
                    "line {}: write one NAME LAYER/DATATYPE per line, such as met1 68/20",
                    n + 1
                ));
            };
            let Some((layer, datatype)) = key.split_once('/') else {
                return Err(format!(
                    "line {}: {key:?} is not a layer and datatype, such as 68/20",
                    n + 1
                ));
            };
            let key = LayerKey {
                layer: layer
                    .parse()
                    .map_err(|_| format!("line {}: {layer:?} is not a layer number", n + 1))?,
                datatype: datatype
                    .parse()
                    .map_err(|_| format!("line {}: {datatype:?} is not a datatype", n + 1))?,
            };
            named.push((name.to_string(), key));
        }
        Ok(LayerMap { named })
    }

    /// The map `g` names, or an empty one when it names none.
    pub fn of(g: &Global) -> Result<LayerMap, String> {
        let Some(path) = g.layer_map.as_deref() else {
            return Ok(LayerMap::default());
        };
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        LayerMap::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The keys this map gives `name`, in the order the file listed them.
    fn keys(&self, name: &str) -> Vec<LayerKey> {
        self.named
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, k)| *k)
            .collect()
    }
}

/// `rrggbb` or `#rrggbb`, normalised to lower-case `rrggbb`.
pub fn parse_background(s: &str) -> Result<String, String> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    rectilis_index::style::parse_colour(&format!("#{hex}"))
        .map(|c| rectilis_index::style::colour_text(c)[1..].to_string())
        .map_err(|_| format!("colour {s:?} must be rrggbb or #rrggbb"))
}

/// One comma-separated item of `--layers`; clap splits the list itself.
fn parse_layer(s: &str) -> Result<LayerSpec, String> {
    parse_layers(s).map(|mut v| v.remove(0))
}

/// The keys in the index that the specs name, ascending. An `Exact` key is kept even when the
/// index has no such layer (it then matches nothing).
///
/// A name is looked for in `map` first and in the layout's own names second, so a map given for
/// this run wins over the file. A name that neither knows is refused rather than matching nothing:
/// a mistyped name that quietly checked no geometry would report clean, which is the same mistake
/// as a rule read in the wrong unit.
pub fn resolve_layers(
    specs: &[LayerSpec],
    index: &Index,
    map: &LayerMap,
) -> Result<Vec<LayerKey>, String> {
    let all = index.layers().map_err(|e| e.to_string())?;
    let mut keys = Vec::new();
    for spec in specs {
        match spec {
            LayerSpec::Exact(k) => keys.push(*k),
            LayerSpec::Layer(l) => keys.extend(all.iter().copied().filter(|k| k.layer == *l)),
            LayerSpec::Named(name) => {
                let mapped = map.keys(name);
                if !mapped.is_empty() {
                    keys.extend(mapped);
                    continue;
                }
                keys.extend(named_keys(name, index, &all)?);
            }
        }
    }
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}

/// The layers the layout's own names give `name`: every key it uses that a geometry LAYERNAME
/// record of that name covers.
///
/// Geometry only. A LAYERNAME record says whether its ranges are a layer and datatype or a
/// textlayer and texttype, and a rule is about geometry, so a name that stands only for text is
/// refused and says so. Taking it would check a rule against numbers no shape is on and report
/// clean.
fn named_keys(name: &str, index: &Index, all: &[LayerKey]) -> Result<Vec<LayerKey>, String> {
    let entries = index.layer_names().map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    let mut text_only = false;
    for e in entries.iter().filter(|e| e.name == name) {
        if e.text {
            text_only = true;
            continue;
        }
        found.extend(
            all.iter()
                .copied()
                .filter(|k| e.layers.contains(&k.layer) && e.datatypes.contains(&k.datatype)),
        );
    }
    if !found.is_empty() {
        return Ok(found);
    }
    if text_only {
        return Err(format!(
            "layer {name:?} names text in this file, not geometry, so it cannot be a rule's layer"
        ));
    }
    let mut known: Vec<&str> = entries
        .iter()
        .filter(|e| !e.text)
        .map(|e| e.name.as_str())
        .collect();
    known.sort_unstable();
    known.dedup();
    Err(if known.is_empty() {
        format!(
            "layer {name:?} is a name, and this file names no layers; give --layer-map, or write \
             the layer and datatype as numbers"
        )
    } else {
        format!(
            "layer {name:?} is not one this file names; it names {}",
            known.join(", ")
        )
    })
}

/// `"x1,y1,x2,y2"` in database units, corners in any order; a box with no width or no height is
/// an error.
pub fn parse_box(s: &str) -> Result<Rect, String> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 4 {
        return Err(format!("box {s:?} must be x1,y1,x2,y2"));
    }
    let mut v = [0i64; 4];
    for (slot, part) in v.iter_mut().zip(&parts) {
        *slot = part
            .trim()
            .parse()
            .map_err(|_| format!("box {s:?}: {:?} is not an integer", part.trim()))?;
    }
    let r = Rect::from_points(Point::new(v[0], v[1]), Point::new(v[2], v[3]));
    if r.min.x == r.max.x || r.min.y == r.max.y {
        return Err(format!("box {s:?} has no area"));
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(layer: u64, datatype: u64) -> LayerSpec {
        LayerSpec::Exact(LayerKey { layer, datatype })
    }

    #[test]
    fn layer_and_box_parsing() {
        assert_eq!(parse_layers("1/0, 2/3"), Ok(vec![exact(1, 0), exact(2, 3)]));
        assert_eq!(parse_layers("7"), Ok(vec![LayerSpec::Layer(7)]));
        assert_eq!(
            parse_layers(" 7 , 1/0 "),
            Ok(vec![LayerSpec::Layer(7), exact(1, 0)])
        );
        assert!(parse_layers("1/").is_err());
        assert!(parse_layers("").is_err());
        assert!(parse_layers("1,,2").is_err());
        assert!(
            parse_layers("a/0").is_err(),
            "a mistyped number is not a name"
        );
        assert!(parse_layers("-1").is_err());
        assert_eq!(
            parse_layers("met1, M1_a.b"),
            Ok(vec![
                LayerSpec::Named("met1".into()),
                LayerSpec::Named("M1_a.b".into())
            ])
        );
        assert!(parse_layers("1met").is_err(), "a name starts with a letter");
        let r = parse_box("10,20,0,0").unwrap();
        assert_eq!((r.min, r.max), (Point::new(0, 0), Point::new(10, 20)));
        assert!(parse_box("0,0,0,5").is_err());
        assert!(parse_box("0,0,5,0").is_err());
        assert!(parse_box("0,0,5").is_err());
        assert!(parse_box("0,0,5,x").is_err());
        let r = parse_box("-5, -6, 5, 6").unwrap();
        assert_eq!((r.min, r.max), (Point::new(-5, -6), Point::new(5, 6)));
    }
}
