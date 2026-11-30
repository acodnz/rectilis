// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis view`: write a view document (`docs/view.md`), the place in a layout that the viewer
//! and `render --view` reopen. This is how a script or an agent points a person at a place, and
//! `--at` finds the place as the viewer's Go to field does ([`rectilis_index::locate`]).
use std::path::Path;

use rectilis_geom::{Point, Rect};
use rectilis_index::build::IndexOptions;
use rectilis_index::locate::{Found, go_to as locate, point_span};
use rectilis_index::model::{CellId, LayerKey};
use rectilis_index::view::{Against, LayerFile, LayerView, View, ViewEntry, ViewList, full_path};
use rectilis_index::{ErrorCode, Index, IndexError, open_or_build};
use serde_json::{Value, json};

use crate::args::{Global, LayerMap, ViewArgs, resolve_layers};
use crate::cmd::{
    CliError, emit_warnings, in_index_dir, index_err, index_for, index_options, progress_printer,
    top_names,
};

/// How many places a `several_places` message names; `--json` lists them all.
const PLACES_NAMED: usize = 10;

pub fn run(args: &ViewArgs, g: &Global) -> Result<Option<Value>, CliError> {
    let opts = index_options(g)?;
    let mut progress = progress_printer(g.quiet);
    let (index, report) = open_or_build(
        &args.file,
        index_for(g, &args.file)?.as_deref(),
        &opts,
        &mut progress,
    )
    .map_err(index_err(&args.file))?;
    emit_warnings(g, &report.warnings);

    let top = match &args.top {
        Some(name) => index
            .cell_by_name(name)
            .ok_or_else(|| IndexError::UnknownCell(name.clone()))?,
        None => match index.top_cells().as_slice() {
            [only] => *only,
            [] => {
                return Err(CliError::new(
                    ErrorCode::NoTopCell,
                    "the layout has no top cell".to_string(),
                ));
            }
            tops => {
                return Err(CliError::new(
                    ErrorCode::SeveralTopCells,
                    format!(
                        "several top cells ({}); pick one with --top",
                        top_names(&index, tops)?
                    ),
                ));
            }
        },
    };
    let layout = index.cell(top)?.bbox;
    let place = match &args.at {
        Some(typed) => Some(go_to(&index, top, typed, args.pick, g)?),
        None => None,
    };
    let window = match (&place, args.window) {
        (Some(found), Some(size)) => centred(
            found.window(layout, point_span(index.header().meters_per_dbu)),
            size,
        ),
        (Some(found), None) => found.window(layout, point_span(index.header().meters_per_dbu)),
        (None, Some(w)) => w,
        (None, None) => layout
            .ok_or_else(|| CliError::usage("the top cell has no box; give --box".to_string()))?,
    };
    if window.width() == 0 || window.height() == 0 {
        return Err(CliError::usage("the box has no area".to_string()));
    }
    let hidden: Vec<LayerKey> = match &args.hide {
        Some(specs) => resolve_layers(specs, &index, &LayerMap::of(g).map_err(CliError::usage)?)
            .map_err(CliError::usage)?,
        None => Vec::new(),
    };

    let mut view = View::of_index(&index, &full_path(&args.file), window);
    view.cell = args.top.clone();
    view.depth = args.depth;
    if let Some(second) = &args.against {
        // Its own index: `--index` names the first file's.
        let (other, report) = open_or_build(
            second,
            in_index_dir(g, second)?.as_deref(),
            &opts,
            &mut progress,
        )
        .map_err(index_err(second))?;
        emit_warnings(g, &report.warnings);
        view.against = Some(Against {
            path: full_path(second),
            source: other.source_fingerprint(),
            show: args.show,
        });
    }
    if let Some(lyp) = &args.lyp {
        // Read whole now, so a document never names a file that is not a layer properties file.
        let file = LayerFile::of(&full_path(lyp))?;
        file.read()?;
        view.layer_file = Some(file);
    }
    view.layers = hidden
        .into_iter()
        .map(|key| LayerView {
            key,
            visible: Some(false),
            colour: None,
        })
        .collect();
    let mut out = json!({ "content_hash": view.source.hash_text() });
    if let Some(found) = &place {
        out["at"] = place_json(found, None);
    }
    if let Some(a) = &view.against {
        out["against"] =
            json!({ "path": a.path, "content_hash": a.source.hash_text(), "show": a.show });
    }
    match (&args.out, &args.add) {
        (None, None) => {
            print!("{}", view.to_json());
            return Ok(None);
        }
        (Some(path), _) => {
            view.write(path)?;
            let bytes = std::fs::metadata(path)
                .map_err(|e| CliError::io(format!("{}: {e}", path.display())))?;
            out["view"] = path.display().to_string().into();
            out["bytes"] = bytes.len().into();
        }
        (None, Some(_)) => {}
    }
    if let Some(list_path) = &args.add {
        let (n, name) = add_to_list(list_path, view, args)?;
        out["list"] = json!({
            "path": list_path.display().to_string(),
            "entry": n,
            "name": name,
        });
    }
    Ok(Some(out))
}

/// Adds `view` to the end of the list at `path`, making the list when there is none: the entry's
/// number from 1, which is how many the list now holds, and its name.
fn add_to_list(path: &Path, view: View, args: &ViewArgs) -> Result<(usize, String), CliError> {
    let named = match (&args.name, &args.at, args.pick) {
        (Some(name), _, _) => Some(name.clone()),
        (None, Some(at), Some(k)) => Some(format!("{at} #{k}")),
        (None, Some(at), None) => Some(at.clone()),
        (None, None, _) => None,
    };
    let label = named.clone().unwrap_or_else(|| "view".to_owned());
    ViewEntry::checked(label, args.note.clone(), view.clone())
        .map_err(|why| CliError::usage(format!("--name or --note: {why}")))?;
    ViewList::add(path, view, named, args.note.clone()).map_err(|e| match e.code() {
        ErrorCode::InvalidArgument => CliError::usage(format!("--add: {e}")),
        _ => e.into(),
    })
}

/// The place `typed` names under `top`: the only one, or the one `pick` chooses (from 1). Nothing
/// found is `place_not_found`; several and no pick is `several_places`, with every place listed.
fn go_to(
    index: &Index,
    top: CellId,
    typed: &str,
    pick: Option<usize>,
    g: &Global,
) -> Result<Found, CliError> {
    let budget = g
        .memory_budget
        .unwrap_or(IndexOptions::default().memory_budget);
    let located = locate(index, top, typed, budget)?;
    let only = located.only().is_some();
    let mut found = located.found;
    let n = found.len();
    let top_name = index.cell(top)?.name;
    match pick {
        _ if n == 0 && located.truncated => Err(CliError::new(
            ErrorCode::PlaceNotFound,
            format!(
                "nothing called {typed:?} was found under {top_name} before the search reached \
                 its limit, so it may be placed further in; give the place as a point or a box"
            ),
        )),
        _ if n == 0 => Err(CliError::new(
            ErrorCode::PlaceNotFound,
            format!(
                "nothing under {top_name} is called {typed:?}: no cell of that name is placed \
                 there and no text label reads so. A point is x,y and a box x1,y1,x2,y2, in \
                 database units or with nm or um; a label ending in * matches by prefix"
            ),
        )),
        Some(k) if k == 0 || k > n => {
            let listed = if located.truncated { "first " } else { "" };
            Err(CliError::usage(format!(
                "--pick {k} is not one of the {listed}{n} places {typed:?} names; pick from 1 to \
                 {n}"
            )))
        }
        Some(k) => Ok(found.swap_remove(k - 1)),
        None if only => Ok(found.swap_remove(0)),
        None => {
            let more = if located.truncated { " or more" } else { "" };
            let named: Vec<String> = found
                .iter()
                .take(PLACES_NAMED)
                .enumerate()
                .map(|(i, f)| format!("{} {f}", i + 1))
                .collect();
            let rest = if n > PLACES_NAMED { "; ..." } else { "" };
            let mut e = CliError::new(
                ErrorCode::SeveralPlaces,
                format!(
                    "{typed:?} names {n}{more} places under {top_name}; pick one with --pick N: \
                     {}{rest}",
                    named.join("; ")
                ),
            );
            let places: Vec<Value> = found
                .iter()
                .enumerate()
                .map(|(i, f)| place_json(f, Some(i + 1)))
                .collect();
            let mut detail = serde_json::Map::new();
            detail.insert("places".to_string(), places.into());
            detail.insert("truncated".to_string(), located.truncated.into());
            e.detail = Some(Box::new(detail));
            Err(e)
        }
    }
}

/// A window the size of `size`, centred on `on`.
fn centred(on: Rect, size: Rect) -> Rect {
    let half = |lo: i64, hi: i64, span: u64| {
        let low = (i128::from(lo) + i128::from(hi) - i128::from(span)).div_euclid(2);
        let edge = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        (edge(low), edge(low + i128::from(span)))
    };
    let (x0, x1) = half(on.min.x, on.max.x, size.width());
    let (y0, y1) = half(on.min.y, on.max.y, size.height());
    Rect::from_points(Point::new(x0, y0), Point::new(x1, y1))
}

fn corners(b: &Rect) -> Value {
    json!([b.min.x, b.min.y, b.max.x, b.max.y])
}

/// A place as `--json` lists it, with its number for `--pick` when there are several.
fn place_json(f: &Found, pick: Option<usize>) -> Value {
    let mut v = match f {
        Found::Point(p) => json!({ "kind": "point", "at": [p.x, p.y] }),
        Found::Box(b) => json!({ "kind": "box", "box": corners(b) }),
        Found::Placement { name, bbox, .. } => {
            json!({ "kind": "cell", "cell": name, "box": corners(bbox) })
        }
        Found::Text { key, string, at } => json!({
            "kind": "text",
            "text": string,
            "layer": key.layer,
            "texttype": key.datatype,
            "at": [at.x, at.y],
        }),
    };
    if let Some(k) = pick {
        v["pick"] = k.into();
    }
    v
}
