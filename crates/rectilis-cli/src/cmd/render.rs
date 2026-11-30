// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis render`: a region of the layout as a PNG, drawn from a flat query with a feature size of
//! one pixel and the level of detail above the single instance on, so a zoomed-out render is bounded by
//! its pixels however dense the layout is. A picture of over 100,000 pixels is drawn in bands of
//! 128 rows, each by a query of its own, which share out between threads without the picture
//! depending on how many there are.
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use rectilis_geom::Rect;
use rectilis_index::findings::read_findings;
use rectilis_index::hash::{content_hash, file_content_hash};
use rectilis_index::model::{CellId, Control, LayerKey};
use rectilis_index::outputs::Kind;
use rectilis_index::pick::PathStep;
use rectilis_index::query::{
    HiddenCells, LayerFilter, Query, QueryContext, QueryEvent, QueryOptions, QueryStats, ViewPass,
    view_passes,
};
use rectilis_index::store::{self, Freshness, existing_index_path};
use rectilis_index::style::{
    BACKGROUND, CONTEXT_DIM, FINDING, FIRST_ONLY, GRID, GRID_ALPHA, LayerStyles, LayerTable,
    SECOND_ONLY, SHARED_DIM, SIDE_FILL_ALPHA, UserStyles, colour_text, frame_reach, grid_lines,
    parse_colour,
};
use rectilis_index::view::{
    ContextStep, Depth, Grid, LayerFile, Show, SourceFingerprint, View, ViewList, view_styles,
};
use rectilis_index::{ErrorCode, IndexError, Limit, open_or_build};
use serde_json::{Value, json};

use crate::annotate::Picture;
use crate::args::{Global, LayerMap, LayerSpec, RenderArgs, resolve_layers};
use crate::cmd::diff::cli_error;
use crate::cmd::{
    CliError, emit_warnings, in_index_dir, index_err, index_for, index_options, io_err,
    progress_printer, top_names,
};
use crate::output::write_atomically;
use crate::raster::{COVERAGE_TILE_BYTES, Canvas, TILE_MAP_OVERHEAD, slot_count, worst_case_bytes};
use crate::rss;
use rectilis_index::diff::{Side, Which};
use rectilis_index::findings::{DifferencePiece, WindowError, window_pieces};

/// What filling one vertex of a polygon takes of the heap (the clipped copy, the path and the
/// edges of the rasteriser), measured on polygons of 0.4 to 3.2 million vertices as the slope of
/// the live heap's peak, 125 bytes a vertex, less the 48 the decode, the transformed copy and the
/// batch hold and that `per_band` counts apart: 77, taken as 96.
const RASTER_BYTES_PER_VERTEX: u64 = 96;
const DEFAULT_WIDTH: u32 = 1024;
/// The longest side of an image, in pixels.
const MAX_SIDE: u32 = 32_768;

fn side_limit(need: u64) -> Limit {
    Limit {
        need: Some(need),
        ..Limit::of("image_side", u64::from(MAX_SIDE))
    }
}

pub fn run(args: &RenderArgs, g: &Global) -> Result<Value, CliError> {
    if let Some(list) = &args.views {
        return run_list(list, args, g);
    }
    let png = args
        .png
        .as_deref()
        .ok_or_else(|| CliError::usage("render needs --png <PATH>".to_string()))?;
    draw(Ask::of(args)?, png, args, g)
}

/// Draws every view of the list at `list` into `--out`, one picture each, named by its place in
/// the list and its name. Every view is read before the first is drawn, so a list with one view
/// this command cannot draw is refused whole; a view refused as it is drawn (other bytes, a cell
/// the file lacks) stops the run there, named, with the pictures before it written. Once every
/// view is drawn, the pictures an earlier run wrote and this one did not are removed (see
/// [`remove_stale`]), so the folder's pictures are this list's; a run that stops removes nothing.
fn run_list(list: &Path, args: &RenderArgs, g: &Global) -> Result<Value, CliError> {
    let out = args
        .out
        .as_deref()
        .expect("clap requires --out with --views");
    if g.index.is_some() {
        return Err(CliError::usage(
            "--index names the index of one layout, and a list of views may name several; give \
             --index-dir instead"
                .to_string(),
        ));
    }
    let views = ViewList::read(list)?;
    let lyp = lyp_table(args)?;
    let mut asks = Vec::with_capacity(views.entries.len());
    for (i, e) in views.entries.iter().enumerate() {
        asks.push(
            Ask::of_view(e.view.clone(), None, lyp.as_ref())
                .map_err(|err| err.at(format!("view {} ({})", i + 1, e.name)))?,
        );
    }
    fs::create_dir_all(out).map_err(|e| io_err(out, &e))?;
    let record = out.join(PICTURES_RECORD);
    let mut earlier = read_record(&record);
    let mut written = Vec::with_capacity(asks.len());
    let digits = views.entries.len().to_string().len().max(2);
    let mut pictures = Vec::with_capacity(asks.len());
    for (i, (ask, e)) in asks.into_iter().zip(&views.entries).enumerate() {
        let file = picture_name(i + 1, digits, &e.name);
        let png = out.join(&file);
        let mut report = draw(ask, &png, args, g)
            .map_err(|err| err.at(format!("view {} ({})", i + 1, e.name)))?;
        let bytes = fs::read(&png).map_err(|err| io_err(&png, &err))?;
        earlier.retain(|(name, _)| *name != file);
        written.push((file, hex(&content_hash(&bytes))));
        write_record(&record, written.iter().chain(&earlier))?;
        report["entry"] = (i + 1).into();
        report["name"] = e.name.clone().into();
        pictures.push(report);
    }
    let removed = remove_stale(out, &earlier)?;
    write_record(&record, &written)?;
    Ok(json!({
        "views": list.display().to_string(),
        "out": out.display().to_string(),
        "pictures": pictures,
        "removed": removed,
    }))
}

/// The file in `--out` that names the pictures `render --views` wrote there, each with the
/// content hash of what it wrote, so a later run removes those and nothing else.
pub(crate) const PICTURES_RECORD: &str = ".rectilis-pictures.json";

/// The pictures the record says earlier runs wrote, each with the hash of its bytes. A name
/// [`picture_name`] could not have made is left out and a record that cannot be read names
/// nothing, so no record can point this command at a file outside the folder, nor at a picture
/// this run drew under another spelling of its name on a folder that ignores case.
fn read_record(record: &Path) -> Vec<(String, String)> {
    let Some(doc) = fs::read_to_string(record)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Vec::new();
    };
    let named = doc["pictures"].as_array().into_iter().flatten();
    named
        .filter_map(|entry| {
            let file = entry["file"].as_str()?;
            let hash = entry["content_hash"].as_str()?;
            let stem = file.strip_suffix(".png")?;
            let made = stem.starts_with(|c: char| c.is_ascii_digit())
                && stem
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            made.then(|| (file.to_string(), hash.to_string()))
        })
        .collect()
}

/// Removes from `out` each of `stale`, the pictures of earlier runs this one did not draw, that
/// still holds the bytes it was written with; the names of those removed. A picture changed
/// since, and one that is no longer a plain file, are left alone, so no file this command did
/// not write is removed.
fn remove_stale(out: &Path, stale: &[(String, String)]) -> Result<Vec<String>, CliError> {
    let mut removed = Vec::new();
    for (file, hash) in stale {
        let path = out.join(file);
        let ours = fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && fs::read(&path).is_ok_and(|b| hex(&content_hash(&b)) == *hash);
        if ours {
            fs::remove_file(&path).map_err(|e| io_err(&path, &e))?;
            removed.push(file.clone());
        }
    }
    Ok(removed)
}

/// Writes the record: every picture in `pictures`, with the hash of the bytes it was written
/// with.
fn write_record<'a>(
    record: &Path,
    pictures: impl IntoIterator<Item = &'a (String, String)>,
) -> Result<(), CliError> {
    let pictures: Vec<Value> = pictures
        .into_iter()
        .map(|(file, hash)| json!({"file": file, "content_hash": hash}))
        .collect();
    let doc = json!({"rectilis_pictures": 1, "pictures": pictures});
    write_atomically(record, Kind::PictureRecord, format!("{doc:#}\n").as_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `03-via-stack.png`: the view's place in the list from 1, padded to `digits` so the pictures
/// sort in the list's order, then its name in lower case with every run of other characters a
/// single `-`, at most 48 of them.
pub(crate) fn picture_name(n: usize, digits: usize, name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() == 48 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        format!("{n:0digits$}.png")
    } else {
        format!("{n:0digits$}-{slug}.png")
    }
}

/// Draws what `ask` names into `png`.
fn draw(ask: Ask, png: &Path, args: &RenderArgs, g: &Global) -> Result<Value, CliError> {
    let started = Instant::now();
    let Ask {
        file,
        window,
        top,
        layers: wanted,
        expect,
        not_drawn,
        against,
        user,
        context,
        hidden_cells,
        grid,
    } = ask;
    // Read before the index is, so a findings file with a bad line is refused at once.
    let findings = args.annotate.as_deref().map(read_findings).transpose()?;
    let opts = index_options(g)?;
    let width = args.width.unwrap_or(DEFAULT_WIDTH);
    let longest = args.height.map_or(width, |h| h.max(width));
    if width == 0 || args.height == Some(0) || longest > MAX_SIDE {
        let refused = CliError::usage(format!(
            "image sides must be between 1 and {MAX_SIDE} pixels"
        ));
        // A side of nothing is a wrong number, not a limit passed.
        return Err(if longest > MAX_SIDE {
            refused.limited(side_limit(u64::from(longest)))
        } else {
            refused
        });
    }

    if window.width() == 0 || window.height() == 0 {
        return Err(CliError::usage(
            "the window has no area; give --box".to_string(),
        ));
    }
    let height = match args.height {
        Some(h) => h,
        None => {
            let h = (f64::from(width) * window.height() as f64 / window.width() as f64)
                .round()
                .max(1.0);
            if h > f64::from(MAX_SIDE) {
                return Err(CliError::usage(format!(
                    "a {width} pixel wide image of this box would be {h} pixels high, over \
                     {MAX_SIDE}; narrow --width or give --height"
                ))
                .limited(side_limit(h as u64)));
            }
            h as u32
        }
    };
    // The pixmap, and the copy `encode_png` makes of it.
    let image_bytes = u64::from(width) * u64::from(height) * 8;
    if image_bytes > opts.memory_budget {
        return Err(CliError::new(
            ErrorCode::MemoryBudgetTooSmall,
            format!(
                "a {width} x {height} image needs {image_bytes} bytes to draw and encode, over the memory budget of {}",
                opts.memory_budget
            ),
        )
        .limited(Limit {
            need: Some(image_bytes),
            ..Limit::of("image_bytes", opts.memory_budget)
        }));
    }

    let mut progress = progress_printer(g.quiet);
    const FIRST: &str = "the view was taken of";
    const SECOND: &str = "the view compares against";
    let first_index = index_for(g, &file)?;
    // Its own index: `--index` names the first file's.
    let against = match against {
        Some((path, expected, show)) => Some((in_index_dir(g, &path)?, path, expected, show)),
        None => None,
    };
    if let Some(expected) = expect {
        holds(&file, first_index.as_deref(), expected, FIRST)?;
    }
    if let Some((index, path, expected, _)) = &against {
        holds(path, index.as_deref(), *expected, SECOND)?;
    }
    let (index, report) = open_or_build(&file, first_index.as_deref(), &opts, &mut progress)
        .map_err(index_err(&file))?;
    if let Some(expected) = expect {
        same_bytes(&file, index.source_fingerprint(), expected, FIRST)?;
    }
    emit_warnings(g, &report.warnings);
    let second = match against {
        Some((named, path, expected, show)) => {
            let (second, report) = open_or_build(&path, named.as_deref(), &opts, &mut progress)
                .map_err(index_err(&path))?;
            emit_warnings(g, &report.warnings);
            same_bytes(&path, second.source_fingerprint(), expected, SECOND)?;
            Some((path, second, show))
        }
        None => None,
    };
    let opened = Instant::now();

    let top = match &top {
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
    // The cells a view hides and the placement it looks into, found in this file: a name it does
    // not hold, or a placement its cell does not make, is refused before anything is drawn.
    let hidden_set = HiddenCells::of_names(&index, &hidden_cells)?;
    let path: Vec<PathStep> = index.context_path(top, &context)?;
    let passes = view_passes(&path);
    let layers = index.layers()?;
    // How each layer is drawn: its default, under what a view (and its layer file) gives it.
    let styles = LayerStyles::for_layers(&layers, &[], &user);
    // The layers a view hides, which hide their difference too, on either file.
    let hidden = match &wanted {
        Layers::AllBut(hidden) => Some(hidden.clone()),
        Layers::All | Layers::Only(_) => None,
    };
    let filter = match wanted {
        Layers::All => LayerFilter::All,
        Layers::Only(specs) => LayerFilter::Only(
            resolve_layers(&specs, &index, &LayerMap::of(g).map_err(CliError::usage)?)
                .map_err(CliError::usage)?,
        ),
        Layers::AllBut(hidden) => LayerFilter::Only(
            layers
                .iter()
                .copied()
                .filter(|k| !hidden.contains(k))
                .collect(),
        ),
    };
    // The argument parser has already checked its form.
    let background = args
        .background
        .as_deref()
        .and_then(|b| parse_colour(&format!("#{b}")).ok())
        .unwrap_or(BACKGROUND);

    // A big picture is drawn in bands of rows, each by a query of its own, so that the work can be
    // shared between threads. The bands are a function of the picture's size alone, so the picture
    // does not depend on how many threads draw it. Each band is a query of its own region, so at a
    // seam it can summarise differently from one query of the whole picture would.
    let bands = bands_of(width, height);
    // Summaries are held per pixel until composited; they may use what the picture and the
    // encoder's copy of it leave of the budget. The picture never depends on the budget: a render
    // that needs more is refused. The queries keep a decoded-cell cache and a cache of cell
    // rasters between them (cut back when the budget is small, which changes how long a query
    // takes and nothing it returns). Each band holds what its query does, sized by what the
    // index says its blocks take (`DecodeNeeds`), so a small layout reserves little:
    //   - the block or tile part being decoded (the most of `block_bytes` and `lone_bytes`);
    //   - the instance blocks of the cells being walked (`held_bytes`);
    //   - the polygons and texts waiting for the next event (`PENDING_BYTES`, and one polygon
    //     more, for it is sent only once it is in);
    //   - the polygon being emitted, transformed (as big as the biggest record decodes to);
    //   - what the rasteriser takes to fill that polygon (`RASTER_BYTES_PER_VERTEX` a vertex);
    //   - its rows of pixels.
    // The number of bands drawn at once is the most of those the budget holds, at most
    // `MAX_WORKERS`; all of it is fixed by the options, the index and the size of the picture,
    // never by runtime state, and the picture does not depend on it. This is live heap: what the
    // allocator keeps after a free and the pages of mapped files are the process's, not counted.
    // Only the chain below the chosen top is walked; `plan_unchecked` refuses one the budget
    // does not allow.
    let sizing = Sizing {
        index: &index,
        top,
        width,
        rows: band_rows(&bands),
        slots: slot_count(&styles),
        image_bytes,
    };
    let budget = opts.memory_budget;
    let unchecked = sizing.plan_unchecked(budget)?;
    let Some(plan) = (unchecked.room >= unchecked.per_band).then_some(unchecked) else {
        // The least budget that holds one band: what the caches and the held chain take grows
        // more slowly than the budget, so a bisection finds it.
        let (mut lo, mut hi) = (budget, budget.max(1));
        while sizing.plan(hi).is_none() && hi < 1 << 50 {
            lo = hi;
            hi = hi.saturating_mul(2);
        }
        while hi - lo > 1 << 16 {
            let mid = lo + (hi - lo) / 2;
            if sizing.plan(mid).is_some() {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let p = sizing.plan_unchecked(budget)?;
        return Err(CliError::new(
            ErrorCode::MemoryBudgetTooSmall,
            format!(
                "a {width} x {height} image and the query caches leave {} bytes of the memory \
                 budget of {budget}, under the {} one band of the query needs for this index; \
                 raise --memory-budget to {hi} or draw a smaller image",
                p.room, p.per_band
            ),
        )
        .limited(Limit {
            need: Some(p.per_band),
            suggested: Some(hi),
            ..Limit::of("band_bytes", p.room)
        }));
    };
    let threads = match g.threads {
        Some(n) if n > 0 => n,
        _ => std::thread::available_parallelism().map_or(1, usize::from),
    };
    // The difference of a view of two layouts is walked before anything is drawn, so a walk that
    // fails does so before the picture is paid for.
    let difference = match second {
        Some((path, second, show)) => {
            let name = index.cell(top)?.name.to_string();
            let other = Side {
                index: &second,
                top: second.cell_by_name(&name).ok_or_else(|| {
                    CliError::usage(format!(
                        "{} has no cell {name}, the cell the view shows, so the two cannot be \
                         compared",
                        path.display()
                    ))
                })?,
            };
            let layers = match &hidden {
                Some(hidden) => {
                    let mut shown: Vec<LayerKey> = layers.clone();
                    shown.extend(second.layers()?);
                    shown.sort_unstable();
                    shown.dedup();
                    shown.retain(|k| !hidden.contains(k));
                    LayerFilter::Only(shown)
                }
                None => filter.clone(),
            };
            let first = Side { index: &index, top };
            let (pieces, summary) =
                window_pieces(&first, &other, window, &layers, None, None, threads)
                    .map_err(difference_err)?;
            Some((path, show, pieces, summary))
        }
        None => None,
    };
    let mut query_options = plan.options;
    let parallel = bands
        .len()
        .min(MAX_WORKERS)
        .min(usize::try_from(plan.room / plan.per_band).unwrap_or(usize::MAX));
    query_options.cell_cache_bytes /= parallel as u64;
    query_options.raster_cache_bytes /= parallel as u64;
    // Each band's worst-case summary is already in `per_band`, so no band can run out.
    let summary_bytes = plan.summary_bytes;
    // One pixel on the coarser axis.
    let min_feature = if args.exact {
        0
    } else {
        window
            .width()
            .div_ceil(u64::from(width))
            .max(window.height().div_ceil(u64::from(height)))
            .max(1)
    };
    let frame = Frame {
        index: &index,
        top,
        passes: &passes,
        hidden: &hidden_set,
        path: &path,
        filter,
        layers: &layers,
        styles: &styles,
        background,
        window,
        width,
        height,
        min_feature,
        options: query_options,
        summary_bytes: usize::try_from(summary_bytes).unwrap_or(usize::MAX),
        over_budget: format!(
            "summarising a {width} x {height} image needs more memory than the budget of {} \
             leaves after the image and the query's own share; raise --memory-budget or draw a \
             smaller image",
            opts.memory_budget
        ),
    };

    let workers = threads.min(parallel).max(1);
    let drawn = draw_bands(&frame, &bands, workers);
    let mut done = Vec::with_capacity(bands.len());
    for band in drawn {
        done.push(band?);
    }
    let drawn_at = Instant::now();

    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    let mut total = BandOut::default();
    for band in done {
        rgb.extend_from_slice(&band.rgb);
        total.absorb(&band);
    }
    // The grid over the layout, under the difference and the findings.
    let gridded = grid.and_then(|g| {
        let (xs, ys) = grid_lines(&g, window, f64::from(width) / window.width() as f64)?;
        let mut picture = Picture::new(&mut rgb, width, height, window);
        picture.lines(&xs, &ys, GRID, GRID_ALPHA);
        Some((g, xs.len(), ys.len()))
    });
    // The difference is drawn over the finished picture: by side over the layout dimmed when the
    // view shows both, else outlined as a check's findings are.
    let compared = match difference {
        Some((path, show, pieces, summary)) => {
            let (firsts, seconds): (Vec<_>, Vec<_>) =
                pieces.into_iter().partition(|p| p.side == Which::First);
            let mut picture = Picture::new(&mut rgb, width, height, window);
            let colours = match show {
                Show::Both => {
                    picture.dim(background, SHARED_DIM);
                    // Side by side and in that order, so where the two overlap the picture does
                    // not depend on the order the walk met the pieces in.
                    for (side, colour) in [(&firsts, FIRST_ONLY), (&seconds, SECOND_ONLY)] {
                        for p in side {
                            picture.fill(&p.region, colour, SIDE_FILL_ALPHA);
                        }
                    }
                    [FIRST_ONLY, SECOND_ONLY]
                }
                Show::One => [FINDING, FINDING],
            };
            for (side, colour) in [(&firsts, colours[0]), (&seconds, colours[1])] {
                picture.annotate_in(side.iter().map(|p| &p.finding), colour);
            }
            let legend = |file: &Path, pieces: &[DifferencePiece], [r, g, b]: [u8; 3]| {
                json!({
                    "file": file.display().to_string(),
                    "pieces": pieces.len(),
                    "colour": format!("{r:02x}{g:02x}{b:02x}"),
                })
            };
            Some(json!({
                "file": path.display().to_string(),
                "show": show,
                "pieces": firsts.len() + seconds.len(),
                "first": legend(&file, &firsts, colours[0]),
                "second": legend(&path, &seconds, colours[1]),
                "complete": summary.is_complete(),
                "refused": summary.refused().len(),
                "rounded": summary.rounded().len(),
            }))
        }
        None => None,
    };
    // Last, as the viewer draws the findings over everything else, so that dimming the layout for
    // the difference does not dim them.
    let annotated = findings.map(|f| Picture::new(&mut rgb, width, height, window).annotate(&f));
    let bytes = encode_png(width, height, &rgb).map_err(CliError::io)?;
    write_atomically(png, Kind::Picture, &bytes)?;
    let written = Instant::now();

    let stats = total.stats;
    let legend: Vec<Value> = layers
        .iter()
        .enumerate()
        .map(|(i, k)| {
            // `rrggbb`, as `--background` is given.
            let colour = colour_text(styles.colour(i))[1..].to_string();
            json!({ "layer": k.layer, "datatype": k.datatype, "colour": colour })
        })
        .collect();
    let mut out = json!({
        "png": png.display().to_string(),
        "width": width,
        "height": height,
        "box": [window.min.x, window.min.y, window.max.x, window.max.y],
        "bands": bands.len(),
        "shapes": total.shapes,
        "shapes_rasterised": total.filled,
        "shapes_blended": total.blended,
        "shapes_accumulated": total.accumulated,
        "densities": total.densities,
        "cell_boxes": total.cell_boxes,
        "lod": {
            "nodes_summarised": stats.nodes_summarised,
            "instances_summarised": stats.instances_summarised,
            "tiles_summarised": stats.tiles_summarised,
            "tiles_from_coverage": stats.tiles_from_coverage,
            "tiles_from_fine_coverage": stats.tiles_from_fine_coverage,
            "instances_from_cell_raster": stats.instances_from_cell_raster,
            "cell_rasters_built": stats.cell_rasters_built,
            "coverage_grids": stats.coverage_grids,
            "tiles_read": stats.tiles_read,
            "instance_blocks_read": stats.blocks_inflated,
        },
        "legend": legend,
        "phase_ms": {
            "open": opened.duration_since(started).as_millis() as u64,
            "draw": drawn_at.duration_since(opened).as_millis() as u64,
            "png": written.duration_since(drawn_at).as_millis() as u64,
        },
        "workers": workers,
        "peak_rss_bytes": rss::peak_rss_bytes(),
        "peak_heap_bytes": crate::heap::peak_bytes(),
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "warnings": report.warnings,
    });
    if let Some(a) = annotated {
        out["annotated"] = json!({
            "findings": a.findings,
            "drawn": a.drawn,
            "outside": a.outside,
        });
    }
    if let Some(compared) = compared {
        out["difference"] = compared;
    }
    if let Some(not_drawn) = not_drawn {
        let names: Vec<String> = path
            .iter()
            .map(|s| index.cell(s.cell).map(|c| c.name.to_string()))
            .collect::<Result<_, _>>()?;
        let mut view = json!({
            "file": file.display().to_string(),
            "source": "same",
            "not_drawn": not_drawn,
        });
        if !names.is_empty() {
            view["context"] = json!({
                "cells": names,
                "shapes_dimmed": total.dimmed,
                "dim": CONTEXT_DIM,
            });
        }
        if !hidden_cells.is_empty() {
            view["hidden_cells"] = json!(hidden_cells);
        }
        if let Some(g) = grid {
            view["grid"] = json!({
                "step": g.step,
                "origin": [g.origin.x, g.origin.y],
                "drawn": gridded.is_some(),
                "lines": gridded.map_or(0, |(_, x, y)| x + y),
            });
        }
        out["view"] = view;
    }
    Ok(out)
}

/// A difference that could not be drawn, with its code and any limit as `diff` reports them.
fn difference_err(e: WindowError) -> CliError {
    match e {
        WindowError::Walk(e) => cli_error(e),
        WindowError::Merge(e) => {
            CliError::new(rectilis_index::error::boolean_code(&e), e.to_string())
        }
    }
}

/// What to draw, taken from the arguments or from a view document, so the rest of the command
/// never asks where it came from.
struct Ask {
    file: PathBuf,
    window: Rect,
    top: Option<String>,
    layers: Layers,
    /// The bytes a view was taken of, which the file must hold.
    expect: Option<SourceFingerprint>,
    /// What a view holds that this picture cannot show, reported rather than dropped; `None`
    /// without a view.
    not_drawn: Option<Vec<&'static str>>,
    /// The second file a view compares against, the bytes it must hold, and how the two are
    /// shown.
    against: Option<(PathBuf, SourceFingerprint, Show)>,
    /// What the view (and its layer file) changes of each layer's look.
    user: UserStyles,
    /// The placements a view looks into, drawn in full with the rest dimmed.
    context: Vec<ContextStep>,
    /// The cells a view hides.
    hidden_cells: Vec<String>,
    /// The grid a view shows.
    grid: Option<Grid>,
}

/// Refuses `file` when it is not the bytes a view names, before any index of it is built: by its
/// length, and when that agrees and no fresh index can say, by hashing it as an index would. A
/// fresh index is left for the opened index to answer, which costs nothing more.
fn holds(
    file: &Path,
    index: Option<&Path>,
    expected: SourceFingerprint,
    view: &str,
) -> Result<(), CliError> {
    let Ok(meta) = fs::metadata(file) else {
        return Ok(());
    };
    if meta.len() != expected.length {
        return Err(CliError::usage(format!(
            "{} is not the file {view}: the view names {} bytes with {}, the file holds {} bytes",
            file.display(),
            expected.length,
            expected.hash_text(),
            meta.len()
        )));
    }
    let fresh = existing_index_path(file, index)
        .ok()
        .flatten()
        .is_some_and(|p| store::check(&p, file) == Freshness::Fresh);
    if fresh {
        return Ok(());
    }
    let hash = file_content_hash(file).map_err(|e| io_err(file, &e))?;
    same_bytes(
        file,
        SourceFingerprint {
            length: meta.len(),
            hash,
        },
        expected,
        view,
    )
}

/// Refuses `file`, which holds `found`, when the view names other bytes.
fn same_bytes(
    file: &Path,
    found: SourceFingerprint,
    expected: SourceFingerprint,
    view: &str,
) -> Result<(), CliError> {
    if found == expected {
        return Ok(());
    }
    Err(CliError::usage(format!(
        "{} is not the file {view}: the view names {} bytes with {}, the file holds {} bytes with {}",
        file.display(),
        expected.length,
        expected.hash_text(),
        found.length,
        found.hash_text()
    )))
}

/// Which layers to draw.
enum Layers {
    All,
    Only(Vec<LayerSpec>),
    AllBut(Vec<LayerKey>),
}

/// The layer properties file `--lyp` names, read; `None` without one. A file that cannot be
/// opened is an `io` failure and one that is not a layer properties file `invalid_input`, as a
/// view's own layer file is.
fn lyp_table(args: &RenderArgs) -> Result<Option<LayerTable>, CliError> {
    let Some(path) = &args.lyp else {
        return Ok(None);
    };
    let file = LayerFile::of(&path.to_string_lossy())?;
    Ok(Some(file.read()?))
}

/// The layers `user` hides, which a picture leaves out of its query.
fn hidden_by(user: &UserStyles) -> Vec<LayerKey> {
    user.changes()
        .filter(|(_, c)| c.visible == Some(false))
        .map(|(key, _)| key)
        .collect()
}

impl Ask {
    fn of(args: &RenderArgs) -> Result<Ask, CliError> {
        let lyp = lyp_table(args)?;
        let Some(path) = &args.view else {
            let user = view_styles(lyp.as_ref(), &[]);
            let hidden = hidden_by(&user);
            return Ok(Ask {
                file: args
                    .file
                    .clone()
                    .expect("clap requires a file without --view"),
                window: args
                    .window
                    .ok_or_else(|| CliError::usage("render needs --box x1,y1,x2,y2".to_string()))?,
                top: args.top.clone(),
                // The layers asked for by name are drawn whatever the file hides.
                layers: match args.layers.clone() {
                    Some(only) => Layers::Only(only),
                    None if hidden.is_empty() => Layers::All,
                    None => Layers::AllBut(hidden),
                },
                expect: None,
                not_drawn: None,
                against: None,
                user,
                context: Vec::new(),
                hidden_cells: Vec::new(),
                grid: None,
            });
        };
        Ask::of_view(View::read(path)?, args.file.clone(), lyp.as_ref())
    }

    /// What `view` shows; `file`, when given, is drawn in place of the file the view names, and
    /// `lyp`, when given, in place of the layer file it names (or over the defaults, when it names
    /// none), the view's own layer changes applied over it.
    fn of_view(
        view: View,
        file: Option<PathBuf>,
        lyp: Option<&LayerTable>,
    ) -> Result<Ask, CliError> {
        if let Depth::Levels(n) = view.depth {
            return Err(CliError::usage(format!(
                "the view opens {n} levels and render draws every level; it has no depth option yet"
            )));
        }
        let mut not_drawn = Vec::new();
        if !view.rulers.is_empty() {
            not_drawn.push("rulers");
        }
        let table = match lyp {
            Some(_) => None,
            None => view.layer_file.as_ref().map(|f| f.read()).transpose()?,
        };
        let user = view_styles(lyp.or(table.as_ref()), &view.layers);
        let hidden = hidden_by(&user);
        Ok(Ask {
            file: file.unwrap_or_else(|| PathBuf::from(&view.path)),
            window: view.window,
            top: view.cell,
            layers: if hidden.is_empty() {
                Layers::All
            } else {
                Layers::AllBut(hidden)
            },
            expect: Some(view.source),
            not_drawn: Some(not_drawn),
            against: view
                .against
                .map(|a| (PathBuf::from(a.path), a.source, a.show)),
            user,
            context: view.context,
            hidden_cells: view.hidden_cells,
            grid: view.grid,
        })
    }
}

/// What a picture is drawn from, shared by the bands.
struct Frame<'a> {
    index: &'a rectilis_index::Index,
    top: CellId,
    /// The queries the picture is drawn by, in order: the dimmed context first when there is one.
    passes: &'a [ViewPass],
    hidden: &'a HiddenCells,
    /// The placements looked into, which the dimmed pass leaves out.
    path: &'a [PathStep],
    filter: LayerFilter,
    layers: &'a [rectilis_index::model::LayerKey],
    /// How each of `layers`, by position, is drawn.
    styles: &'a LayerStyles,
    background: [u8; 3],
    window: rectilis_geom::Rect,
    width: u32,
    height: u32,
    min_feature: u64,
    options: QueryOptions,
    /// What each band's coverage buffers may hold.
    summary_bytes: usize,
    /// The usage error for a band whose buffers do not fit.
    over_budget: String,
}

/// One band as drawn: its pixels and what went into them.
#[derive(Default)]
struct BandOut {
    rgb: Vec<u8>,
    shapes: u64,
    densities: u64,
    cell_boxes: u64,
    filled: u64,
    blended: u64,
    accumulated: u64,
    /// The shapes of the dimmed context, part of `shapes`.
    dimmed: u64,
    stats: QueryStats,
}

impl BandOut {
    /// Adds what `other` counted (a polygon or placement that crosses the edge of two bands is
    /// counted in each).
    fn absorb(&mut self, other: &BandOut) {
        self.shapes += other.shapes;
        self.densities += other.densities;
        self.cell_boxes += other.cell_boxes;
        self.filled += other.filled;
        self.blended += other.blended;
        self.accumulated += other.accumulated;
        self.dimmed += other.dimmed;
        self.stats = add_stats(std::mem::take(&mut self.stats), &other.stats);
    }
}

/// The counts of `a` and `b` together.
fn add_stats(mut a: QueryStats, b: &QueryStats) -> QueryStats {
    a.instances_visited += b.instances_visited;
    a.tiles_read += b.tiles_read;
    a.blocks_inflated += b.blocks_inflated;
    a.nodes_summarised += b.nodes_summarised;
    a.instances_summarised += b.instances_summarised;
    a.tiles_summarised += b.tiles_summarised;
    a.tiles_from_coverage += b.tiles_from_coverage;
    a.tiles_from_fine_coverage += b.tiles_from_fine_coverage;
    a.instances_from_cell_raster += b.instances_from_cell_raster;
    a.cell_rasters_built += b.cell_rasters_built;
    a.coverage_grids += b.coverage_grids;
    a.texts += b.texts;
    a.ghost_instances += b.ghost_instances;
    a.tile_bytes += b.tile_bytes;
    a.source_cells_read += b.source_cells_read;
    a.cache_hits += b.cache_hits;
    a
}

/// What one band of the query takes for a given index and picture, as a function of the budget.
struct Sizing<'a> {
    index: &'a rectilis_index::Index,
    top: CellId,
    width: u32,
    rows: u32,
    /// The coverage buffers a band keeps (`slot_count`).
    slots: usize,
    image_bytes: u64,
}

/// The query's options at one budget, and what its bands take.
struct Plan {
    options: QueryOptions,
    /// The memory one band holds, its worst-case summary included.
    per_band: u64,
    /// The budget left for bands after the image and the caches.
    room: u64,
    /// The memory a band's summary may hold: its worst case, which it cannot pass.
    summary_bytes: u64,
}

impl Sizing<'_> {
    /// The plan at `budget`, or `None` when not even one band fits.
    fn plan(&self, budget: u64) -> Option<Plan> {
        let p = self.plan_unchecked(budget).ok()?;
        (p.room >= p.per_band).then_some(p)
    }

    /// The plan at `budget` whether or not a band fits; an error when the held chain passes what
    /// the budget allows.
    fn plan_unchecked(&self, budget: u64) -> Result<Plan, IndexError> {
        // The query half (its options, and what it holds apart from what the rasteriser does with
        // the events) is the index's; the raster and the pixels are this command's.
        let query = QueryOptions::sized(self.index, self.top, budget)?;
        let polygon = query.polygon_bytes;
        let summary = worst_case_bytes(self.width, self.rows, self.slots);
        // The pixmap (4 bytes a pixel) and RGB copy (3) of the rows of a band.
        let per_band = query.per_query_bytes
            + RASTER_BYTES_PER_VERTEX * (polygon / size_of::<rectilis_geom::Point>() as u64)
            + u64::from(self.width) * u64::from(self.rows) * 7
            + summary;
        let room = budget
            .saturating_sub(self.image_bytes)
            .saturating_sub(query.cache_bytes);
        Ok(Plan {
            options: query.options,
            per_band,
            room,
            summary_bytes: summary / (COVERAGE_TILE_BYTES + TILE_MAP_OVERHEAD)
                * COVERAGE_TILE_BYTES,
        })
    }
}

/// Pictures with more pixels than this are drawn in bands.
const BAND_MIN_PIXELS: u64 = 100_000;
/// Rows in a band.
const BAND_ROWS: u32 = 128;
/// Stack of a band worker.
const WORKER_STACK: usize = 8 << 20;
/// Bands drawn at once, at most.
const MAX_WORKERS: usize = 8;

/// The rows of each band of a `width` x `height` picture: one for a picture of up to
/// `BAND_MIN_PIXELS` pixels, else `BAND_ROWS` rows each (the last may be shorter).
fn bands_of(width: u32, height: u32) -> Vec<Range<u32>> {
    if u64::from(width) * u64::from(height) <= BAND_MIN_PIXELS {
        #[allow(clippy::single_range_in_vec_init)]
        return vec![0..height];
    }
    (0..height)
        .step_by(BAND_ROWS as usize)
        .map(|r| r..(r + BAND_ROWS).min(height))
        .collect()
}

/// The most rows in a band.
fn band_rows(bands: &[Range<u32>]) -> u32 {
    bands.iter().map(|r| r.end - r.start).max().unwrap_or(0)
}

/// Draws every band, `workers` at a time, and returns them in order.
fn draw_bands(
    frame: &Frame,
    bands: &[Range<u32>],
    workers: usize,
) -> Vec<Result<BandOut, CliError>> {
    if workers <= 1 {
        return bands
            .iter()
            .map(|rows| draw_band(frame, rows.clone()))
            .collect();
    }
    let slots: Vec<Mutex<Option<Result<BandOut, CliError>>>> =
        bands.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            // An explicit stack, whatever the platform's default for a thread: a band's query
            // is bounded to well under 2 MiB, and this is the margin.
            let spawned = std::thread::Builder::new()
                .stack_size(WORKER_STACK)
                .spawn_scoped(scope, || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(rows) = bands.get(i) else { return };
                        let out = draw_band(frame, rows.clone());
                        if let Ok(mut slot) = slots[i].lock() {
                            *slot = Some(out);
                        }
                    }
                });
            if spawned.is_err() {
                // No thread to be had: the bands this worker would have taken go to the others
                // (or, if none started, are reported as not drawn below).
                break;
            }
        }
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .ok()
                .flatten()
                .unwrap_or_else(|| Err(CliError::io("drawing the image failed".to_string())))
        })
        .collect()
}

/// Draws the rows `rows` of the picture: a query of the part of the window they show, with a few
/// pixels to spare.
fn draw_band(f: &Frame, rows: Range<u32>) -> Result<BandOut, CliError> {
    let (width, height) = (f.width, f.height);
    let mut canvas = Canvas::band(
        width,
        height,
        rows.clone(),
        f.window,
        f.background,
        f.layers.to_vec(),
        f.styles,
        f.summary_bytes,
    )
    .ok_or_else(|| CliError::usage(format!("cannot make a {width} x {height} image")))?;

    // Row `r` is `r` pixels down from the top of the window.
    let per_row = f.window.height() as f64 / f64::from(height);
    let edge = |row: u32| f.window.max.y as f64 - f64::from(row) * per_row;
    let region = rectilis_geom::Rect {
        min: rectilis_geom::Point::new(
            f.window.min.x,
            (edge((rows.end + BAND_MARGIN).min(height)).floor() as i64).max(f.window.min.y),
        ),
        max: rectilis_geom::Point::new(
            f.window.max.x,
            (edge(rows.start.saturating_sub(BAND_MARGIN)).ceil() as i64).min(f.window.max.y),
        ),
    };
    let index = f.index;
    let (mut shapes, mut densities, mut cell_boxes, mut dimmed) = (0u64, 0u64, 0u64, 0u64);
    let mut stats = QueryStats::default();
    // Outlines lie over every fill, so they are drawn once a pass's fills are in: by a second query
    // of the same region, of the outlined layers only, which costs nothing when no layer is.
    let framed: Vec<LayerKey> = if canvas.has_frames() {
        f.layers
            .iter()
            .zip(f.styles.iter())
            .filter(|(k, s)| {
                s.visible
                    && s.frame.is_some()
                    && match &f.filter {
                        LayerFilter::All => true,
                        LayerFilter::Only(only) => only.contains(k),
                    }
            })
            .map(|(k, _)| *k)
            .collect()
    } else {
        Vec::new()
    };
    // As far past the band, and past the picture, as the widest outline reaches: the outline of a
    // polygon outside either still lands on the band's rows.
    let frame_region = {
        let reach = f
            .styles
            .iter()
            .filter(|s| s.visible && s.frame.is_some())
            .map(|s| frame_reach(s.width))
            .max()
            .unwrap_or(1);
        let per_col = f.window.width() as f64 / f64::from(width);
        let across = (f64::from(reach) * per_col).ceil() as i64;
        let up = |row: i64| f.window.max.y as f64 - row as f64 * per_row;
        rectilis_geom::Rect {
            min: rectilis_geom::Point::new(
                f.window.min.x.saturating_sub(across),
                up(i64::from(rows.end) + i64::from(reach)).floor() as i64,
            ),
            max: rectilis_geom::Point::new(
                f.window.max.x.saturating_add(across),
                up(i64::from(rows.start) - i64::from(reach)).ceil() as i64,
            ),
        }
    };
    for pass in f.passes {
        let mut q = Query::flat(f.top);
        q.region = Some(region);
        q.layers = f.filter.clone();
        q.texts = false;
        q.min_feature = f.min_feature;
        let ctx = QueryContext {
            hidden: (!f.hidden.is_empty()).then_some(f.hidden),
            context: pass.context(f.path),
            ..QueryContext::default()
        };
        let before = shapes;
        let got = index.query_with(&q, &f.options, ctx, &mut |e| {
            match e {
                QueryEvent::Shapes(batch) => shapes += canvas.shapes(&batch),
                // Not asked for (`keep_repetitions` is 0); drawn as the polygons it stands for.
                QueryEvent::Repeated(r) => shapes += canvas.shapes(&r.to_batch()),
                QueryEvent::Densities(items) => {
                    for d in &items {
                        canvas.density(d);
                    }
                    densities += items.len() as u64;
                }
                QueryEvent::CellBoxes(items) => {
                    for b in &items {
                        canvas.cell_box(b);
                    }
                    cell_boxes += items.len() as u64;
                }
                QueryEvent::Coverage(items) => {
                    for g in &items {
                        canvas.grid(g);
                    }
                }
                // A picture is drawn to a pixel, and geometry rounded by half a database unit on
                // its way in is far below one. A measurement would care; this is not one.
                QueryEvent::Texts(_) | QueryEvent::Instances(_) | QueryEvent::Rounded(_) => {}
            }
            if canvas.failed() || canvas.over_budget() {
                Control::Stop
            } else {
                Control::Continue
            }
        })?;
        stats = add_stats(stats, &got);
        if canvas.over_budget() {
            break;
        }
        canvas.finish(1);
        // The pass's outlines, of the same cells the pass drew, so a dimmed pass's outlines are
        // dimmed with its fills and a hidden cell has none.
        if !framed.is_empty() && !canvas.failed() {
            q.region = Some(frame_region);
            q.layers = LayerFilter::Only(framed.clone());
            index.query_with(&q, &f.options, ctx, &mut |e| {
                match e {
                    QueryEvent::Shapes(batch) => {
                        canvas.frames(&batch);
                    }
                    QueryEvent::Repeated(r) => {
                        canvas.frames(&r.to_batch());
                    }
                    _ => {}
                }
                if canvas.failed() {
                    Control::Stop
                } else {
                    Control::Continue
                }
            })?;
        }
        if pass.dimmed {
            dimmed += shapes - before;
            // The rest is finished and dimmed before the cell looked into is drawn over it.
            canvas.dim(f.background, CONTEXT_DIM);
        }
    }
    if canvas.over_budget() {
        return Err(
            CliError::new(ErrorCode::MemoryBudgetTooSmall, f.over_budget.clone())
                .limited(Limit::of("summary_bytes", f.summary_bytes as u64)),
        );
    }
    if canvas.failed() {
        return Err(CliError::io("drawing the image failed".to_string()));
    }
    Ok(BandOut {
        rgb: canvas.rgb(),
        shapes,
        densities,
        cell_boxes,
        filled: canvas.filled(),
        blended: canvas.blended(),
        accumulated: canvas.accumulated(),
        dimmed,
        stats,
    })
}

/// Pixels past a band's edge that its query still reaches, so that what the rasteriser spreads
/// over the edge is not cut.
const BAND_MARGIN: u32 = 3;

/// An 8-bit RGB PNG of `rgb`, compressed for speed: a big picture spends more time in the encoder
/// than anywhere else.
fn encode_png(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::Sub);
        let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use rectilis_index::diff::DiffError;

    use super::*;

    /// A walk that fails on a limit of the index says which, as `diff` does.
    #[test]
    fn a_walk_failing_on_a_limit_keeps_it() {
        let e = difference_err(WindowError::Walk(DiffError::Query(
            IndexError::DepthExceeded { limit: 7 },
        )));
        let limit = e.limit.expect("the limit");
        assert_eq!((limit.name, limit.limit), ("depth", 7));
    }
}
