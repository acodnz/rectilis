// SPDX-License-Identifier: MIT OR Apache-2.0
//! `rectilis-view`: the desktop viewer. Every failure exits with the class of its code in
//! `rectilis_index::error`, the table `docs/errors.md` is: 1 for a usage error, 3 for a file that
//! cannot be read or written, no GPU adapter (`no_gpu_adapter`), a window that cannot be opened
//! (`no_window`) and a benchmark stopped past its time limit (`cancelled`), 101 for a report that
//! cannot be serialised. With `--bench`, 4 is the verdict that the script did not run to its end:
//! the run worked and its JSON says why.
#![deny(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use eframe::egui;
use rectilis_index::outputs::{FileId, Kind, refuse_other_kind};
use rectilis_index::store::index_files;
use rectilis_index::view::{View, ViewList, replace_file};
use rectilis_index::{ErrorCode, ExitClass};
use rectilis_viewer::app::{ViewerApp, ViewerArgs};
use rectilis_viewer::bench::{BenchOptions, DEFAULT_SIZE, Report, RunError, Script};
use rectilis_viewer::budget::{DEFAULT_BUDGET, ViewerBudget};

#[cfg(feature = "count-heap")]
#[global_allocator]
static HEAP: rectilis_heap::Heap = rectilis_heap::Heap;

/// View a very large GDSII or OASIS layout.
#[derive(Parser, Debug)]
#[command(name = "rectilis-view", version)]
struct Args {
    /// A layout to open (GDSII or OASIS).
    file: Option<PathBuf>,
    /// Bound on the live heap, in bytes (at least 1073741824, 1 GiB).
    #[arg(long, value_name = "BYTES", default_value_t = DEFAULT_BUDGET)]
    memory_budget: u64,
    /// Worker threads (default: one per core).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=4096))]
    threads: Option<u64>,
    /// Where to keep the index built from FILE (default: in `RECTILIS_INDEX_DIR` when it is set,
    /// else beside FILE, or in the cache directory when that is not writable).
    #[arg(long, value_name = "PATH")]
    index: Option<PathBuf>,
    /// A `.lyp` layer properties file to take layer names and colours from.
    #[arg(long, value_name = "FILE")]
    lyp: Option<PathBuf>,
    /// A view document to open: the layout it names, shown where it says (`docs/view.md`).
    #[arg(long, value_name = "VIEW.json", conflicts_with = "file")]
    view: Option<PathBuf>,
    /// A list of views (`docs/view.md`) to open in the Bookmarks panel, going to its first view.
    #[arg(long, value_name = "VIEWS.json", conflicts_with_all = ["file", "view", "index"])]
    views: Option<PathBuf>,
    /// A findings file, as `rectilis check --findings` writes one, to list and walk.
    #[arg(long, value_name = "FINDINGS.jsonl")]
    findings: Option<PathBuf>,
    /// A second layout to compare FILE against: the difference of the two in the window is drawn
    /// over the view, and `B` shows either one.
    #[arg(long, value_name = "FILE")]
    against: Option<PathBuf>,
    /// Run the benchmark script SCRIPT on FILE offscreen (see `bench/README.md`) and write what it
    /// measured to the `--json` file.
    #[arg(long, value_name = "SCRIPT", requires_all = ["json", "file"])]
    bench: Option<PathBuf>,
    /// Where the benchmark writes its JSON.
    #[arg(long, value_name = "OUT", requires = "bench")]
    json: Option<PathBuf>,
    /// Run the benchmark in a real window instead of offscreen.
    #[arg(long, requires = "bench")]
    bench_window: bool,
    /// The benchmark's window, in points (offscreen, pixels).
    #[arg(long, value_name = "WxH", value_parser = parse_size, requires = "bench")]
    size: Option<[u32; 2]>,
    /// Keep a trace of every frame that drew something new in the benchmark's JSON.
    #[arg(long, requires = "bench")]
    bench_trace: bool,
    /// Record the headless benchmark: every frame that drew something new, as a PNG in DIR (new or
    /// empty), with `frames.json` giving each its time (see `bench/README.md`).
    #[arg(
        long,
        value_name = "DIR",
        requires = "bench",
        conflicts_with = "bench_window"
    )]
    record: Option<PathBuf>,
    /// The benchmark's time limit, in seconds.
    #[arg(long, value_name = "SECONDS", default_value_t = 6 * 3600, requires = "bench")]
    bench_timeout: u64,
}

fn parse_size(s: &str) -> Result<[u32; 2], String> {
    let (w, h) = s
        .split_once('x')
        .ok_or_else(|| format!("{s:?} is not WIDTHxHEIGHT"))?;
    let n = |v: &str| {
        v.parse::<u32>()
            .ok()
            .filter(|n| (64..=16_384).contains(n))
            .ok_or_else(|| format!("{v:?} is not a size from 64 to 16384"))
    };
    Ok([n(w)?, n(h)?])
}

/// Every file the run reads, with what it is: each file named on the command line, the layouts
/// a view or a list names, and every file of each layout's index ([`index_files`]).
fn reads(args: &Args) -> Vec<(PathBuf, &'static str)> {
    let mut reads: Vec<(PathBuf, &'static str)> = [
        (&args.file, "FILE"),
        (&args.lyp, "--lyp"),
        (&args.view, "--view"),
        (&args.views, "--views"),
        (&args.findings, "--findings"),
        (&args.against, "--against"),
        (&args.bench, "--bench"),
    ]
    .into_iter()
    .filter_map(|(p, what)| p.clone().map(|p| (p, what)))
    .collect();
    let mut layouts: Vec<(PathBuf, Option<&Path>)> = Vec::new();
    if let Some(file) = &args.file {
        layouts.push((file.clone(), args.index.as_deref()));
    }
    if let Some(against) = &args.against {
        layouts.push((against.clone(), None));
    }
    let mut views: Vec<View> = args
        .view
        .iter()
        .filter_map(|v| View::read(v).ok())
        .collect();
    if let Some(list) = args.views.as_deref().and_then(|l| ViewList::read(l).ok()) {
        views.extend(list.entries.into_iter().map(|e| e.view));
    }
    for v in &views {
        layouts.push((PathBuf::from(&v.path), None));
        if let Some(a) = &v.against {
            layouts.push((PathBuf::from(&a.path), None));
        }
    }
    for (layout, named) in &layouts {
        reads.extend(
            index_files(layout, *named)
                .all()
                .map(|p| (p.clone(), "the index of a layout the run opens")),
        );
        reads.push((layout.clone(), "a layout the run opens"));
    }
    reads
}

/// Why the report cannot be written to `json`, before the run: it names a file the run reads, by
/// any of its names, which is the rule `rectilis` holds every output to, or a file there holds
/// something other than a report.
fn refuse_report(args: &Args, json: &Path) -> Result<(), String> {
    let id = FileId::of(json);
    if let Some((path, what)) = reads(args).into_iter().find(|(p, _)| FileId::of(p).is(&id)) {
        return Err(format!(
            "{} is {what} ({}), and --json would overwrite it; give --json another path",
            json.display(),
            path.display()
        ));
    }
    refuse_other_kind(json, Kind::Report).map_err(|why| format!("--json: {why}"))
}

/// Runs a benchmark and writes its JSON.
fn bench(args: &Args, viewer: ViewerArgs, script: &Path, json: &Path) -> ExitCode {
    if let Err(why) = refuse_report(args, json) {
        return fail(ErrorCode::InvalidArgument, why);
    }
    let text = match std::fs::read_to_string(script) {
        Ok(text) => text,
        Err(e) => {
            return fail(
                ErrorCode::Io,
                format!("cannot read {}: {e}", script.display()),
            );
        }
    };
    let script = match Script::parse(&text) {
        Ok(script) => script,
        Err(e) => return fail(ErrorCode::InvalidArgument, e),
    };
    let Some(file) = viewer.file.clone() else {
        return fail(ErrorCode::InvalidArgument, "--bench needs a FILE");
    };
    if !file.is_file() {
        return fail(ErrorCode::Io, format!("no such file: {}", file.display()));
    }
    if let Some(dir) = &args.record
        && let Err(why) = rectilis_viewer::record::prepare_dir(dir)
    {
        return fail(ErrorCode::InvalidArgument, format!("--record: {why}"));
    }
    let opts = BenchOptions {
        script,
        file,
        size: args.size.unwrap_or(DEFAULT_SIZE),
        timeout: Duration::from_secs(args.bench_timeout),
        trace: args.bench_trace,
        record: args.record.clone(),
        viewer,
    };
    let run = if args.bench_window {
        rectilis_viewer::bench::run_window(&opts)
    } else {
        rectilis_viewer::bench::run_headless(&opts)
    };
    let report: Report = match run {
        Ok(report) => report,
        Err(e @ RunError::NoAdapter(_)) => return fail(ErrorCode::NoGpuAdapter, e),
        Err(e @ RunError::Window(_)) => return fail(ErrorCode::NoWindow, e),
        Err(e @ RunError::Record(_)) => return fail(ErrorCode::Io, e),
    };
    let text = match serde_json::to_string_pretty(&report) {
        Ok(text) => text,
        Err(e) => return fail(ErrorCode::Internal, format!("cannot write the report: {e}")),
    };
    if let Err(e) = replace_file(json, &(text + "\n"), Kind::Report) {
        return fail(
            ErrorCode::Io,
            format!("cannot write {}: {e}", json.display()),
        );
    }
    if let Some(e) = report.record.as_ref().and_then(|r| r.error.as_deref()) {
        return fail(ErrorCode::Io, format!("the recording is not whole: {e}"));
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "rectilis-view: the benchmark stopped: {}",
            report.error.as_deref().unwrap_or("for no recorded reason")
        );
        ExitCode::from(ExitClass::Verdict.exit_code())
    }
}

/// Says why the run failed and exits with the class of `code`, as every surface does.
fn fail(code: ErrorCode, message: impl std::fmt::Display) -> ExitCode {
    eprintln!("rectilis-view: {message}");
    ExitCode::from(code.class().exit_code())
}

fn main() -> ExitCode {
    #[cfg(feature = "count-heap")]
    rectilis_heap::start_from_env();
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::from(ErrorCode::InvalidArgument.class().exit_code())
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let budget = match ViewerBudget::split(args.memory_budget) {
        Ok(budget) => budget,
        Err(message) => return fail(ErrorCode::MemoryBudgetTooSmall, message),
    };
    let threads = args.threads.map_or_else(
        || std::thread::available_parallelism().map_or(1, |n| n.get()),
        |n| usize::try_from(n).unwrap_or(usize::MAX),
    );
    let viewer = ViewerArgs {
        file: args.file.clone(),
        index: args.index.clone(),
        budget,
        threads,
        lyp: args.lyp.clone(),
        view: args.view.clone(),
        views: args.views.clone(),
        findings: args.findings.clone(),
        against: args.against.clone(),
    };
    if let (Some(script), Some(json)) = (args.bench.clone(), args.json.clone()) {
        return bench(&args, viewer, &script, &json);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        // egui's own pass is single-sampled (`app::EGUI_SAMPLES`); the layout has its own target.
        multisampling: 0,
        viewport: egui::ViewportBuilder::default()
            .with_title("rectilis-view")
            .with_inner_size([1280.0, 800.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    let run = eframe::run_native(
        "rectilis-view",
        options,
        Box::new(move |cc| {
            let app = ViewerApp::new(cc, viewer)?;
            Ok(Box::new(app) as Box<dyn eframe::App>)
        }),
    );
    match run {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(
            ErrorCode::NoWindow,
            format!("could not open the window: {e}"),
        ),
    }
}
