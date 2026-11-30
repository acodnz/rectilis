// SPDX-License-Identifier: MIT OR Apache-2.0
//! A view that looks into a placement and hides a cell, drawn by the viewer and by `rectilis
//! render --view` from the same document: the two pictures agree within the goldens' tolerance
//! (`golden.rs`), and the dimmed context is far enough from a plain picture that the comparison
//! can fail. On Caravel (`FIXTURES.md`); skipped when it is not fetched, when there is no GPU
//! adapter, or when the `rectilis` binary has not been built into this target directory.
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use rectilis_geom::{Point, Rect};
use rectilis_index::model::{CellId, Control, Rep};
use rectilis_index::pick::RepCopy;
use rectilis_index::placements::{CellOrder, cell_rows};
use rectilis_index::qcache::QueryCache;
use rectilis_index::query::{HiddenCells, view_passes};
use rectilis_index::view::{ContextStep, View};
use rectilis_index::{Index, IndexOptions, open_or_build};
use rectilis_viewer::camera::Camera;
use rectilis_viewer::scheduler::{QueryShape, ViewFilter};
use rectilis_viewer::source::DataSource;
use rectilis_viewer::still::render_view_still;
use rectilis_viewer::style::LayerStyles;

/// As `golden.rs`: a pixel differs when a channel differs by more than this.
const CHANNEL_TOLERANCE: u8 = 48;
/// The share of pixels, in per cent, that may differ: the goldens' limit for a view inside a top.
const LIMIT: f64 = 1.0;
const SIDE: u32 = 512;

/// A GDSII stream `gds` with more cells added at its end, each placing one cell of it once:
/// `(name, placed, at)` is a cell `name` with a single placement of `placed` whose origin is at
/// `at`. A cell made this way can be placed by the next, so `[("A", top, ..), ("B", "A", ..)]`
/// puts a real layout two levels further down without reading or rewriting a byte of it. `None`
/// when `gds` does not end with the library's end record.
fn placed_under(gds: &[u8], wrappers: &[(&str, &str, (i32, i32))]) -> Option<Vec<u8>> {
    const ENDLIB: [u8; 4] = [0x00, 0x04, 0x04, 0x00];
    let body = gds.strip_suffix(&ENDLIB)?;
    let mut out = body.to_vec();
    let record = |out: &mut Vec<u8>, kind: u16, data: &[u8]| {
        out.extend_from_slice(&((data.len() + 4) as u16).to_be_bytes());
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(data);
    };
    let name = |s: &str| {
        let mut b = s.as_bytes().to_vec();
        if b.len() % 2 == 1 {
            b.push(0);
        }
        b
    };
    for (cell, placed, (x, y)) in wrappers {
        record(&mut out, 0x0502, &[0; 24]); // BGNSTR, with no dates
        record(&mut out, 0x0606, &name(cell)); // STRNAME
        record(&mut out, 0x0A00, &[]); // SREF
        record(&mut out, 0x1206, &name(placed)); // SNAME
        let mut xy = x.to_be_bytes().to_vec();
        xy.extend_from_slice(&y.to_be_bytes());
        record(&mut out, 0x1003, &xy); // XY
        record(&mut out, 0x1100, &[]); // ENDEL
        record(&mut out, 0x0700, &[]); // ENDSTR
    }
    out.extend_from_slice(&ENDLIB);
    Some(out)
}

fn caravel() -> Option<PathBuf> {
    let p = rectilis_fixtures::external_dir::external_fixtures_dir()
        .join("caravel_user_project/gds/user_proj_example.gds");
    if p.exists() {
        Some(p)
    } else {
        eprintln!("skipped: {} is not there", p.display());
        None
    }
}

/// `rectilis` as built into this target directory, debug or release.
fn rectilis_bin() -> Option<PathBuf> {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let target = tmp.parent()?;
    let found = ["debug", "release"]
        .iter()
        .map(|p| target.join(p).join("rectilis"))
        .find(|p| p.exists());
    if found.is_none() {
        eprintln!("skipped: no rectilis binary under {}", target.display());
    }
    found
}

fn mismatch(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len(), "pictures of different sizes");
    let bad = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > CHANNEL_TOLERANCE))
        .count();
    100.0 * bad as f64 / (a.len() / 4) as f64
}

fn read_rgba(path: &Path) -> Vec<u8> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).unwrap()));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (SIDE, SIDE));
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Rgba => buf,
        other => panic!("unexpected colour type {other:?}"),
    }
}

/// A chain of placements from `top` at least `levels` deep, ending in a cell that places nothing.
fn chain_down(index: &Index, top: CellId, levels: u32) -> Vec<ContextStep> {
    let mut out = Vec::new();
    let mut at = top;
    loop {
        let need = levels.saturating_sub(out.len() as u32 + 1);
        let mut next = None;
        index
            .instances(at, &mut |inst| {
                let c = index.cell(inst.child).unwrap();
                if c.depth_below >= need && !c.ghost && c.bbox.is_some() {
                    next = Some(inst);
                    return Control::Stop;
                }
                Control::Continue
            })
            .unwrap();
        let Some(inst) = next else { break };
        out.push(ContextStep {
            cell: index.cell(inst.child).unwrap().name.to_owned(),
            placement: inst.placement,
            copy: match inst.rep {
                None => RepCopy::Single,
                Some(Rep::Grid { .. }) => RepCopy::Grid { col: 0, row: 0 },
                Some(Rep::Explicit(o)) => RepCopy::Listed(o[0]),
            },
        });
        at = inst.child;
        if index.cell(at).unwrap().depth_below == 0 {
            break;
        }
    }
    out
}

/// A square box `512 x 2^k` database units on a side around `r`, at least twice its longer side,
/// so a pixel is a whole number of units, as the goldens' boxes are.
fn square_around(r: Rect) -> Rect {
    let side = r.width().max(r.height()).max(1) * 2;
    let mut s: i64 = 512;
    while (s as u64) < side {
        s *= 2;
    }
    let (cx, cy) = (
        (r.min.x + r.max.x).div_euclid(2),
        (r.min.y + r.max.y).div_euclid(2),
    );
    Rect {
        min: Point::new(cx - s / 2, cy - s / 2),
        max: Point::new(cx + s / 2, cy + s / 2),
    }
}

fn camera_of(b: Rect) -> Camera {
    let centre = |lo: i64, hi: i64| (i128::from(lo) + i128::from(hi)) / 2 * (1 << 16);
    Camera::new(
        (centre(b.min.x, b.max.x), centre(b.min.y, b.max.y)),
        b.width() as f64 / f64::from(SIDE),
        [SIDE, SIDE],
    )
}

/// The picture `rectilis render --view` draws of `view`.
fn render(bin: &Path, idx: &Path, view: &View, dir: &Path, name: &str) -> Vec<u8> {
    let doc = dir.join(format!("{name}.view.json"));
    view.write(&doc).unwrap();
    let png = dir.join(format!("{name}.png"));
    let out = Command::new(bin)
        .args(["--quiet", "--index"])
        .arg(idx)
        .args(["render", "--view"])
        .arg(&doc)
        .arg("--png")
        .arg(&png)
        .args(["--width", &SIDE.to_string()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    read_rgba(&png)
}

#[test]
fn caravel_a_view_looking_into_a_cell_draws_as_render_draws_it() {
    let (Some(src), Some(bin)) = (caravel(), rectilis_bin()) else {
        return;
    };
    let Some(g) = common::gpu() else { return };
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    // The user project is one level deep: placed two levels further down, under two cells added
    // to the end of the same bytes, its standard cells are three levels below the new top.
    let wrapped = dir.path().join("wrapped.gds");
    fs::write(
        &wrapped,
        placed_under(
            &fs::read(&src).unwrap(),
            &[
                ("WRAP_BLOCK", "user_proj_example", (0, 0)),
                ("WRAP_CHIP", "WRAP_BLOCK", (1_000, 2_000)),
            ],
        )
        .unwrap(),
    )
    .unwrap();
    let src = wrapped;
    let idx = dir.path().join("caravel.rctidx");
    let (index, _) =
        open_or_build(&src, Some(&idx), &IndexOptions::default(), &mut |_| {}).expect("an index");
    let index = Arc::new(index);
    let top = index.cell_by_name("WRAP_CHIP").unwrap();
    let context = chain_down(&index, top, 3);
    assert!(context.len() >= 3, "{context:?}");
    let path = index.context_path(top, &context).unwrap();
    let leaf = path.last().unwrap();
    let leaf_box = index.cell(leaf.cell).unwrap().bbox.unwrap();
    let window = square_around(leaf.transform.apply_rect(&leaf_box).unwrap());
    let rows = cell_rows(&index, top, CellOrder::Placements, None).unwrap();
    let filler = rows
        .iter()
        .find(|r| r.name.contains("fill") || r.name.contains("decap"))
        .unwrap()
        .name
        .clone();

    let source = DataSource::Indexed {
        index: index.clone(),
        cache: Arc::new(QueryCache::new(64 << 20)),
        generation: 1,
    };
    let styles = LayerStyles::new(source.layers().len());
    let base = QueryShape::of(top, u32::MAX);
    let cam = camera_of(window);
    let still = |filter: &ViewFilter| {
        let shapes: Vec<QueryShape> = if filter.id == 0 {
            vec![base]
        } else {
            view_passes(&filter.path)
                .into_iter()
                .map(|p| QueryShape {
                    filter: filter.id,
                    pass: p.side.map(|_| p),
                    ..base
                })
                .collect()
        };
        render_view_still(
            &g.device,
            &g.queue,
            &g.sink,
            &source,
            &shapes,
            filter,
            &cam,
            &styles,
            [0, 0, 0],
        )
        .unwrap()
    };

    let mut view = View::of_index(&index, src.to_str().unwrap(), window);
    let plain_render = render(&bin, &idx, &view, dir.path(), "plain");
    let plain_still = still(&ViewFilter::default());
    view.context = context;
    view.hidden_cells = vec![filler.clone()];
    let deep_render = render(&bin, &idx, &view, dir.path(), "deep");
    let deep_still = still(&ViewFilter {
        id: 1,
        hidden: Some(Arc::new(
            HiddenCells::of_names(&index, std::slice::from_ref(&filler)).unwrap(),
        )),
        path,
    });

    let plain = mismatch(&plain_still, &plain_render);
    let deep = mismatch(&deep_still, &deep_render);
    let apart = mismatch(&deep_render, &plain_render);
    eprintln!(
        "plain {plain:.3} %, looking into {} and hiding {filler}: {deep:.3} %, the two renders \
         {apart:.3} % apart",
        view.context.last().unwrap().cell
    );
    assert!(plain <= LIMIT, "{plain:.3} %");
    assert!(deep <= LIMIT, "{deep:.3} %");
    // The comparison can fail: the view differs from a plain one by far more than the limit.
    assert!(apart > 10.0 * LIMIT, "{apart:.3} %");
}

/// While the index is being made the preview knows no context: a view's two passes over it draw
/// the whole top once, from the pass drawn in full, and nothing from the dimmed one, so the cell
/// looked into is not drawn at full colour over a dimmed copy of itself.
#[test]
fn a_preview_draws_a_view_looking_into_a_cell_once_and_undimmed() {
    use rectilis_index::query::{Query, QueryEvent, QueryOptions, Side};
    use rectilis_index::skeleton::{Skeleton, SkeletonOptions};

    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("named.oas");
    fs::write(&path, rectilis_fixtures::named_layers_oasis().unwrap()).unwrap();
    let skeleton =
        Arc::new(Skeleton::open(&path, &SkeletonOptions::default()).expect("a skeleton"));
    skeleton
        .prepass(&rectilis_index::model::CancelFlag::new(), &mut |_| {})
        .expect("a prepass");
    let src = DataSource::Preview {
        snapshot: skeleton.snapshot(),
        skeleton: skeleton.clone(),
        generation: 1,
    };
    let top = src.cell_by_name("TOP").unwrap();
    let q = Query::flat(top);
    let opts = QueryOptions::default();
    let shapes = |context: Option<(&[rectilis_index::pick::PathStep], Side)>| {
        let mut n = 0usize;
        src.query_in(
            &q,
            &opts,
            &rectilis_index::model::CancelFlag::new(),
            None,
            context,
            &mut |e: QueryEvent| {
                if let QueryEvent::Shapes(b) = e {
                    n += b.starts.len().saturating_sub(1);
                }
                Control::Continue
            },
        )
        .unwrap();
        n
    };
    let all = shapes(None);
    assert!(all > 0);
    assert_eq!(shapes(Some((&[], Side::Around))), 0);
    assert_eq!(shapes(Some((&[], Side::Inside))), all);
}
