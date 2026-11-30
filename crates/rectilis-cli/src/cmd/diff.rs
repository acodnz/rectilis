// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis diff`: what two layouts do not share, by layer, with the area it covers.
//!
//! The comparison is of the layouts, not of the files: both sides are queried flat, so the same
//! geometry written with a different hierarchy is no difference. The area is walked in regions, so
//! the memory a comparison takes is set by `--region-side` and not by the size of the layouts; how
//! the area is cut does not change the answer.
//!
//! Exit 0 when the two agree over the area compared and 4, the verdict, when they do not, so a gate in continuous integration reads the exit code and need not parse anything.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rectilis_geom::{OctRegion, Rect, Rounding};
use rectilis_index::diff::{
    Area, DiffError, DiffOptions, Difference, Side, Summary, walk, walk_all, walk_all_oct, walk_oct,
};
use rectilis_index::findings::{DifferencePiece, DifferencePieces};
use rectilis_index::layer_map::LayerRules;
use rectilis_index::layout_ops::recipe;
use rectilis_index::model::{Control, Geometry, LayerKey, Shape};
use rectilis_index::outputs::Kind;
use rectilis_index::{ExitClass, open_or_build};
use serde_json::{Value, json};

use crate::args::{DiffArgs, Global, LayerMap, resolve_layers};
use crate::cmd::{
    CliError, emit_warnings, in_index_dir, index_err, index_options, pick_top, progress_printer,
};
use crate::output::{OutputWriter, Staged, check_output, write_err_at, write_output};

/// The layer map `--first-map` gives: inline JSON when it starts with `{`, else a file of it.
fn first_map(given: Option<&str>) -> Result<LayerRules, CliError> {
    let Some(given) = given else {
        return Ok(LayerRules::default());
    };
    let text = if given.trim_start().starts_with('{') {
        given.to_string()
    } else {
        std::fs::read_to_string(given).map_err(|e| CliError::io(format!("{given}: {e}")))?
    };
    let map: recipe::LayerMap = serde_json::from_str(&text)
        .map_err(|e| CliError::usage(format!("--first-map is not a layer map: {e}")))?;
    Ok(map.rules()?)
}

/// The cell the written difference is put in. The geometry is in the coordinates of the two tops,
/// so it lines up with either of them when both are open.
const DIFFERENCE_CELL: &str = "DIFFERENCE";

/// Runs the comparison and gives the report with the exit class it earned: success when the two
/// agree, [`ExitClass::Verdict`](rectilis_index::ExitClass::Verdict) when they do not, and input when a layer could not be
/// compared at all and `--skip-unsupported` was not given - the class of an input that could not
/// be taken, since part of what was asked about could not be. None of the three is a failure of
/// the run, so none is a [`CliError`].
pub fn run(args: &DiffArgs, g: &Global) -> Result<(Value, ExitClass), CliError> {
    let start = Instant::now();
    if g.index.is_some() {
        return Err(CliError::usage(
            "--index names one index file and diff reads two; give --index-dir for a directory \
             to keep both in, or leave it out and each file's own index beside it is used"
                .to_string(),
        ));
    }
    // An octilinear difference's outline sits on half database units, which no file can hold, so
    // `--out` writes it rounded **outward** - a superset, missing nothing - and `--out-inner`
    // writes the matching subset so that the two bracket the exact difference. The report's area
    // stays the exact one either way. The decision behind this is recorded in the owner's notes;
    // what it rules out is halving the output file's own unit, which would be exact and would put
    // a foreign unit in front of a reader that resnaps it into its own.
    //
    // Checked here, beside the other usage error, so that neither file is indexed for a run that
    // cannot be made.
    if args.out_inner.is_some() && args.out.is_none() {
        return Err(CliError::usage(
            "--out-inner writes the subset that brackets what --out writes, so it needs --out"
                .to_string(),
        ));
    }
    if args.out_inner.is_some() && !args.octilinear {
        return Err(CliError::usage(
            "--out-inner brackets a rounding, and only --octilinear can round: a rectilinear \
             difference is already on whole units, so --out writes it exactly"
                .to_string(),
        ));
    }
    if args.findings.is_some() && args.octilinear {
        return Err(CliError::usage(
            "--findings writes rectilinear pieces, and an octilinear difference can have a \
             corner on a half unit that no piece holds; leave out one or the other"
                .to_string(),
        ));
    }
    let options = index_options(g)?;
    let mut progress = progress_printer(g.quiet);
    let (first, first_report) = open_or_build(
        &args.first,
        in_index_dir(g, &args.first)?.as_deref(),
        &options,
        &mut progress,
    )
    .map_err(index_err(&args.first))?;
    emit_warnings(g, &first_report.warnings);
    let (second, second_report) = open_or_build(
        &args.second,
        in_index_dir(g, &args.second)?.as_deref(),
        &options,
        &mut progress,
    )
    .map_err(index_err(&args.second))?;
    emit_warnings(g, &second_report.warnings);

    let a = Side {
        index: &first,
        top: pick_top(&first, args.top.as_deref())?,
    };
    let b = Side {
        index: &second,
        top: pick_top(&second, args.top.as_deref())?,
    };
    let defaults = DiffOptions::default();
    // Resolved against the first file. The two are compared only when they agree on the database
    // unit, which `same_unit` holds them to, and a layer is a number on both; a name the first
    // file carries and the second does not is still the same layer, since the comparison is of
    // numbers either way.
    let layers = match &args.layers {
        None => rectilis_index::query::LayerFilter::All,
        Some(specs) => {
            let map = LayerMap::of(g).map_err(CliError::usage)?;
            rectilis_index::query::LayerFilter::Only(
                resolve_layers(specs, &first, &map).map_err(CliError::usage)?,
            )
        }
    };
    let walking = DiffOptions {
        layers,
        region_side: args.region_side.unwrap_or(defaults.region_side),
        sliver: args.sliver.unwrap_or(defaults.sliver),
        skip_identical: !args.no_skip_identical,
        skip_shared_hierarchy: !args.no_skip_shared,
        first_layers: first_map(args.first_map.as_deref())?,
    };
    // Whether any vertex of the **written geometry** had to move onto the whole-unit grid. Named
    // apart from the report's `rounded`, which is a different thing entirely - the cells whose
    // placement the engine could not put on the grid exactly - and one report carrying two
    // meanings of one word is how a reader comes to the wrong conclusion about both.
    let mut out_rounded = false;
    // Opened before the walk, so a path that cannot be written fails before the comparison.
    let mut pieces = args
        .findings
        .as_deref()
        .map(FindingsOut::create)
        .transpose()?;
    let summary = match args.out.as_deref() {
        None if args.octilinear => {
            let mut nothing = |_: &Difference<OctRegion>| Control::Continue;
            cover_oct(&a, &b, args.diff_box, &walking, &mut nothing).map_err(cli_error)?
        }
        None => {
            let mut each = |d: &Difference| pieces.as_mut().map_or(Control::Continue, |p| p.add(d));
            cover(&a, &b, args.diff_box, &walking, &mut each).map_err(cli_error)?
        }
        Some(out) if args.octilinear => {
            check_output(out)?;
            if let Some(inner) = args.out_inner.as_deref() {
                check_output(inner)?;
            }
            let header = first.header();
            let (meters, user) = (header.meters_per_dbu, header.user_units_per_dbu);
            // One walk feeds both writers. A second cell in one file would need a second walk or
            // the whole difference in memory, and the promise this command makes is that a die's
            // difference is never held: it is written region by region as the walk finds them.
            write_output(out, g.overwrite, meters, user, |outward| {
                outward
                    .begin_cell(DIFFERENCE_CELL, &[])
                    .map_err(|e| CliError::io(e.to_string()))?;
                let summary = match args.out_inner.as_deref() {
                    Some(path) => write_output(path, g.overwrite, meters, user, |inward| {
                        inward
                            .begin_cell(DIFFERENCE_CELL, &[])
                            .map_err(|e| CliError::io(e.to_string()))?;
                        let summary = walk_oct_into(
                            &a,
                            &b,
                            args,
                            &walking,
                            out,
                            outward,
                            Some(inward),
                            &mut out_rounded,
                        )?;
                        inward.end_cell().map_err(|e| CliError::io(e.to_string()))?;
                        Ok(summary)
                    }),
                    None => {
                        walk_oct_into(&a, &b, args, &walking, out, outward, None, &mut out_rounded)
                    }
                }?;
                outward
                    .end_cell()
                    .map_err(|e| CliError::io(e.to_string()))?;
                Ok(summary)
            })?
        }
        Some(out) => {
            check_output(out)?;
            let header = first.header();
            let (meters, user) = (header.meters_per_dbu, header.user_units_per_dbu);
            write_output(out, g.overwrite, meters, user, |writer| {
                writer
                    .begin_cell(DIFFERENCE_CELL, &[])
                    .map_err(|e| CliError::io(e.to_string()))?;
                // Written region by region as the walk finds them, so a die's difference is
                // never held in memory.
                let mut failed = None;
                let mut each = |d: &Difference| match put(writer, d) {
                    Ok(()) => pieces.as_mut().map_or(Control::Continue, |p| p.add(d)),
                    Err(e) => {
                        failed = Some(e);
                        Control::Stop
                    }
                };
                let summary = cover(&a, &b, args.diff_box, &walking, &mut each).map_err(cli_error);
                drop(each);
                // Returned from **inside** `write_output`, which is the only thing that deletes
                // the half-written temporary. Carried out in a variable instead - which is what
                // this did - the refusal was reported after `finish` and the rename had already
                // committed a truncated difference, and a truncated difference is opened beside
                // the originals and believed. `copy_cells` has always returned it from inside,
                // so `clip` and `filter` were never exposed to this; `diff` was the one surface
                // that leaked. Checked before the walk's own error because a stop is how the
                // walk reports this one: `cover` returns `Ok` with `stopped` set.
                if let Some(e) = failed {
                    return Err(write_err_at(out, e));
                }
                let summary = summary?;
                writer.end_cell().map_err(|e| CliError::io(e.to_string()))?;
                Ok(summary)
            })?
        }
    };

    let written = pieces.map(FindingsOut::finish).transpose()?;
    let over = summary.over();
    let mut layers = Vec::new();
    for layer in summary.layers() {
        layers.push(layer_json(layer.key, layer.area, layer.bbox)?);
    }
    let different = !summary.is_empty();
    let refused = summary.refused_rows();
    let rounded = summary.rounded_rows(&a, &b);
    // Written as a map rather than with `json!`, because the name of the area's field is not a
    // literal: it is the unit the engine measured in.
    let (area_name, area_value) = area_json(summary.area())?;
    let value = Value::Object(serde_json::Map::from_iter([
        ("first".to_string(), json!(args.first.display().to_string())),
        (
            "second".to_string(),
            json!(args.second.display().to_string()),
        ),
        ("different".to_string(), json!(different)),
        (area_name.to_string(), area_value),
        ("octilinear".to_string(), json!(args.octilinear)),
        ("layers".to_string(), json!(layers)),
        ("complete".to_string(), json!(summary.is_complete())),
        ("refused".to_string(), json!(refused)),
        ("rounded".to_string(), json!(rounded)),
        (
            "area_walked".to_string(),
            json!([over.min.x, over.min.y, over.max.x, over.max.y]),
        ),
        ("region_side".to_string(), json!(summary.region_side())),
        ("sliver".to_string(), json!(walking.sliver)),
        (
            "regions_compared".to_string(),
            json!(summary.regions_compared()),
        ),
        (
            "regions_skipped".to_string(),
            json!(summary.regions_skipped()),
        ),
        (
            "skipped_identical".to_string(),
            json!(summary.skipped_identical()),
        ),
        (
            "out".to_string(),
            json!(args.out.as_ref().map(|p| p.display().to_string())),
        ),
        (
            "out_inner".to_string(),
            json!(args.out_inner.as_ref().map(|p| p.display().to_string())),
        ),
        (
            "findings".to_string(),
            json!(args.findings.as_ref().map(|p| p.display().to_string())),
        ),
        // How many pieces the findings file holds: every piece of the area compared, so when
        // `complete` is false they are of what could be compared and not of the whole.
        ("pieces".to_string(), json!(written)),
        // Whether a vertex of the written geometry had to move onto the whole-unit grid. The area
        // above is the exact one and the file cannot be; this is how a caller learns the two are
        // not the same thing. **Not** the `rounded` above, which lists the cells whose placement
        // the engine could not put on the grid: that is about the comparison, this is about the
        // file. False for a rectilinear difference, which is already on whole units, and false for
        // an octilinear one that happens to be - the common case, a half unit needing two
        // diagonals of opposite slope to cross.
        ("out_rounded".to_string(), json!(out_rounded)),
        (
            "elapsed_ms".to_string(),
            json!(u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)),
        ),
    ]));
    // A refusal means the comparison was not of the whole layout, so by itself it is not a
    // verdict; `--skip-unsupported` says the caller knows and wants the verdict on the rest.
    let class = if !summary.is_complete() && !args.skip_unsupported {
        ExitClass::Input
    } else if different {
        ExitClass::Verdict
    } else {
        ExitClass::Success
    };
    Ok((value, class))
}

/// The findings file being written, and the pieces held at the cuts until the walk is over.
struct FindingsOut {
    path: PathBuf,
    lines: Staged,
    pieces: DifferencePieces,
    written: u64,
    failed: Option<CliError>,
}

impl FindingsOut {
    fn create(path: &Path) -> Result<FindingsOut, CliError> {
        Ok(FindingsOut {
            path: path.to_path_buf(),
            lines: Staged::create(path, Kind::Findings)?,
            pieces: DifferencePieces::new(),
            written: 0,
            failed: None,
        })
    }

    /// One region's difference: its pieces clear of a cut are written now, the rest held.
    fn add(&mut self, d: &Difference) -> Control {
        let (lines, written, failed) = (&mut self.lines, &mut self.written, &mut self.failed);
        self.pieces.add(d, &mut |p| match write_piece(lines, &p) {
            Ok(()) => {
                *written += 1;
                Control::Continue
            }
            Err(e) => {
                *failed = Some(e);
                Control::Stop
            }
        })
    }

    /// Writes the pieces held at the cuts, and gives the count of every piece written.
    fn finish(mut self) -> Result<u64, CliError> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        let (lines, written, failed) = (&mut self.lines, &mut self.written, &mut self.failed);
        self.pieces
            .finish(&mut |p| match write_piece(lines, &p) {
                Ok(()) => {
                    *written += 1;
                    Control::Continue
                }
                Err(e) => {
                    *failed = Some(e);
                    Control::Stop
                }
            })
            .map_err(|e| {
                CliError::new(
                    rectilis_index::error::boolean_code(&e),
                    format!("{}: {e}", self.path.display()),
                )
            })?;
        if let Some(e) = self.failed {
            return Err(e);
        }
        self.lines.commit()?;
        Ok(self.written)
    }
}

/// One piece of the difference as a line of JSON Lines: a finding, with the side that alone covers
/// it, which a reader of findings that does not know the field passes over.
fn write_piece(out: &mut impl Write, p: &DifferencePiece) -> Result<(), CliError> {
    let mut row = serde_json::to_value(&p.finding)
        .map_err(|e| CliError::io(format!("writing a finding: {e}")))?;
    row["side"] = json!(p.side.name());
    writeln!(out, "{row}").map_err(|e| CliError::io(format!("writing a finding: {e}")))
}

/// Walks the box asked for, or the whole of both files when none was.
fn cover(
    a: &Side,
    b: &Side,
    over: Option<Rect>,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference) -> Control,
) -> Result<Summary, DiffError> {
    match over {
        Some(over) => walk(a, b, over, options, each),
        None => walk_all(a, b, options, each),
    }
}

/// As [`cover`], by the octilinear engine.
fn cover_oct(
    a: &Side,
    b: &Side,
    over: Option<Rect>,
    options: &DiffOptions,
    each: &mut dyn FnMut(&Difference<OctRegion>) -> Control,
) -> Result<Summary, DiffError> {
    match over {
        Some(over) => walk_oct(a, b, over, options, each),
        None => walk_all_oct(a, b, options, each),
    }
}

/// The octilinear walk, writing each region's difference as it is found.
///
/// The write error is returned from **inside** `write_output`, which is what deletes a
/// half-written temporary; carried out in a variable it would be reported after the rename had
/// already committed a truncated file, which is a defect this command once had.
#[allow(clippy::too_many_arguments)]
fn walk_oct_into(
    a: &Side,
    b: &Side,
    args: &DiffArgs,
    walking: &DiffOptions,
    out: &Path,
    outward: &mut OutputWriter,
    inward: Option<&mut OutputWriter>,
    rounded: &mut bool,
) -> Result<Summary, CliError> {
    let mut failed = None;
    let mut inward = inward;
    let mut each =
        |d: &Difference<OctRegion>| match put_oct(outward, inward.as_deref_mut(), d, rounded) {
            Ok(()) => Control::Continue,
            Err(e) => {
                failed = Some(e);
                Control::Stop
            }
        };
    let summary = cover_oct(a, b, args.diff_box, walking, &mut each).map_err(cli_error);
    drop(each);
    if let Some(e) = failed {
        return Err(write_err_at(out, e));
    }
    summary
}

/// One region's octilinear difference, rounded onto the whole-unit grid: outward into `outward`,
/// and inward into `inward` when a caller asked for the other half of the bracket.
///
/// Polygons and not rectangles, since the geometry has edges at forty-five degrees. A trapezoid
/// with a degenerate side is written as a triangle, which is what `rounded` gives it.
fn put_oct(
    outward: &mut OutputWriter,
    mut inward: Option<&mut OutputWriter>,
    difference: &Difference<OctRegion>,
    rounded: &mut bool,
) -> std::io::Result<()> {
    for layer in difference.layers() {
        // A bound on an odd half unit is a vertex that had to move. Asked of the region rather
        // than inferred from the two roundings differing, because they can be identical while a
        // bound moved - a part that collapses inward leaves the sets different for another reason.
        if layer.region.trapezoids().iter().any(|t| {
            [t.x0, t.x1, t.lo0, t.hi0, t.lo1, t.hi1]
                .iter()
                .any(|v| v.rem_euclid(2) != 0)
        }) {
            *rounded = true;
        }
        for poly in layer.region.rounded(Rounding::Outward) {
            outward.shape(
                &Shape {
                    properties: None,
                    key: layer.key,
                    geometry: Geometry::Polygon(poly.points),
                    rep: None,
                },
                &[],
            )?;
        }
        if let Some(w) = inward.as_deref_mut() {
            for poly in layer.region.rounded(Rounding::Inward) {
                w.shape(
                    &Shape {
                        properties: None,
                        key: layer.key,
                        geometry: Geometry::Polygon(poly.points),
                        rep: None,
                    },
                    &[],
                )?;
            }
        }
    }
    Ok(())
}

/// One region's difference, as rectangles on the layer it was found on.
///
/// Rectangles and not outlines, although `Region::rings` could give outlines now. Neither GDSII
/// nor OASIS has a hole, so a ring wound the other way would be written as filled geometry and
/// add back the area it was meant to take out: a difference shaped like a washer would come out
/// solid. Writing outlines needs the cut that joins a hole to the boundary it sits in, which is
/// not here; until it is, rectangles are the form that carries the right area.
fn put(writer: &mut OutputWriter, difference: &Difference) -> std::io::Result<()> {
    for layer in difference.layers() {
        for rect in layer.region.rects() {
            writer.shape(
                &Shape {
                    properties: None,
                    key: layer.key,
                    geometry: Geometry::Rect(*rect),
                    rep: None,
                },
                &[],
            )?;
        }
    }
    Ok(())
}

/// One layer's entry, with the area under the name that says what unit it is in.
fn layer_json(key: LayerKey, area: Area, bbox: Option<Rect>) -> Result<Value, CliError> {
    let (name, value) = area_json(area)?;
    Ok(Value::Object(serde_json::Map::from_iter([
        ("layer".to_string(), json!(key.layer)),
        ("datatype".to_string(), json!(key.datatype)),
        (name.to_string(), value),
        (
            "bbox".to_string(),
            json!(bbox.map(|b: Rect| [b.min.x, b.min.y, b.max.x, b.max.y])),
        ),
    ])))
}

/// An area, as the name of the field that holds it and the number in it.
///
/// Two names and not one with a unit beside it: `area` is whole square database units and
/// `area_eighths` is eighths of one. A reader of an octilinear report that went looking for `area`
/// finds nothing, which is the one way to keep it from taking a figure eight times what it meant.
///
/// An area is exact in `u128`; a JSON number is not that wide. Past `u64` would need an area more
/// than four billion database units on a side, which is metres at any real grid, so the branch
/// says so rather than rounding an answer a gate is going to act on.
fn area_json(area: Area) -> Result<(&'static str, Value), CliError> {
    let (name, exact) = match area {
        Area::Units(n) => ("area", n),
        Area::Eighths(n) => ("area_eighths", n),
    };
    u64::try_from(exact).map(|n| (name, json!(n))).map_err(|_| {
        CliError::input(format!(
            "the difference covers {area}, more than a JSON number holds"
        ))
    })
}

/// A failure of the walk as the command line reports it, with the limit it passed, if any.
pub(crate) fn cli_error(e: DiffError) -> CliError {
    CliError {
        code: e.code(),
        message: e.to_string(),
        limit: e.limit(),
        detail: None,
    }
}
